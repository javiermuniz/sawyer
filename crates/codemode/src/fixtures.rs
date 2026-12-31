//! Parts for a test that replays a model on a real run with scripts.
//!
//! The test decides when a script calls a tool and when it ends. The real
//! `exec` tool gives each call to the run, as for a script of a real
//! engine.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::FuturesUnordered;
use futures::StreamExt;
use sawyer_runtime_interfaces::{
    AbortSignal, NestedCalls, Tool, ToolCompletion, ToolDefinition, ToolEvent, ToolEventStream,
    ToolInvocation,
};
use sawyer_tools::native_tool::{RemoteTool, SelectedTool};
use sawyer_tools::{
    AgentTool, AgentToolResult, EnvError, ExecOptions, ExecResult, ExecutionEnv, FileInfo,
    ToolError, ToolExecutionMode, ToolProgressSender, ABORTED_MESSAGE,
};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::engine::{
    Failure, Limits, ScriptApi, ScriptCall, ScriptClock, ScriptEngine, ScriptError, ScriptHost,
    ScriptOutput, ServerDeclarations, ServerSpec, ToolSpec,
};

/// One command of a test for a script of a [`TraceEngine`].
pub enum ScriptCommand {
    /// The script calls the tool `name` with the arguments `args`.
    Call { name: String, args: Value },
    /// The script ends: it returns, or it throws an exception.
    Finish { returns: bool },
}

/// How a script of a [`TraceEngine`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptEnd {
    Return,
    Exception,
    CallLimit,
    /// `exec` dropped the script, at the abort signal of its call.
    Dropped,
}

/// One script of a [`TraceEngine`].
pub struct TraceScript {
    /// The commands of the test for this script.
    pub commands: mpsc::UnboundedReceiver<ScriptCommand>,
    /// The engine calls this function one time, at the end of the script.
    pub ended: Box<dyn FnOnce(ScriptEnd) + Send>,
}

/// An engine with no script language. Its function gets the source text,
/// the script API, and the clock of each script that starts, and it gives
/// the commands of that script. The engine does not read the clock: the
/// test can give it time with [`ScriptClock::advance`]. The engine obeys the engine contract: the end of its
/// future drops the calls of the script.
pub struct TraceEngine<F>(F);

impl<F> TraceEngine<F>
where
    F: Fn(&str, &[String], &ScriptClock) -> TraceScript + Send + Sync,
{
    /// `start` gets the source text, the script API, and the clock of a
    /// script.
    pub fn new(start: F) -> Self {
        Self(start)
    }
}

/// Reports the end of a script when the engine future ends or drops.
struct Stop(Option<Box<dyn FnOnce(ScriptEnd) + Send>>);

impl Stop {
    fn end(&mut self, end: ScriptEnd) {
        if let Some(ended) = self.0.take() {
            ended(end);
        }
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        // No end yet: `exec` dropped the script.
        self.end(ScriptEnd::Dropped);
    }
}

#[async_trait]
impl<F> ScriptEngine for TraceEngine<F>
where
    F: Fn(&str, &[String], &ScriptClock) -> TraceScript + Send + Sync,
{
    fn language(&self) -> &'static str {
        "Trace"
    }

    fn declarations(&self, _: &[ToolSpec]) -> String {
        String::new()
    }

    fn server_declarations(&self, servers: &[ServerSpec], _: usize) -> ServerDeclarations {
        ServerDeclarations::with_no_text(servers)
    }

    fn example(&self, _: &[ToolSpec]) -> Option<String> {
        None
    }

    async fn run(
        &self,
        source: &str,
        api: &ScriptApi,
        limits: Limits,
        clock: ScriptClock,
        host: Arc<dyn ScriptHost>,
    ) -> Result<ScriptOutput, ScriptError> {
        // The function of the test gets each name of the script API.
        let names: Vec<String> = api.names().map(str::to_owned).collect();
        let TraceScript {
            mut commands,
            ended,
        } = (self.0)(source, &names, &clock);
        let mut stop = Stop(Some(ended));
        let mut calls = FuturesUnordered::new();
        let mut number = 0;
        loop {
            tokio::select! {
                Some(command) = commands.recv() => match command {
                    ScriptCommand::Call { .. } if number >= limits.max_tool_calls => {
                        stop.end(ScriptEnd::CallLimit);
                        return Err(ScriptError { failure: Failure::CallLimit, console: String::new() });
                    }
                    ScriptCommand::Call { name, args } => {
                        number += 1;
                        let (host, clock) = (host.clone(), &clock);
                        calls.push(async move {
                            let call = ScriptCall { number, name: &name, args, clock };
                            host.call(call).await
                        });
                    }
                    // The end of the script. It drops each call.
                    ScriptCommand::Finish { returns: true } => {
                        stop.end(ScriptEnd::Return);
                        return Ok(ScriptOutput::default());
                    }
                    ScriptCommand::Finish { returns: false } => {
                        stop.end(ScriptEnd::Exception);
                        return Err(ScriptError {
                            failure: Failure::Exception {
                                message: "the trace ends the script".into(),
                                line: None,
                                column: None,
                            },
                            console: String::new(),
                        });
                    }
                },
                // The script got the result of a call.
                Some(_) = calls.next() => {}
                else => std::future::pending::<()>().await,
            }
        }
    }
}

/// The body of a tool of a test: it runs until the test opens its gate, or
/// until its abort signal.
pub async fn until_gate_or_abort(
    open: oneshot::Receiver<()>,
    signal: Option<AbortSignal>,
) -> Result<AgentToolResult, ToolError> {
    let signal = signal.expect("the run gives each tool its signal");
    tokio::select! {
        _ = open => Ok(AgentToolResult::text("ran")),
        () = signal.wait() => Err(ToolError::new(ABORTED_MESSAGE.trim_end())),
    }
}

/// A tool of a test. `start` gets the id and the arguments of each call,
/// and it gives the gate of that call. The call runs until the test opens
/// the gate, or until its abort signal.
pub struct GatedTool<F> {
    name: &'static str,
    parameters: Value,
    start: F,
}

impl<F> GatedTool<F>
where
    F: Fn(&str, &Value) -> oneshot::Receiver<()> + Send + Sync,
{
    /// `parameters` is the JSON Schema of the arguments.
    pub fn new(name: &'static str, parameters: Value, start: F) -> Self {
        Self {
            name,
            parameters,
            start,
        }
    }
}

#[async_trait]
impl<F> AgentTool for GatedTool<F>
where
    F: Fn(&str, &Value) -> oneshot::Receiver<()> + Send + Sync,
{
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "Runs until the trace ends it."
    }

    fn parameters(&self) -> Value {
        self.parameters.clone()
    }

    async fn execute(
        &self,
        id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        _: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let open = (self.start)(id, &args);
        until_gate_or_abort(open, signal).await
    }
}

/// One command of a test for a call of a [`WriterTool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteCommand {
    /// The tool has its effect: it opens its file.
    Open,
    /// The tool ends, with a result or with an error.
    End { error: bool },
}

/// A tool of a test with the mode and the two ends of `write`.
///
/// - A call runs alone: the mode of the tool is sequential.
/// - The tool does not read its abort signal, and the run cannot end it by
///   a drop. It ends only at the command of the test.
/// - An error before the effect is a known error. An error after the effect
///   is an unknown result: see [`ToolError::unknown`].
///
/// `start` gets the id and the arguments of each call, and it gives the
/// commands of that call. `effect` gets the arguments of a call at its
/// effect.
pub struct WriterTool<F, G> {
    name: &'static str,
    parameters: Value,
    start: F,
    effect: G,
}

impl<F, G> WriterTool<F, G>
where
    F: Fn(&str, &Value) -> mpsc::UnboundedReceiver<WriteCommand> + Send + Sync,
    G: Fn(&Value) + Send + Sync,
{
    /// `parameters` is the JSON Schema of the arguments.
    pub fn new(name: &'static str, parameters: Value, start: F, effect: G) -> Self {
        Self {
            name,
            parameters,
            start,
            effect,
        }
    }
}

#[async_trait]
impl<F, G> AgentTool for WriterTool<F, G>
where
    F: Fn(&str, &Value) -> mpsc::UnboundedReceiver<WriteCommand> + Send + Sync,
    G: Fn(&Value) + Send + Sync,
{
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "Changes a file when the trace tells it to."
    }

    fn parameters(&self) -> Value {
        self.parameters.clone()
    }

    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }

    async fn execute(
        &self,
        id: &str,
        args: Value,
        _: Option<AbortSignal>,
        _: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let mut commands = (self.start)(id, &args);
        let mut opened = false;
        loop {
            match commands.recv().await {
                Some(WriteCommand::Open) => {
                    opened = true;
                    (self.effect)(&args);
                }
                Some(WriteCommand::End { error: false }) => {
                    return Ok(AgentToolResult::text("wrote"));
                }
                Some(WriteCommand::End { error: true }) if opened => {
                    return Err(ToolError::unknown("the write did not complete"));
                }
                Some(WriteCommand::End { error: true }) => {
                    return Err(ToolError::new("the file did not open"));
                }
                // The test ended. The tool does not end by itself.
                None => std::future::pending::<()>().await,
            }
        }
    }
}

/// A tool of a test with the abort of a tool of an MCP server. `start` gets
/// the id and the arguments of each call, and it gives the gate of that
/// call. The call runs until the test opens the gate. At its abort signal,
/// the call ends with an unknown result: the server possibly did the work.
struct RemoteProbe<F> {
    definition: ToolDefinition,
    start: F,
}

impl<F> Tool for RemoteProbe<F>
where
    F: Fn(&str, &Value) -> oneshot::Receiver<()> + Send + Sync,
{
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn execute(&self, invocation: ToolInvocation, signal: AbortSignal) -> ToolEventStream<'_> {
        Box::pin(futures::stream::once(async move {
            let open = (self.start)(&invocation.call_id, &invocation.arguments);
            let completion = tokio::select! {
                _ = open => ToolCompletion::Known {
                    output: AgentToolResult::text("ran"),
                    error: false,
                },
                () = signal.wait() => ToolCompletion::Uncertain {
                    reason: "the call to the server ended with no known result".into(),
                },
            };
            ToolEvent::Complete(completion)
        }))
    }
}

/// The tool `name` of the configured MCP server `server`, for a test: see
/// [`RemoteProbe`]. `parameters` is the JSON Schema of the arguments.
pub fn remote_probe<F>(server: &str, name: &str, parameters: Value, start: F) -> SelectedTool
where
    F: Fn(&str, &Value) -> oneshot::Receiver<()> + Send + Sync + 'static,
{
    let definition = ToolDefinition {
        name: name.to_owned(),
        label: name.to_owned(),
        description: "Runs on a server until the trace ends it.".to_owned(),
        parameters,
    };
    let probe = RemoteProbe { definition, start };
    SelectedTool::Bound(Arc::new(RemoteTool::new(Arc::new(probe)).of_server(server)))
}

/// A tool with a record of each error that it gave. `seen` gets the id of
/// the call and the error.
///
/// After an unknown result of a nested call, the run gives the call of the
/// tool an unknown result too, and it holds the result that the tool gave.
/// The session then has no result message, so a test reads the error here.
pub struct RecordedTool<F> {
    name: String,
    tool: Arc<dyn AgentTool>,
    seen: F,
}

impl<F> RecordedTool<F>
where
    F: Fn(&str, &ToolError) + Send + Sync,
{
    pub fn new(tool: Arc<dyn AgentTool>, seen: F) -> Self {
        Self {
            name: tool.name().to_owned(),
            tool,
            seen,
        }
    }

    /// Use a historical name to create a session for a resume test.
    pub fn with_name(mut self, name: &str) -> Self {
        self.name = name.to_owned();
        self
    }
}

#[async_trait]
impl<F> AgentTool for RecordedTool<F>
where
    F: Fn(&str, &ToolError) + Send + Sync,
{
    fn name(&self) -> &str {
        &self.name
    }

    fn label(&self) -> &str {
        self.tool.label()
    }

    fn description(&self) -> &str {
        self.tool.description()
    }

    fn parameters(&self) -> Value {
        self.tool.parameters()
    }

    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        self.tool.execution_mode()
    }

    fn behavior(&self) -> sawyer_tools::ToolBehavior {
        self.tool.behavior()
    }

    fn timeout_policy(&self) -> sawyer_tools::TimeoutPolicy {
        self.tool.timeout_policy()
    }

    fn label_for(&self, args: &Value) -> Option<String> {
        self.tool.label_for(args)
    }

    fn abort_by_drop(&self) -> bool {
        self.tool.abort_by_drop()
    }

    async fn execute(
        &self,
        tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        self.tool
            .execute(tool_call_id, args, signal, on_update)
            .await
    }

    async fn execute_nested(
        &self,
        tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
        calls: NestedCalls,
    ) -> Result<AgentToolResult, ToolError> {
        let result = self
            .tool
            .execute_nested(tool_call_id, args, signal, on_update, calls.clone())
            .await;
        // The Sawyer controller must support the gate. A repeated seal is safe.
        assert!(
            calls.seal_starts(),
            "the Sawyer host must support a start gate"
        );
        if let Err(error) = &result {
            (self.seen)(tool_call_id, error);
        }
        result
    }
}

/// An environment of a test with no files. `start` gets each command, and
/// it gives the gate of that command. The command runs until the test opens
/// the gate, or until its abort signal. A real tool on this environment,
/// for example the read-only `bash`, makes its own checks before the
/// command.
pub struct GatedEnv<F> {
    cwd: PathBuf,
    start: F,
}

impl<F> GatedEnv<F>
where
    F: Fn(&str) -> oneshot::Receiver<()> + Send + Sync,
{
    pub fn new(start: F) -> Self {
        Self {
            cwd: PathBuf::from("."),
            start,
        }
    }
}

fn no_files<T>() -> Result<T, EnvError> {
    Err(EnvError::other("the environment of the trace has no files"))
}

#[async_trait]
impl<F> ExecutionEnv for GatedEnv<F>
where
    F: Fn(&str) -> oneshot::Receiver<()> + Send + Sync,
{
    fn cwd(&self) -> &Path {
        &self.cwd
    }
    async fn read_text_file(&self, _: &Path) -> Result<String, EnvError> {
        no_files()
    }
    async fn write_file(&self, _: &Path, _: &[u8]) -> Result<(), EnvError> {
        no_files()
    }
    async fn append_file(&self, _: &Path, _: &[u8]) -> Result<(), EnvError> {
        no_files()
    }
    async fn exists(&self, _: &Path) -> Result<bool, EnvError> {
        no_files()
    }
    async fn file_info(&self, _: &Path) -> Result<FileInfo, EnvError> {
        no_files()
    }
    async fn list_dir(&self, _: &Path) -> Result<Vec<FileInfo>, EnvError> {
        no_files()
    }
    async fn create_dir_all(&self, _: &Path) -> Result<(), EnvError> {
        no_files()
    }
    async fn remove(&self, _: &Path, _: bool) -> Result<(), EnvError> {
        no_files()
    }
    async fn exec(&self, command: &str, options: ExecOptions) -> Result<ExecResult, EnvError> {
        let open = (self.start)(command);
        let aborted = until_gate_or_abort(open, options.signal).await.is_err();
        Ok(ExecResult {
            exit_code: Some(0),
            aborted,
            ..Default::default()
        })
    }
}
