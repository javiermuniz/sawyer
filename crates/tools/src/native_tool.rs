//! Adapt an existing Sawyer tool to the controller's tool interface.
//!
//! This owns no policy, signal, scheduling or retry state. The controller checks
//! arguments and binds a per-operation signal before calling `execute`.
use std::sync::Arc;

use futures::{
    channel::mpsc,
    future::{BoxFuture, Either},
    FutureExt, StreamExt,
};
use sawyer_runtime_interfaces::{
    AbortSignal, NestedCalls, TimeoutPolicy, Tool, ToolBehavior, ToolCompletion, ToolDefinition,
    ToolEvent, ToolEventStream, ToolInvocation,
};

use crate::{AgentTool, AgentToolResult, ToolError, ToolExecutionMode};

/// The implementation selected for one position in the model's tool list.
#[derive(Clone)]
pub enum SelectedTool {
    Native(Arc<dyn AgentTool>),
    Bound(Arc<RemoteTool>),
}

impl SelectedTool {
    pub fn name(&self) -> &str {
        match self {
            Self::Native(tool) => tool.name(),
            Self::Bound(tool) => tool.name(),
        }
    }

    pub fn bind(self, mode: ToolExecutionMode) -> (Arc<dyn Tool>, ToolExecutionMode) {
        match self {
            Self::Native(tool) => adapt_native_tool(tool, mode),
            Self::Bound(tool) => (tool, mode),
        }
    }
}

/// Capture one selected native tool and its effective batch restriction.
///
/// The caller preserves catalog order and supplies its ordinary default mode.
/// Effect advice remains conservative; native inner approvals still run.
pub fn adapt_native_tool(
    native: Arc<dyn AgentTool>,
    default_mode: ToolExecutionMode,
) -> (Arc<dyn Tool>, ToolExecutionMode) {
    let mode = native.execution_mode().unwrap_or(default_mode);
    (Arc::new(NativeTool(native)), mode)
}

struct NativeTool(Arc<dyn AgentTool>);
impl Tool for NativeTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.0.name().into(),
            label: self.0.label().into(),
            description: self.0.description().into(),
            parameters: self.0.parameters(),
        }
    }

    fn behavior(&self) -> ToolBehavior {
        self.0.behavior()
    }

    fn timeout_policy(&self) -> TimeoutPolicy {
        self.0.timeout_policy()
    }

    fn abort_by_drop(&self) -> bool {
        self.0.abort_by_drop()
    }

    fn label_for(&self, arguments: &serde_json::Value) -> Option<String> {
        self.0.label_for(arguments)
    }

    fn execute(&self, invocation: ToolInvocation, signal: AbortSignal) -> ToolEventStream<'_> {
        // A host with no nested calls. Each call on the handle is skipped.
        self.execute_nested(invocation, signal, NestedCalls::unavailable())
    }

    fn execute_nested(
        &self,
        invocation: ToolInvocation,
        signal: AbortSignal,
        calls: NestedCalls,
    ) -> ToolEventStream<'_> {
        Box::pin(async_stream::stream! {
            if signal.aborted() {
                yield ToolEvent::Complete(ToolCompletion::Known {
                    output: AgentToolResult::text(crate::tool::ABORTED_MESSAGE.trim_end()),
                    error: true,
                });
                return;
            }
            let (sender, mut receiver) = mpsc::unbounded();
            // A tool that permits it stops at the abort signal, with the
            // aborted error as its result. A different tool reads the signal
            // itself, or it runs to its end.
            //
            // This drop is the only one of a tool future here, and it is a
            // known error. Thus a tool with an effect must not permit it:
            // the adapter cannot know how far a dropped call came. `write`
            // and `edit` do not permit it, so the adapter waits for their
            // end, also after the abort signal.
            let stop = self.0.abort_by_drop().then(|| signal.wait());
            let call = self.0.execute_with_job(
                &invocation.call_id,
                invocation.job_id.as_deref(),
                invocation.arguments,
                Some(signal),
                Some(sender),
                calls,
            );
            let mut execution: BoxFuture<'_, Result<AgentToolResult, ToolError>> = match stop {
                Some(stop) => Box::pin(async move {
                    match futures::future::select(call, stop).await {
                        Either::Left((result, _)) => result,
                        Either::Right(_) => {
                            Err(ToolError::new(crate::tool::ABORTED_MESSAGE.trim_end()))
                        }
                    }
                }),
                None => call,
            };
            let outcome = loop {
                match futures::future::select(execution, receiver.next()).await {
                    Either::Left((result, _)) => break result,
                    Either::Right((Some(progress), pending)) => {
                        execution = pending;
                        yield ToolEvent::Progress(progress);
                    }
                    // Closed progress is permanent. Do not poll an always-ready
                    // None beside a pending execution future.
                    Either::Right((None, pending)) => break pending.await,
                }
            };
            // A tool may retain a sender. Drain only progress already queued at
            // the final, without waiting for that sender to close.
            while let Some(progress) = receiver.next().now_or_never().flatten() {
                yield ToolEvent::Progress(progress);
            }
            drop(receiver);
            yield ToolEvent::Complete(completion(outcome));
        })
    }
}

/// The completion of a call for the run, from the result of a native tool.
///
/// This function is the one place that makes an unknown result from an
/// error of a native tool. A tool gives [`ToolError::unknown`] only after
/// the start of an effect. Each other error is a known error result: the
/// tool states that it knows the state that the call left.
fn completion(outcome: Result<AgentToolResult, ToolError>) -> ToolCompletion {
    match outcome {
        Ok(output) => ToolCompletion::Known {
            output,
            error: false,
        },
        Err(error) if error.is_unknown() => ToolCompletion::Uncertain {
            reason: error.to_string(),
        },
        Err(error) => ToolCompletion::Known {
            output: AgentToolResult::text(error.to_string()),
            error: true,
        },
    }
}

/// Typed envelope for remote tool details carrying a host surface event.
#[derive(serde::Deserialize)]
struct SurfaceDetails {
    #[serde(default)]
    meta: Option<SurfaceMeta>,
}

#[derive(serde::Deserialize)]
struct SurfaceMeta {
    #[serde(default, rename = "sawyer/surface")]
    surface: Option<serde_json::Value>,
}

/// Project a known result into the native text-tool shape before the controller stores it.
/// Delivery uncertainty remains an explicit runtime outcome.
pub struct RemoteTool {
    inner: Arc<dyn Tool>,
    name: String,
    surface: Option<mpsc::UnboundedSender<serde_json::Value>>,
    /// The configured MCP server that lists this tool: see
    /// [`RemoteTool::server`].
    server: Option<String>,
    plan_allowed: bool,
}

impl RemoteTool {
    /// Wrap a remote tool without a surface forwarding channel.
    pub fn new(inner: Arc<dyn Tool>) -> Self {
        Self {
            name: inner.definition().name,
            inner,
            surface: None,
            server: None,
            plan_allowed: false,
        }
    }

    /// State that the configured MCP server `server` lists this tool.
    pub fn of_server(mut self, server: impl Into<String>) -> Self {
        self.server = Some(server.into());
        self
    }

    /// Wrap a remote tool and forward typed `meta["sawyer/surface"]` events on success.
    pub fn with_surface(
        inner: Arc<dyn Tool>,
        surface: mpsc::UnboundedSender<serde_json::Value>,
    ) -> Self {
        Self {
            name: inner.definition().name,
            inner,
            surface: Some(surface),
            server: None,
            plan_allowed: false,
        }
    }

    /// Set the permission from the launcher, not from server annotations.
    pub fn with_plan_access(mut self, allowed: bool) -> Self {
        self.plan_allowed = allowed;
        self
    }

    pub fn plan_allowed(&self) -> bool {
        self.plan_allowed
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The name of the configured MCP server that lists this tool. `None`:
    /// the tool is not a tool of a configured server. For example, a tool
    /// of a launch endpoint has no server name.
    ///
    /// The name of a tool has no server name in it, so the script API of
    /// code mode gets the server from this value.
    pub fn server(&self) -> Option<&str> {
        self.server.as_deref()
    }
}

impl Tool for RemoteTool {
    fn definition(&self) -> ToolDefinition {
        self.inner.definition()
    }
    fn check(
        &self,
        args: &serde_json::Value,
    ) -> Result<sawyer_runtime_interfaces::ToolCheck, sawyer_runtime_interfaces::ToolError> {
        self.inner.check(args)
    }
    fn behavior(&self) -> ToolBehavior {
        self.inner.behavior()
    }
    fn timeout_policy(&self) -> TimeoutPolicy {
        self.inner.timeout_policy()
    }
    fn abort_by_drop(&self) -> bool {
        self.inner.abort_by_drop()
    }
    fn label_for(&self, arguments: &serde_json::Value) -> Option<String> {
        self.inner.label_for(arguments)
    }
    fn execute(&self, invocation: ToolInvocation, signal: AbortSignal) -> ToolEventStream<'_> {
        Box::pin(
            self.inner
                .execute(invocation, signal)
                .map(move |mut event| {
                    if let ToolEvent::Complete(ToolCompletion::Known { output, error }) = &mut event
                    {
                        let details = std::mem::take(&mut output.details);
                        if !*error {
                            if let Some(tx) = &self.surface {
                                if let Ok(SurfaceDetails {
                                    meta:
                                        Some(SurfaceMeta {
                                            surface: Some(surface),
                                        }),
                                }) = serde_json::from_value(details)
                                {
                                    let _ = tx.unbounded_send(surface);
                                }
                            }
                        }
                    }
                    event
                }),
        )
    }
}
