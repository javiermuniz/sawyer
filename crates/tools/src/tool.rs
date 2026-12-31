//! Native tool definitions, execution and progress reporting.
//! Sawyer adapts each selected tool to the shared runtime tool interface.

use async_trait::async_trait;
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;

use sawyer_runtime_interfaces::{AbortSignal, NestedCalls, TimeoutPolicy, ToolBehavior};

use crate::{AgentToolResult, ToolExecutionMode};

/// The error of a tool call.
///
/// An error has one of two states:
/// - Known: the call failed, and the tool knows the state that it left. A
///   call that changed nothing is the usual case. The model gets the text as
///   an error result.
/// - Unknown: the call started an effect, and the tool does not know if the
///   effect is complete. See [`ToolError::unknown`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ToolError {
    message: String,
    unknown: bool,
}

impl ToolError {
    /// A known error: the model gets `message` as the error result of the
    /// call.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unknown: false,
        }
    }

    /// An error after the start of an effect: the tool does not know the
    /// state that the call left. For example, a file was opened with
    /// truncate, and the write of its content failed.
    ///
    /// The run records the call with an unknown result, and it does not
    /// tell the model that the call failed. `reason` is the text for the
    /// person who decides the next step.
    ///
    /// Give this error only after the start of the effect. An error before
    /// it is a known error: a result that is unknown stops the run.
    pub fn unknown(reason: impl Into<String>) -> Self {
        Self {
            message: reason.into(),
            unknown: true,
        }
    }

    /// The result of the call is not known: see [`ToolError::unknown`].
    pub fn is_unknown(&self) -> bool {
        self.unknown
    }
}

/// Message returned when a tool call is aborted before execution starts.
pub const ABORTED_MESSAGE: &str = include_str!("../prompts/tool-operation-aborted.md");

/// Progress sink passed to [`AgentTool::execute`].
///
/// Streaming tools send partial [`AgentToolResult`] updates while work runs.
/// The controller forwards each update as a `ToolExecutionUpdate` event.
/// Passing `None` disables streaming updates.
pub type ToolProgressSender = UnboundedSender<AgentToolResult>;

#[async_trait]
pub trait AgentTool: Send + Sync {
    /// Unique tool name (matched against assistant `tool_use` blocks).
    fn name(&self) -> &str;

    /// Human-readable label for UI display. Defaults to [`AgentTool::name`].
    fn label(&self) -> &str {
        self.name()
    }

    /// One-line description for the model.
    fn description(&self) -> &str;

    /// JSON Schema for the tool's parameters.
    fn parameters(&self) -> Value;

    /// Per-tool execution mode override. If any tool in a batch is
    /// `Sequential`, the whole batch runs sequentially.
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        None
    }

    /// Execution lifecycle of this tool. Defaults to [`ToolBehavior::Async`].
    fn behavior(&self) -> ToolBehavior {
        ToolBehavior::Async
    }

    /// Timeout policy for synchronous runs of this tool.
    fn timeout_policy(&self) -> TimeoutPolicy {
        TimeoutPolicy::RuntimeDefault
    }

    /// Optional concise label for one invocation in job lists and UI views.
    fn label_for(&self, _args: &Value) -> Option<String> {
        None
    }

    /// True if the run can end a call of this tool at the abort signal by a
    /// drop of the execution. The result of the call is then the aborted
    /// error.
    ///
    /// The default is false: the tool reads its abort signal, or it runs to
    /// its end. Give true only for a tool that changes nothing and that
    /// needs no step of its own at an abort. Such a tool can ignore its
    /// abort signal.
    fn abort_by_drop(&self) -> bool {
        false
    }

    /// Execute the call. Return `Err` on failure (the loop renders it as an
    /// error tool result) rather than encoding errors in the result content.
    ///
    /// `args` have already been validated/coerced against [`Self::parameters`].
    /// A tool may report progress by sending partial results on `on_update`;
    /// tools that do not stream ignore it.
    async fn execute(
        &self,
        tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError>;

    /// Execute the call with a handle that makes calls to other tools.
    ///
    /// The run gives this handle to each tool. A tool that makes no call to
    /// a different tool keeps the default, which calls [`AgentTool::execute`].
    ///
    /// Each call on `calls` is a nested call of this call. The run sends it
    /// through its normal authorization and dispatch, so a nested call that
    /// the policy denies does not run. The handle gives no permission.
    async fn execute_nested(
        &self,
        tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
        calls: NestedCalls,
    ) -> Result<AgentToolResult, ToolError> {
        drop(calls);
        self.execute(tool_call_id, args, signal, on_update).await
    }

    /// Execute with the runtime-allocated job ID when running asynchronously.
    async fn execute_with_job(
        &self,
        tool_call_id: &str,
        _job_id: Option<&str>,
        args: Value,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
        calls: NestedCalls,
    ) -> Result<AgentToolResult, ToolError> {
        self.execute_nested(tool_call_id, args, signal, on_update, calls)
            .await
    }
}
