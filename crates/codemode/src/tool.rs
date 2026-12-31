//! The `exec` tool: one script that calls other tools.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use futures::FutureExt;
use sawyer_agent::composition::{NestedStatus, NestedToolCall};
use sawyer_runtime_interfaces::{
    AbortSignal, ClosedCall, NestedCalls, NestedOutcome, NestedPending, NESTED_UNAVAILABLE,
};
use sawyer_runtime_messages::InputContent;
use sawyer_tools::native_tool::SelectedTool;
use sawyer_tools::truncate::{format_size, truncate_head};
use sawyer_tools::{AgentTool, AgentToolResult, ToolError, ToolProgressSender, ABORTED_MESSAGE};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::engine::{
    Failure, Limits, ScriptApi, ScriptCall, ScriptClock, ScriptEngine, ScriptError, ScriptHost,
    ServerDeclarations, CANCELLED, TIME_LIMIT_REACHED,
};
use crate::output_file::{self, Options};
use crate::quickjs::QuickJsEngine;
use crate::selector::{ScriptSelector, Selected};
use crate::settings::{LIMITS_KEY, MCP_API_KEY, TIMEOUT_KEY};

/// The name of the code mode tool.
pub const EXEC: &str = "exec";

/// The tool name before the rename. Use it only for stored sessions, never for the tool list.
pub const STORED_SCRIPT_NAME: &str = "run_code";

const DESCRIPTION: &str = include_str!("../prompts/exec-description.md");

/// The error text of a call after a new prompt of the user redirected the
/// run. The script still runs, and each later call gets this text.
const REDIRECTED: &str = "a new prompt redirected the run, so this call did not run";

/// The error text of a call above the limit of the run for one script.
const TOO_MANY_CALLS: &str = "the run takes no more tool calls from this script";

/// The error text of a call after a call of the script with no known result.
const AFTER_UNKNOWN: &str = "an earlier call of this script has no known result";

/// The error text of a call in a run that takes no call from a script.
const NO_NESTED_CALLS: &str = "this run cannot make a tool call from a script";

/// The sentence of the description for a tool that writes the full output
/// of a script to a file.
const FULL_OUTPUT: &str = " The full output then goes to a file, and the result gives its path.";

/// The rule of the description for the tools of the MCP servers.
const MCP_RULE: &str = "\n- The tools of the MCP servers are async functions on the global \
    `mcp` object, with one object for each server: `mcp.<server>.<tool>(args)`. Use bracket \
    access for a name that is not an identifier: `mcp[\"my-server\"][\"create-issue\"](args)`.";

/// The title of the report of the tool calls of a script that failed.
const REPORT_TITLE: &str = "[tool calls]";

/// The end of a report with one call or more: the meaning of each state.
///
/// The text does not say that a call with the state `failed` ran. The run
/// also gives an error result to a call that it cannot start at the
/// dispatch (javiermuniz/sawyer-runtime#19), and the list has no error text.
pub(crate) const REPORT_STATES: &str = "A call with the state `completed` ran. \
    A call with the state `failed` gave an error: the error text is not in this list, \
    and an effect of that call can exist. \
    A call with the state `skipped` did not run. \
    A call with the state `result unknown` started, and its result is not known. \
    A call that is not in this list did not run.";

/// The end of the sentence about the calls with an unknown result in a
/// report: see [`after_unknown`].
const REPORT_AFTER_UNKNOWN: &str = "an unknown result, so an effect of such a call can exist. \
    After an unknown result, the run starts no call of the script. \
    Thus a call with the state `skipped (nested_unknown)` did not run, \
    and each later call of the script is not in this list.";

/// The report of a script with no call in the list of the run.
const REPORT_NO_CALLS: &str = "No tool call of this script ran.";

/// The report in a run that does not give the list of the calls.
const REPORT_NO_LIST: &str = "The run did not give the list of the tool calls of this script. \
    A tool call of the script possibly ran.";

/// Runs a script that calls a fixed set of tools.
///
/// Each call of a script is a nested call of the `exec` call. The run
/// sends it through the same path as a call of the model: the tool catalog,
/// the argument schema, the authorization policy, a committed grant, and a
/// committed receipt. The tool itself decides nothing and executes no tool.
/// See [`sawyer_runtime_interfaces::NestedCalls`].
///
/// The identity of a nested call is `<exec call id>.<number>`. The
/// numbers start at 1, in the order of the calls. The runtime makes the
/// identity, and the host sees it in each authorization request.
///
/// If a script fails, the result has a report of its calls: see
/// [`ExecTool::execute_nested`].
pub struct ExecTool {
    engine: Arc<dyn ScriptEngine>,
    /// The tools that a script can call.
    api: Arc<ScriptApi>,
    limits: Limits,
    /// The directory for the full output of a script: see
    /// [`Options::output_dir`].
    output_dir: Option<PathBuf>,
    description: String,
}

impl ExecTool {
    /// Build the tool from the current tool selection, with the default
    /// engine, the default limits, and the default selector.
    ///
    /// See [`ScriptSelector`] for the tools that go into the script API.
    ///
    /// Returns `None` if no tool is left, because the script API is then empty.
    pub fn from_selection(selected: &[SelectedTool]) -> Option<Self> {
        Self::from_view(selected, &ScriptSelector::default())
    }

    /// Build the tool for one run from `view`: the tools of that run. A
    /// tool goes into the script API only if `view` contains it, and
    /// `selector` selects it.
    ///
    /// The script API of a run must come from the tools of that run. In
    /// plan mode, the tools of the run are the read-only view, so a script
    /// has no native tool that writes. A tool that was made for a different
    /// list keeps the script API of that list.
    ///
    /// Returns `None` if no tool is left, because the script API is then empty.
    pub fn from_view(view: &[SelectedTool], selector: &ScriptSelector) -> Option<Self> {
        Self::from_view_with(Arc::new(QuickJsEngine), view, selector, Options::default())
    }

    /// As [`ExecTool::from_view`], for `engine`, with the limits and the
    /// output directory of `options`.
    pub fn from_view_with(
        engine: Arc<dyn ScriptEngine>,
        view: &[SelectedTool],
        selector: &ScriptSelector,
        options: Options,
    ) -> Option<Self> {
        let selected = selector.select(view);
        if selected.is_empty() {
            return None;
        }
        // The size limit of the MCP declarations can remove each server.
        let tool = Self::of_selected(engine, selected, options);
        let any = tool.api.names().next().is_some();
        any.then_some(tool)
    }

    /// Build the tool for `engine`, with no file for the full output of a
    /// script. See [`ExecTool::with_options`].
    pub fn new(
        engine: Arc<dyn ScriptEngine>,
        tools: &[Arc<dyn AgentTool>],
        limits: Limits,
    ) -> Self {
        let options = Options {
            limits,
            output_dir: None,
        };
        Self::with_options(engine, tools, options)
    }

    /// Build the tool for `engine`. A script can call each tool in `tools`,
    /// so the caller is responsible for the selection. The tool uses the
    /// name, the description, and the schema of each one. The run executes
    /// the calls, so each tool must also be a tool of the run.
    ///
    /// The description of the tool has the limits of `options`.
    pub fn with_options(
        engine: Arc<dyn ScriptEngine>,
        tools: &[Arc<dyn AgentTool>],
        options: Options,
    ) -> Self {
        let mut selected = Selected::default();
        for tool in tools {
            selected.add_native(tool.as_ref());
        }
        Self::of_selected(engine, selected, options)
    }

    /// Build the tool for the script API `selected`.
    ///
    /// The declarations of the MCP tools have a size limit:
    /// [`Limits::mcp_api_bytes`]. A server that has no room in that limit
    /// is not in the script API, and the description names it. Thus a
    /// script has a function only for a tool that the model has the
    /// declaration of.
    fn of_selected(engine: Arc<dyn ScriptEngine>, selected: Selected, options: Options) -> Self {
        let Options { limits, output_dir } = options;
        let Selected {
            tools,
            alone,
            mut servers,
        } = selected;
        // The limit 0: a script has no MCP tool. The user decided this, so
        // the description does not name the servers.
        if limits.mcp_api_bytes == 0 {
            servers.clear();
        }
        let declared = engine.server_declarations(&servers, limits.mcp_api_bytes);
        servers.retain(|server| declared.servers.contains(&server.name));
        let api = ScriptApi {
            tools: tools.iter().map(|tool| tool.name.clone()).collect(),
            servers: servers
                .iter()
                .map(|server| {
                    let tools = server.tools.iter().map(|tool| tool.name.clone());
                    (server.name.clone(), tools.collect())
                })
                .collect(),
        };
        let mcp = !api.servers.is_empty();
        let mut description = DESCRIPTION
            .trim_end()
            .replace("{language}", engine.language())
            .replace("{timeout_secs}", &limits.timeout.as_secs().to_string())
            .replace("{memory}", &format_size(limits.memory_bytes))
            .replace("{max_tool_calls}", &limits.max_tool_calls.to_string())
            .replace("{parallel_calls}", &limits.parallel_calls.to_string())
            .replace("{output_size}", &format_size(limits.output_bytes))
            .replace("{output_lines}", &limits.output_lines.to_string())
            .replace(
                "{full_output}",
                output_dir.as_ref().map_or("", |_| FULL_OUTPUT),
            )
            .replace("{alone}", &alone_rule(&alone))
            .replace("{mcp}", if mcp { MCP_RULE } else { "" })
            .replace(
                "{access}",
                if mcp { "`tools` and `mcp`" } else { "`tools`" },
            )
            .replace(
                "{mcp_end}",
                &if mcp { mcp_end_rule() } else { String::new() },
            )
            // The declarations and the notes come last, in one step: a
            // description of a tool can have the text of a placeholder, and
            // a description of a tool of an MCP server is the text of that
            // server.
            .replace(
                "{declarations}{mcp_notes}",
                &(engine.declarations(&tools) + &mcp_notes(&declared)),
            );
        if let Some(example) = engine.example(&tools) {
            description.push_str("\n\nExample:\n");
            description.push_str(&example);
        }
        Self {
            engine,
            api: Arc::new(api),
            limits,
            output_dir,
            description,
        }
    }

    /// The text of `render` for the model. `render` gives the output of a
    /// script within the output limits that it gets.
    ///
    /// If a part of the output is not in the text, the full output goes to
    /// a file in the output directory, and the text ends with the path:
    /// see [`crate::output_file`]. `call` is the id of the `exec` call.
    async fn within_limits(
        &self,
        call: &str,
        render: impl Fn(&Limits) -> Rendered + Send,
    ) -> String {
        let shown = render(&self.limits);
        let Some(dir) = self.output_dir.clone().filter(|_| shown.cut) else {
            return shown.text;
        };
        let no_limit = Limits {
            output_bytes: usize::MAX,
            output_lines: usize::MAX,
            ..self.limits
        };
        let full = render(&no_limit).text;
        let call = call.to_owned();
        // The output can be large, so the write does not use an async worker.
        let saved = tokio::task::spawn_blocking(move || output_file::save(&dir, &call, &full))
            .await
            .unwrap_or_else(|error| Err(std::io::Error::other(error)));
        let notice = match saved {
            Ok(path) => format!(
                "[Full output: {}. Sawyer keeps this file until {}.]",
                path.display(),
                output_file::kept_until()
            ),
            Err(error) => format!("[The full output was not saved: {error}]"),
        };
        format!("{}\n\n{notice}", shown.text)
    }

    /// The names of the tools that a script can call: the native tools,
    /// and then the tools of each MCP server.
    pub fn script_tool_names(&self) -> Vec<&str> {
        self.api.names().collect()
    }
}

#[derive(Deserialize)]
struct ExecArgs {
    code: String,
}

#[async_trait]
impl AgentTool for ExecTool {
    fn name(&self) -> &str {
        EXEC
    }

    fn behavior(&self) -> sawyer_tools::ToolBehavior {
        sawyer_tools::ToolBehavior::Sync
    }

    fn timeout_policy(&self) -> sawyer_tools::TimeoutPolicy {
        sawyer_tools::TimeoutPolicy::ToolManaged
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": format!("The {} source of the script", self.engine.language())
                }
            },
            "required": ["code"],
            "additionalProperties": false
        })
    }

    /// Run a script in a run that takes no call from a script. The script
    /// runs, and each of its tool calls is an exception.
    async fn execute(
        &self,
        tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        self.run_script(tool_call_id, args, signal, None).await
    }

    /// Run a script. Each tool call of the script is a nested call on
    /// `calls`.
    ///
    /// A script that fails can have effects already. Thus the result of a
    /// script that failed, or that a cancellation stopped, has a report:
    /// each call of the script that the run has, with its end. The report
    /// comes from the list of the run ([`NestedCalls::close`]): the tool
    /// keeps no record of the calls. The run writes the list into the
    /// result message of the `exec` call.
    async fn execute_nested(
        &self,
        tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
        calls: NestedCalls,
    ) -> Result<AgentToolResult, ToolError> {
        self.run_script(tool_call_id, args, signal, Some(calls))
            .await
    }
}

impl ExecTool {
    /// Run the script of call `tool_call_id`. `calls`: the handle of a run
    /// that takes the calls of a script. `None`: the run takes no call.
    async fn run_script(
        &self,
        tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        calls: Option<NestedCalls>,
    ) -> Result<AgentToolResult, ToolError> {
        let args: ExecArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::new(format!("invalid exec arguments: {e}")))?;
        let aborted = ABORTED_MESSAGE.trim_end();
        // No script starts, so no call ran.
        if signal.as_ref().is_some_and(AbortSignal::aborted) {
            return Err(ToolError::new(aborted));
        }
        let host = Arc::new(Host {
            api: self.api.clone(),
            calls: calls.clone().unwrap_or_else(NestedCalls::unavailable),
            signal: signal.clone().unwrap_or_default(),
            permits: Semaphore::new(self.limits.parallel_calls),
            timeout: self.limits.timeout,
            unfinished: Mutex::default(),
        });
        let clock = ScriptClock::default();
        // Drop the engine and its local queue before reading dispatch notices.
        let outcome = tokio::select! {
            biased;
            () = host.signal.wait() => None,
            result = self.engine.run(&args.code, &self.api, self.limits, clock.clone(), host.clone()) => Some(result),
        };
        let outcome = match outcome {
            None
            | Some(Err(ScriptError {
                failure: Failure::TimeLimit,
                ..
            })) => outcome,
            Some(result) => match host.finish(&clock).await {
                Finish::Complete => Some(result),
                Finish::Cancelled => None,
                Finish::TimeLimit => Some(Err(ScriptError {
                    failure: Failure::TimeLimit,
                    console: match result {
                        Ok(output) => output.console,
                        Err(error) => error.console,
                    },
                })),
            },
        };
        // Close before rendering, also on success and on hosts without a gate.
        // Close aborts reads. A write that already started runs to its end.
        let closed = match calls {
            Some(calls) => calls.close().await,
            None => Some(Vec::new()),
        };
        let (cause, console) = match outcome {
            Some(Ok(output)) => {
                let render = |limits: &Limits| {
                    render_output(output.value.as_deref(), &output.console, limits)
                };
                let text = self.within_limits(tool_call_id, render).await;
                return Ok(AgentToolResult::text(text));
            }
            Some(Err(error)) => (failure_text(&error.failure, &self.limits), error.console),
            None => (aborted.to_owned(), String::new()),
        };
        let report = report(tool_call_id, closed);
        let render = |limits: &Limits| render_error(&cause, &report, &console, limits);
        Err(ToolError::new(
            self.within_limits(tool_call_id, render).await,
        ))
    }
}

/// The report of the tool calls of a script that failed, for the model.
/// `closed` is the answer of the run to [`NestedCalls::close`], and `parent`
/// is the id of the `exec` call.
fn report(parent: &str, closed: Option<Vec<ClosedCall>>) -> String {
    let body = match closed {
        None => REPORT_NO_LIST.to_owned(),
        Some(calls) if calls.is_empty() => REPORT_NO_CALLS.to_owned(),
        Some(calls) => {
            let calls: Vec<NestedToolCall> = calls
                .into_iter()
                .map(|call| NestedToolCall::closed(parent, call))
                .collect();
            let unknown =
                after_unknown(&calls).map_or_else(String::new, |text| format!("\n{text}"));
            format!(
                "{}\n{REPORT_STATES}{unknown}",
                NestedToolCall::report(&calls)
            )
        }
    };
    format!("{REPORT_TITLE}\n{body}")
}

/// The sentences of a report about the calls with an unknown result. `None`:
/// each call of `calls` has a known end.
///
/// A call with an unknown result is the cause of each later call that did
/// not run. The run skips each call of the script that did not start, and
/// it refuses each later call with no record. The model must see three
/// different facts: the effect of the first call can exist, and the other
/// two kinds of call did not run.
fn after_unknown(calls: &[NestedToolCall]) -> Option<String> {
    let numbers: Vec<&str> = calls
        .iter()
        .filter(|call| call.status == NestedStatus::Unknown)
        .map(NestedToolCall::number)
        .collect();
    let subject = match numbers.as_slice() {
        [] => return None,
        [one] => format!("Call {one} has"),
        many => format!("Calls {} have", many.join(", ")),
    };
    Some(format!("{subject} {REPORT_AFTER_UNKNOWN}"))
}

/// Sends the tool calls of one script to the run.
struct Host {
    /// The script API. The run has more tools than these.
    api: Arc<ScriptApi>,
    /// The handle of the `exec` call. Each call on it is a nested call
    /// with its own authorization.
    calls: NestedCalls,
    signal: AbortSignal,
    /// One place for each call that can run at the same time.
    permits: Semaphore,
    /// The time limit of the script.
    timeout: Duration,
    /// Only MCP calls that the engine dropped before their receipt.
    unfinished: Mutex<Vec<Remote>>,
}

enum Finish {
    Complete,
    TimeLimit,
    Cancelled,
}

enum Remote {
    Notice(NestedPending),
    Receipt(BoxFuture<'static, NestedOutcome>),
    #[cfg(test)]
    CheckSeal(sawyer_runtime_interfaces::nested::NestedStartGate),
}

/// The engine drops its call futures on exit. Keep the outstanding wait
/// for an MCP call, not its output or the permit for another call.
struct InFlight<'a> {
    save: Option<&'a Mutex<Vec<Remote>>>,
    notice: Option<NestedPending>,
    receipt: Option<BoxFuture<'static, NestedOutcome>>,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        let Some(save) = self.save else { return };
        let wait = self
            .notice
            .take()
            .map(Remote::Notice)
            .or_else(|| self.receipt.take().map(Remote::Receipt));
        if let Some(wait) = wait {
            save.lock().expect("MCP waits").push(wait);
        }
    }
}

impl Host {
    async fn finish(&self, clock: &ScriptClock) -> Finish {
        if self.signal.aborted() {
            return Finish::Cancelled;
        }
        if clock.elapsed() >= self.timeout {
            return Finish::TimeLimit;
        }
        // The controller posts each notice before checking the gate. Seal first.
        // A dispatch after the scan cannot enter the tool.
        if !self.calls.seal_starts() {
            return Finish::Complete;
        }
        let waits = std::mem::take(&mut *self.unfinished.lock().expect("MCP waits"));
        let mut receipts = Vec::new();
        for wait in waits {
            match wait {
                #[cfg(test)]
                Remote::CheckSeal(gate) => assert!(gate.is_sealed(), "scan before seal"),
                Remote::Receipt(receipt) => receipts.push(receipt),
                Remote::Notice(mut pending) => {
                    if pending.started().now_or_never() == Some(true) {
                        receipts.push(pending.outcome().boxed());
                    }
                }
            }
        }
        if receipts.is_empty() {
            return Finish::Complete;
        }
        // The calls already run in parallel. One deadline covers all receipts.
        let left = self.timeout.saturating_sub(clock.elapsed());
        tokio::select! {
            biased;
            () = self.signal.wait() => Finish::Cancelled,
            () = tokio::time::sleep(left) => Finish::TimeLimit,
            () = async { for receipt in receipts { receipt.await; } } => {
                if clock.elapsed() >= self.timeout { Finish::TimeLimit } else { Finish::Complete }
            }
        }
    }
}

#[async_trait]
impl ScriptHost for Host {
    async fn call(&self, call: ScriptCall<'_>) -> Result<String, String> {
        // After a cancellation, no call starts and no question goes out.
        if self.signal.aborted() {
            return Err(CANCELLED.into());
        }
        // The engine gives a script only the functions of the script API.
        // This check does not depend on that: the catalog of the run has
        // each tool of the run, and a script must not reach the others.
        if !self.api.has(call.name) {
            return Err(format!("no tool with the name {}", call.name));
        }
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| CANCELLED.to_string())?;
        // The call possibly waited for its place. A script that was stopped
        // during that wait starts no call: the cancellation and the time
        // limit can come before the engine drops the call.
        //
        // No await is between these two checks and `begin`, and `begin`
        // sends the call to the run before it returns. Thus the script
        // cannot stop between a check and the send. Keep it so: an await
        // here opens the window again.
        if self.signal.aborted() {
            return Err(CANCELLED.into());
        }
        if call.clock.elapsed() >= self.timeout {
            return Err(TIME_LIMIT_REACHED.into());
        }
        // The API check above leaves only native tools and MCP tools.
        let remote = !self.api.tools.iter().any(|name| name == call.name);
        let mut flight = InFlight {
            save: remote.then_some(&self.unfinished),
            notice: Some(self.calls.begin(call.name, call.args)),
            receipt: None,
        };
        let wait = call.clock.wait_for_decision();
        let started = flight.notice.as_mut().expect("new call").started().await;
        let pending = flight.notice.take().expect("dispatch notice");
        let _tool = call.clock.run_tool();
        drop(wait);
        let outcome = if remote && started {
            flight.receipt = Some(pending.outcome().boxed());
            let outcome = flight.receipt.as_mut().expect("MCP receipt").await;
            flight.receipt = None;
            outcome
        } else {
            pending.outcome().await
        };
        match outcome {
            NestedOutcome::Completed {
                output,
                error: false,
            } => Ok(text_of(&output)),
            NestedOutcome::Completed {
                output,
                error: true,
            } => Err(text_of(&output)),
            NestedOutcome::Skipped { code, text } | NestedOutcome::NotRun { code, text } => {
                Err(skipped(&code, text))
            }
            NestedOutcome::Unknown { reason } => {
                Err(format!("the result of the call is not known: {reason}"))
            }
        }
    }
}

/// The sentence of the description about the tools that run alone. `names`
/// has the names of these tools in the script API.
fn alone_rule(names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let names: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    format!(
        " A call to {} runs alone: it waits for the calls that run, and no other call starts \
         until it ends.",
        names.join(" or ")
    )
}

/// The wait and its limit apply only to running MCP calls.
fn mcp_end_rule() -> String {
    format!(
        "\n- When a script ends, no new tool starts. `exec` waits for running \
         MCP calls within the remaining script time. Only the time limit and cancellation can \
         abort a running MCP call. An unknown result stops the run. The user can raise the time limit with \
         `{LIMITS_KEY}.{TIMEOUT_KEY}`."
    )
}

/// The notes of the description after the declarations: the declarations
/// of the MCP tools, the level of detail if it is not the full one, and the
/// servers that are not in the script API.
fn mcp_notes(declared: &ServerDeclarations) -> String {
    let mut notes = String::new();
    if !declared.text.is_empty() {
        notes.push_str("\n\n");
        notes.push_str(&declared.text);
    }
    let limit = format!("the size limit `{LIMITS_KEY}.{MCP_API_KEY}`");
    if !declared.servers.is_empty() && !declared.property_docs {
        notes.push_str(&format!(
            "\n\nThe declarations of the MCP tools have no property descriptions, because the \
             full declarations are above {limit}."
        ));
    }
    if !declared.left_out.is_empty() {
        let names: Vec<String> = declared
            .left_out
            .iter()
            .map(|name| format!("`{name}`"))
            .collect();
        notes.push_str(&format!(
            "\n\nA script cannot call the tools of these MCP servers, because their \
             declarations are above {limit}: {}. Call these tools directly.",
            names.join(", ")
        ));
    }
    notes
}

/// The exception text of a call that did not run. `code` is a skip cause
/// code of the runtime.
fn skipped(code: &str, text: String) -> String {
    match code {
        "policy_denied" => format!("permission denied: {text}"),
        // The script ended, or the run was cancelled.
        "control_cancel" | "parent_ended" => CANCELLED.into(),
        "control_steer" => REDIRECTED.into(),
        "budget" => TOO_MANY_CALLS.into(),
        // The tool that the script called tried to call a tool.
        "nested_in_nested" => NO_NESTED_CALLS.into(),
        "nested_unknown" => AFTER_UNKNOWN.into(),
        NESTED_UNAVAILABLE => NO_NESTED_CALLS.into(),
        _ => text,
    }
}

/// The text that a script gets from a tool result. A script cannot use an
/// image, so an image becomes a short marker.
fn text_of(output: &AgentToolResult) -> String {
    output
        .content
        .iter()
        .map(|block| match block {
            InputContent::Text(text) => text.text.clone(),
            InputContent::Image(image) => format!("[image: {}]", image.mime_type),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of an output for the model.
struct Rendered {
    text: String,
    /// A part of the output is not in `text`.
    cut: bool,
}

/// The text of a script that ran to its end, within the output limits.
///
/// The result is the purpose of the script, so it gets the limits first.
/// The console output gets the part that the result does not use.
fn render_output(value: Option<&str>, console: &str, limits: &Limits) -> Rendered {
    let full = (limits.output_lines, limits.output_bytes);
    let alone = |text: &str| {
        let kept = keep_head(text, full, limits);
        Rendered {
            text: kept.text,
            cut: kept.cut,
        }
    };
    match (value, console.is_empty()) {
        (None, true) => alone("(no output)"),
        (Some(value), true) => alone(value),
        (None, false) => alone(console),
        (Some(value), false) => {
            let (result, console) = keep_both(value, console, limits);
            Rendered {
                text: format!("[console]\n{}\n\n[result]\n{}", console.text, result.text),
                cut: result.cut || console.cut,
            }
        }
    }
}

/// The cause of a failure, for the first line of the result.
fn failure_text(failure: &Failure, limits: &Limits) -> String {
    match failure {
        Failure::Exception {
            message,
            line: Some(line),
            column: Some(column),
        } => format!("Script error at line {line}, column {column}: {message}"),
        Failure::Exception { message, .. } => format!("Script error: {message}"),
        Failure::TimeLimit => format!(
            "Script stopped: it reached the time limit of {} seconds.",
            limits.timeout.as_secs_f64()
        ),
        Failure::MemoryLimit => format!(
            "Script stopped: it reached the memory limit of {}.",
            format_size(limits.memory_bytes)
        ),
        Failure::CallLimit => format!(
            "Script stopped: it reached the limit of {} tool calls.",
            limits.max_tool_calls
        ),
        Failure::Engine(message) => format!("Script engine error: {message}"),
    }
}

/// The part of the output limits that the cause of a failure can use: one
/// part in this number. A script decides the size of its exception message.
/// The report of the calls follows the cause, so a long cause must not remove
/// the report from the result.
const CAUSE_SHARE: usize = 4;

/// The text of a script that failed, within the output limits: the cause,
/// the report of the calls, and the console output.
///
/// The cause comes first, within its part of the limits. The report follows
/// it. The two get the limits first, so the truncation keeps them. The
/// console output gets the part that they do not use.
fn render_error(cause: &str, report: &str, console: &str, limits: &Limits) -> Rendered {
    let share = Limits {
        output_bytes: limits.output_bytes / CAUSE_SHARE,
        output_lines: (limits.output_lines / CAUSE_SHARE).max(1),
        ..*limits
    };
    let cause = keep_head(cause, (share.output_lines, share.output_bytes), &share);
    let top = format!("{}\n\n{report}", cause.text);
    if console.is_empty() {
        let kept = keep_head(&top, (limits.output_lines, limits.output_bytes), limits);
        return Rendered {
            text: kept.text,
            cut: cause.cut || kept.cut,
        };
    }
    let (top, console) = keep_both(&top, console, limits);
    Rendered {
        text: format!("{}\n\n[console]\n{}", top.text, console.text),
        cut: cause.cut || top.cut || console.cut,
    }
}

/// Keep the head of `first` within the output limits, and the head of
/// `second` within the part of the limits that `first` does not use.
fn keep_both(first: &str, second: &str, limits: &Limits) -> (Kept, Kept) {
    let first = keep_head(first, (limits.output_lines, limits.output_bytes), limits);
    let rest = (
        limits.output_lines.saturating_sub(first.lines),
        limits.output_bytes.saturating_sub(first.bytes),
    );
    let second = keep_head(second, rest, limits);
    (first, second)
}

/// The head of a text, and the size of the part that was kept.
struct Kept {
    /// The kept part. A notice follows it if a part was removed.
    text: String,
    lines: usize,
    bytes: usize,
    /// A part was removed.
    cut: bool,
}

/// Keep the head of `text` within `(max_lines, max_bytes)`. A notice names
/// the output limits of `limits`.
fn keep_head(text: &str, (max_lines, max_bytes): (usize, usize), limits: &Limits) -> Kept {
    let truncation = truncate_head(text, max_lines, max_bytes);
    if !truncation.truncated {
        return Kept {
            text: text.to_string(),
            lines: truncation.total_lines,
            bytes: text.len(),
            cut: false,
        };
    }
    let advice = "Return less data from the script.";
    let size = format_size(limits.output_bytes);
    let both = format!("{size}/{}-line limit", limits.output_lines);
    if truncation.output_lines > 0 {
        return Kept {
            text: format!(
                "{}\n\n[Showing lines 1-{} of {} ({both}). {advice}]",
                truncation.text, truncation.output_lines, truncation.total_lines
            ),
            lines: truncation.output_lines,
            bytes: truncation.text.len(),
            cut: true,
        };
    }
    // The first line alone is above the byte limit. Keep its head.
    let mut end = if max_lines == 0 {
        0
    } else {
        max_bytes.min(text.len())
    };
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let text = if end == 0 {
        format!("[{} not shown ({both}). {advice}]", format_size(text.len()))
    } else {
        format!(
            "{}\n\n[Showing the first {} of {} ({size} limit). {advice}]",
            &text[..end],
            format_size(end),
            format_size(text.len())
        )
    };
    Kept {
        text,
        lines: usize::from(end > 0),
        bytes: end,
        cut: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ToolSpec;
    use futures::StreamExt;
    use sawyer_runtime_interfaces::{
        nested::NestedStartGate, ClosedEnd, HandleRequest, NestedCall,
    };
    use sawyer_tools::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};

    /// A host with `places` places for the calls that run at the same time.
    fn host_with(calls: NestedCalls, places: usize) -> Host {
        Host {
            api: Arc::new(ScriptApi {
                tools: vec!["read".to_owned()],
                servers: Vec::new(),
            }),
            calls,
            signal: AbortSignal::new(),
            permits: Semaphore::new(places),
            timeout: Limits::default().timeout,
            unfinished: Mutex::default(),
        }
    }

    fn remote_api() -> Arc<ScriptApi> {
        Arc::new(ScriptApi {
            tools: vec![],
            servers: vec![("docs".into(), vec!["lookup".into()])],
        })
    }

    fn remote_host(calls: NestedCalls) -> Host {
        Host {
            api: remote_api(),
            ..host_with(calls, 2)
        }
    }

    fn lookup(clock: &ScriptClock) -> ScriptCall<'_> {
        ScriptCall {
            number: 1,
            name: "lookup",
            args: json!({}),
            clock,
        }
    }

    async fn next_call(
        requests: &mut (impl futures::Stream<Item = HandleRequest> + Unpin),
    ) -> NestedCall {
        let Some(HandleRequest::Call(call)) = requests.next().await else {
            panic!("expected a call")
        };
        call
    }

    #[tokio::test]
    async fn the_seal_precedes_the_dispatch_scan() {
        let gate = NestedStartGate::default();
        let (calls, mut requests) = NestedCalls::requests_with_gate(gate.clone());
        let host = remote_host(calls);
        let clock = ScriptClock::default();
        // Check the gate inside the scan, before its first notice.
        host.unfinished
            .lock()
            .unwrap()
            .push(Remote::CheckSeal(gate.clone()));
        // Drop both futures before either notice arrives. Neither cached a dispatch.
        for _ in 0..2 {
            let mut call = host.call(lookup(&clock));
            assert!(futures::poll!(&mut call).is_pending());
        }
        let first = next_call(&mut requests).await;
        let second = next_call(&mut requests).await;
        first.started.send(()).unwrap();
        assert!(!gate.is_sealed());
        let finish = host.finish(&clock);
        tokio::pin!(finish);
        assert!(futures::poll!(&mut finish).is_pending());
        assert!(gate.is_sealed());
        // The second dispatch cannot enter. The wait includes only the first.
        let _ = second.started.send(());
        first
            .reply
            .send(NestedOutcome::Completed {
                output: AgentToolResult::text("done"),
                error: false,
            })
            .unwrap();
        assert!(matches!(
            futures::poll!(&mut finish),
            std::task::Poll::Ready(Finish::Complete)
        ));
        drop(second.reply);
    }

    #[tokio::test(start_paused = true)]
    async fn an_mcp_wait_uses_only_the_remaining_time_and_observes_cancel() {
        for cancel in [true, false] {
            let (calls, mut requests) = NestedCalls::requests_with_gate(NestedStartGate::default());
            let host = remote_host(calls);
            let clock = ScriptClock::default();
            clock.advance(host.timeout - Duration::from_secs(2));
            let mut call = host.call(lookup(&clock));
            assert!(futures::poll!(&mut call).is_pending());
            let request = next_call(&mut requests).await;
            request.started.send(()).unwrap();
            assert!(futures::poll!(&mut call).is_pending());
            drop(call);
            let finish = host.finish(&clock);
            tokio::pin!(finish);
            assert!(futures::poll!(&mut finish).is_pending());
            if cancel {
                host.signal.abort();
                assert!(matches!(finish.await, Finish::Cancelled));
            } else {
                tokio::time::advance(Duration::from_secs(3)).await;
                assert!(matches!(
                    futures::poll!(&mut finish),
                    std::task::Poll::Ready(Finish::TimeLimit)
                ));
            }
            drop(request.reply);
        }
    }

    #[tokio::test]
    async fn a_host_without_a_gate_never_waits_for_an_mcp_receipt() {
        let (calls, mut requests) = NestedCalls::requests();
        let host = remote_host(calls);
        let clock = ScriptClock::default();
        let mut call = host.call(lookup(&clock));
        assert!(futures::poll!(&mut call).is_pending());
        let request = next_call(&mut requests).await;
        request.started.send(()).unwrap();
        drop(call);
        assert!(matches!(
            host.finish(&clock).now_or_never(),
            Some(Finish::Complete)
        ));
        drop(request.reply);
    }

    #[tokio::test]
    async fn the_host_side_sends_only_a_call_of_the_script_api_to_the_run() {
        let (calls, mut requests) = NestedCalls::channel();
        let host = host_with(calls, Limits::default().parallel_calls);
        let clock = ScriptClock::default();
        let call = |name: &'static str| ScriptCall {
            number: 1,
            name,
            args: json!({}),
            clock: &clock,
        };
        // The run has a tool `bash`. The script API does not. The run gets
        // no call for it, so no policy can allow it.
        let error = host.call(call("bash")).await.unwrap_err();
        assert_eq!(error, "no tool with the name bash");
        assert!(futures::poll!(requests.next()).is_pending());

        // A call of the script API goes to the run. A denial is an exception.
        let answer = async {
            let request = requests.next().await.expect("one call");
            assert_eq!(request.name, "read");
            drop(request.started);
            let _ = request.reply.send(NestedOutcome::Skipped {
                code: "policy_denied".into(),
                text: "no".into(),
            });
        };
        let (result, ()) = futures::join!(host.call(call("read")), answer);
        assert_eq!(result.unwrap_err(), "permission denied: no");

        // After the cancellation, no call goes to the run.
        host.signal.abort();
        assert_eq!(host.call(call("read")).await.unwrap_err(), CANCELLED);
        assert!(futures::poll!(requests.next()).is_pending());
    }

    #[test]
    fn each_skip_code_of_the_run_gives_the_script_a_text() {
        let text = |code| skipped(code, "text of the run".into());
        assert_eq!(text("policy_denied"), "permission denied: text of the run");
        assert_eq!(text("control_cancel"), CANCELLED);
        assert_eq!(text("parent_ended"), CANCELLED);
        assert_eq!(text("control_steer"), REDIRECTED);
        assert_eq!(text("budget"), TOO_MANY_CALLS);
        assert_eq!(text("nested_in_nested"), NO_NESTED_CALLS);
        assert_eq!(text("nested_unknown"), AFTER_UNKNOWN);
        assert_eq!(text(NESTED_UNAVAILABLE), NO_NESTED_CALLS);
        // A different code keeps the text of the run. One such code is for
        // a tool that the tool list of the run withholds.
        assert_eq!(text("preflight_check"), "text of the run");
        assert_eq!(text("tool_withheld"), "text of the run");
    }

    #[test]
    fn the_result_and_the_console_output_have_labels_only_together() {
        fn text(value: Option<&str>, console: &str) -> String {
            let rendered = render_output(value, console, &Limits::default());
            assert!(!rendered.cut);
            rendered.text
        }
        assert_eq!(text(None, ""), "(no output)");
        assert_eq!(text(Some("42"), ""), "42");
        assert_eq!(text(None, "a\nb"), "a\nb");
        assert_eq!(text(Some("42"), "a\nb"), "[console]\na\nb\n\n[result]\n42");
    }

    #[test]
    fn each_failure_has_a_first_line_with_its_cause() {
        let limits = Limits::default();
        let text = |failure| failure_text(&failure, &limits);
        assert_eq!(
            text(Failure::Exception {
                message: "Error: boom".into(),
                line: Some(3),
                column: Some(7),
            }),
            "Script error at line 3, column 7: Error: boom"
        );
        assert_eq!(
            text(Failure::Exception {
                message: "uncaught value: 42".into(),
                line: None,
                column: None,
            }),
            "Script error: uncaught value: 42"
        );
        assert_eq!(
            text(Failure::TimeLimit),
            "Script stopped: it reached the time limit of 60 seconds."
        );
        assert_eq!(
            text(Failure::MemoryLimit),
            "Script stopped: it reached the memory limit of 64.0MB."
        );
        assert_eq!(
            text(Failure::CallLimit),
            "Script stopped: it reached the limit of 200 tool calls."
        );
    }

    fn closed(number: usize, name: &str, end: ClosedEnd) -> ClosedCall {
        ClosedCall {
            id: format!("outer.{number}"),
            name: name.into(),
            arguments: json!({ "path": format!("{number}.txt") }),
            end,
        }
    }

    #[test]
    fn the_report_lists_each_call_of_the_run_with_its_end() {
        let list = vec![
            closed(1, "write", ClosedEnd::Completed { error: false }),
            closed(2, "read", ClosedEnd::Completed { error: true }),
            closed(
                3,
                "read",
                ClosedEnd::Skipped {
                    code: "parent_ended".into(),
                },
            ),
            closed(4, "write", ClosedEnd::Unknown),
        ];
        assert_eq!(
            report("outer", Some(list)),
            format!(
                "[tool calls]\n\
                 1. write {{\"path\":\"1.txt\"}}: completed\n\
                 2. read {{\"path\":\"2.txt\"}}: failed\n\
                 3. read {{\"path\":\"3.txt\"}}: skipped (parent_ended)\n\
                 4. write {{\"path\":\"4.txt\"}}: result unknown\n\
                 {REPORT_STATES}\n\
                 Call 4 has {REPORT_AFTER_UNKNOWN}"
            )
        );
        // The call with the unknown result is the cause of a call that the
        // run skipped after it, and of a later call with no record. The
        // three ends are different in the text.
        let list = vec![
            closed(1, "write", ClosedEnd::Unknown),
            closed(
                2,
                "read",
                ClosedEnd::Skipped {
                    code: "nested_unknown".into(),
                },
            ),
        ];
        assert_eq!(
            report("outer", Some(list)),
            format!(
                "[tool calls]\n\
                 1. write {{\"path\":\"1.txt\"}}: result unknown\n\
                 2. read {{\"path\":\"2.txt\"}}: skipped (nested_unknown)\n\
                 {REPORT_STATES}\n\
                 Call 1 has an unknown result, so an effect of such a call can exist. \
                 After an unknown result, the run starts no call of the script. \
                 Thus a call with the state `skipped (nested_unknown)` did not run, \
                 and each later call of the script is not in this list."
            )
        );
        let two = vec![
            closed(1, "write", ClosedEnd::Unknown),
            closed(2, "write", ClosedEnd::Unknown),
        ];
        let two = report("outer", Some(two));
        assert!(
            two.contains("\nCalls 1, 2 have an unknown result, so"),
            "{two}"
        );
        // The text of the states names each state of the list.
        for state in ["completed", "failed", "skipped", "result unknown"] {
            assert!(REPORT_STATES.contains(&format!("`{state}`")), "{state}");
        }
        // The tool list of the run withholds the tool of a call: the call
        // did not run, and the line has the code of the run.
        let withheld = ClosedEnd::Skipped {
            code: "tool_withheld".into(),
        };
        assert_eq!(
            report("outer", Some(vec![closed(1, "read", withheld)])),
            format!(
                "[tool calls]\n\
                 1. read {{\"path\":\"1.txt\"}}: skipped (tool_withheld)\n\
                 {REPORT_STATES}"
            )
        );
        assert_eq!(
            report("outer", Some(Vec::new())),
            "[tool calls]\nNo tool call of this script ran."
        );
        // A run with no list does not say that no call ran.
        let unknown = report("outer", None);
        assert!(unknown.starts_with("[tool calls]\nThe run did not give the list"));
        assert!(unknown.ends_with("possibly ran."), "{unknown}");
    }

    #[test]
    fn a_failure_shows_its_cause_then_the_report_then_the_console_output() {
        let limits = Limits::default();
        let cause = "Script error: Error: boom";
        let report = "[tool calls]\nNo tool call of this script ran.";
        let top = &format!("{cause}\n\n{report}");
        let alone = render_error(cause, report, "", &limits);
        assert_eq!(&alone.text, top);
        assert!(!alone.cut);
        let with_console = render_error(cause, report, "before", &limits);
        assert_eq!(with_console.text, format!("{top}\n\n[console]\nbefore"));
        assert!(!with_console.cut);

        // Long console output does not remove the cause or the report.
        let console: String = (1..=3000).map(|n| format!("log {n}\n")).collect();
        let long = render_error(cause, report, console.trim_end(), &limits);
        assert!(long.cut);
        assert!(
            long.text
                .starts_with(&format!("{top}\n\n[console]\nlog 1\n")),
            "{}",
            long.text
        );
        assert!(
            long.text.ends_with(
                "log 1996\n\n[Showing lines 1-1996 of 3000 (50.0KB/2000-line limit). \
                 Return less data from the script.]"
            ),
            "{}",
            long.text
        );
    }

    #[test]
    fn a_long_cause_keeps_its_head_and_the_report_stays() {
        let limits = Limits::default();
        let report = "[tool calls]\n1. read {\"path\":\"a\"}: completed";
        let after = format!("\n\n{report}\n\n[console]\nbefore");
        // A script decides the text of its exception: one line of 60 KB,
        // and 3000 lines.
        let line = format!("Script error: Error: {}", "x".repeat(60 * 1024));
        let lines: Vec<String> = (1..=3000).map(|n| format!("cause {n}")).collect();
        for (cause, notice) in [
            (
                line,
                "[Showing the first 12.5KB of 60.0KB (12.5KB limit). \
                 Return less data from the script.]",
            ),
            (
                lines.join("\n"),
                "[Showing lines 1-500 of 3000 (12.5KB/500-line limit). \
                 Return less data from the script.]",
            ),
        ] {
            let shown = render_error(&cause, report, "before", &limits);
            assert!(shown.cut);
            assert!(shown.text.starts_with(&cause[..100]), "{}", shown.text);
            assert!(
                shown.text.ends_with(&format!("{notice}{after}")),
                "{}",
                &shown.text[shown.text.len().saturating_sub(400)..]
            );
            // The file of the full output has the full cause.
            let no_limit = Limits {
                output_bytes: usize::MAX,
                output_lines: usize::MAX,
                ..limits
            };
            let full = render_error(&cause, report, "before", &no_limit);
            assert!(!full.cut);
            assert_eq!(full.text, format!("{cause}{after}"));
        }
    }

    /// The test selects the outcome and the time of the engine exit.
    struct OutcomeEngine;

    #[async_trait]
    impl ScriptEngine for OutcomeEngine {
        fn language(&self) -> &'static str {
            "test"
        }

        fn declarations(&self, _: &[ToolSpec]) -> String {
            String::new()
        }

        fn server_declarations(
            &self,
            servers: &[crate::ServerSpec],
            _: usize,
        ) -> crate::ServerDeclarations {
            crate::ServerDeclarations::with_no_text(servers)
        }

        fn example(&self, _: &[ToolSpec]) -> Option<String> {
            None
        }

        async fn run(
            &self,
            source: &str,
            _: &crate::ScriptApi,
            limits: Limits,
            clock: ScriptClock,
            host: Arc<dyn ScriptHost>,
        ) -> Result<crate::ScriptOutput, ScriptError> {
            if source == "pending" {
                let mut call = host.call(lookup(&clock));
                assert!(futures::poll!(&mut call).is_pending());
                // The test sends the dispatch notice before the next poll.
                tokio::task::yield_now().await;
            } else if source != "in time" {
                clock.advance(limits.timeout);
            }
            let console = "a line".into();
            let failure = match source {
                "throw" => Failure::Exception {
                    message: "late exception".into(),
                    line: None,
                    column: None,
                },
                "calls" => Failure::CallLimit,
                "engine" | "pending" => Failure::Engine("engine failed".into()),
                "memory" => Failure::MemoryLimit,
                _ => {
                    return Ok(crate::ScriptOutput {
                        value: Some("the result".into()),
                        console,
                    })
                }
            };
            Err(ScriptError { failure, console })
        }
    }

    /// Model: the rule `NoSuccessAtTimeLimit`, and the fault
    /// `code_mode_calls_late_success`.
    #[tokio::test]
    async fn the_time_limit_replaces_any_outcome_and_keeps_the_console() {
        let tool = ExecTool::new(Arc::new(OutcomeEngine), &[], Limits::default());
        let run = |code: &'static str| tool.execute("outer", json!({ "code": code }), None, None);
        let in_time = run("in time").await.expect("a result");
        assert_eq!(
            text_of(&in_time),
            "[console]\na line\n\n[result]\nthe result"
        );
        for source in ["late", "throw", "calls", "engine", "memory"] {
            let late = run(source).await.expect_err("no result");
            assert_eq!(
                late.to_string(),
                "Script stopped: it reached the time limit of 60 seconds.\n\n\
                 [tool calls]\nNo tool call of this script ran.\n\n[console]\na line"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_engine_failure_waits_for_the_mcp_receipt_before_close() {
        let gate = NestedStartGate::default();
        let (calls, mut requests) = NestedCalls::requests_with_gate(gate.clone());
        let mut tool = ExecTool::new(Arc::new(OutcomeEngine), &[], Limits::default());
        tool.api = remote_api();
        let run = tool.execute_nested("outer", json!({ "code": "pending" }), None, None, calls);
        tokio::pin!(run);
        assert!(futures::poll!(&mut run).is_pending());
        let request = next_call(&mut requests).await;
        request.started.send(()).unwrap();
        assert!(futures::poll!(&mut run).is_pending());
        assert!(gate.is_sealed());
        assert!(
            requests.next().now_or_never().is_none(),
            "closed before receipt"
        );

        request
            .reply
            .send(NestedOutcome::Completed {
                output: AgentToolResult::text("done"),
                error: false,
            })
            .unwrap();
        assert!(futures::poll!(&mut run).is_pending());
        let Some(Some(HandleRequest::Close(reply))) = requests.next().now_or_never() else {
            panic!("expected close after receipt")
        };
        reply
            .send(vec![closed(
                1,
                "lookup",
                ClosedEnd::Completed { error: false },
            )])
            .unwrap();
        let error = run.await.unwrap_err().to_string();
        assert!(
            error.starts_with("Script engine error: engine failed"),
            "{error}"
        );
        assert!(
            error.contains("1. lookup") && error.contains(": completed"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_call_that_waited_for_a_place_does_not_start_in_a_stopped_script() {
        fn call(clock: &ScriptClock) -> ScriptCall<'_> {
            ScriptCall {
                number: 1,
                name: "read",
                args: json!({}),
                clock,
            }
        }
        // The first call has the one place. The run does not answer it.
        let clock = ScriptClock::default();
        let (calls, mut requests) = NestedCalls::channel();
        let host = host_with(calls, 1);
        let first = host.call(call(&clock));
        let second = host.call(call(&clock));
        tokio::pin!(first, second);
        assert!(futures::poll!(&mut first).is_pending());
        let running = requests.next().await.expect("the first call");
        assert!(futures::poll!(&mut second).is_pending());
        assert!(futures::poll!(requests.next()).is_pending());

        // A cancellation comes while the second call waits for the place.
        // The first call ends and frees the place.
        host.signal.abort();
        drop(running);
        assert!(first.await.is_err());
        assert_eq!(second.await.unwrap_err(), CANCELLED);
        assert!(futures::poll!(requests.next()).is_pending());

        // The same for a script at its time limit. The tool of the first
        // call runs, so the clock counts the time.
        let clock = ScriptClock::default();
        let (calls, mut requests) = NestedCalls::channel();
        let host = Host {
            timeout: Duration::from_millis(200),
            ..host_with(calls, 1)
        };
        let first = host.call(call(&clock));
        let second = host.call(call(&clock));
        tokio::pin!(first, second);
        assert!(futures::poll!(&mut first).is_pending());
        let running = requests.next().await.expect("the first call");
        let _ = running.started.send(());
        assert!(futures::poll!(&mut first).is_pending());
        assert!(futures::poll!(&mut second).is_pending());
        while clock.elapsed() < host.timeout {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(running.reply);
        assert!(first.await.is_err());
        assert_eq!(second.await.unwrap_err(), TIME_LIMIT_REACHED);
        assert!(futures::poll!(requests.next()).is_pending());
    }

    #[test]
    fn long_output_keeps_its_head_and_says_so() {
        let limits = Limits::default();
        let full = (DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
        let short = "one\ntwo";
        let kept = keep_head(short, full, &limits);
        assert_eq!(kept.text, short);
        assert!(!kept.cut);

        let many: String = (1..=DEFAULT_MAX_LINES + 5)
            .map(|n| format!("line {n}\n"))
            .collect();
        let kept = keep_head(&many, full, &limits);
        assert!(kept.cut);
        let out = kept.text;
        assert!(out.starts_with("line 1\nline 2\n"), "{out}");
        assert!(
            out.ends_with(
                "line 2000\n\n[Showing lines 1-2000 of 2005 (50.0KB/2000-line limit). \
                 Return less data from the script.]"
            ),
            "{out}"
        );

        // One long line, with a two-byte character across the limit.
        let wide = format!("a{}", "é".repeat(DEFAULT_MAX_BYTES));
        let out = keep_head(&wide, full, &limits).text;
        let (head, notice) = out.split_once("\n\n").expect("a notice");
        assert_eq!(head.len(), DEFAULT_MAX_BYTES - 1);
        assert!(head.ends_with('é'));
        assert_eq!(
            notice,
            "[Showing the first 50.0KB of 100.0KB (50.0KB limit). Return less data from the script.]"
        );

        // A notice names the configured limits.
        let small = Limits {
            output_bytes: 2 * 1024,
            output_lines: 3,
            ..limits
        };
        let kept = keep_head("1\n2\n3\n4", (3, 2 * 1024), &small);
        assert_eq!(
            kept.text,
            "1\n2\n3\n\n[Showing lines 1-3 of 4 (2.0KB/3-line limit). \
             Return less data from the script.]"
        );
    }

    #[test]
    fn the_result_stays_when_the_console_output_is_long() {
        // 3000 log lines are above the line limit.
        let console: String = (1..=3000).map(|n| format!("log {n}\n")).collect();
        fn render(value: Option<&str>, console: &str) -> String {
            let rendered = render_output(value, console, &Limits::default());
            assert!(rendered.cut);
            rendered.text
        }
        let out = render(Some("THE RESULT"), console.trim_end());
        assert!(out.starts_with("[console]\nlog 1\nlog 2\n"), "{out}");
        assert!(
            out.ends_with(
                "log 1999\n\n[Showing lines 1-1999 of 3000 (50.0KB/2000-line limit). \
                 Return less data from the script.]\n\n[result]\nTHE RESULT"
            ),
            "{out}"
        );

        // A result at the byte limit leaves no room for the console output.
        let big = "r".repeat(DEFAULT_MAX_BYTES);
        let out = render(Some(&big), "log 1\nlog 2");
        assert_eq!(
            out,
            format!(
                "[console]\n[11B not shown (50.0KB/2000-line limit). \
                 Return less data from the script.]\n\n[result]\n{big}"
            )
        );

        // A result at the line limit is cut. The console output gets a notice.
        let long: String = (1..=DEFAULT_MAX_LINES + 5)
            .map(|n| format!("row {n}\n"))
            .collect();
        let out = render(Some(&long), "log 1");
        assert!(out.starts_with("[console]\n[5B not shown"), "{out}");
        assert!(out.contains("\n\n[result]\nrow 1\nrow 2\n"), "{out}");
        assert!(
            out.ends_with("row 2000\n\n[Showing lines 1-2000 of 2005 (50.0KB/2000-line limit). Return less data from the script.]"),
            "{out}"
        );
    }
}
