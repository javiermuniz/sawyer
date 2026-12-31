//! Replay the traces of `specs/agent-runtime/code_mode_calls_trace.qnt` on a
//! real run.
//!
//! Each trace is one run of the real runtime controller in a real session.
//! The real parts are the kernel, the runner, the controller, the policy
//! objects of Sawyer, the `exec` tool, its host side, and the adapter for
//! native tools. Thus each call of a script is a nested call that goes
//! through the real authorization path.
//!
//! The model gives the inputs: a call of a script, the end of a script, an
//! answer of the client, the end of a tool, a cancel, and a steer. Between
//! two inputs, the run takes its own steps. The model has them as automatic
//! steps, and the driver does nothing for them. In each state that the model
//! marks `quiet`, the driver lets the run do all that it can do, and it
//! compares the run with the model.
//!
//! The state of each call comes from the kernel. The driver compares two
//! things:
//! - While the run is live: the records of the kernel, with the names that
//!   the kernel has for the states (`ToolState::name`, `NestedState::name`).
//!   The driver reads the two calls of the model, and each nested call with
//!   its parent call, in the order of the records.
//! - After the end of the run: the result messages. A real run pairs the
//!   results, takes the last answer of the model, and ends. At its end, the
//!   kernel removes the records of each closed round. The result message of
//!   each call of the model stays, with the list of its nested calls and
//!   the end of each one. The driver compares that list with the list of
//!   the runtime model.
//!
//! The failure report of a script: the result of a script that failed has
//! the list of its calls. After the end of the run, the driver reads the
//! result message of each script. If the result has a report, the driver
//! makes the text of the report again from the list of the kernel in that
//! message, with the function that `exec` uses
//! (`NestedToolCall::report`). The two texts must be equal. Then the driver
//! compares the calls of the report with the report of the model.
//!
//! The test parts give only what the kernel does not record: the questions
//! that the host policy sent, the answers of the client, and the end of a
//! script.
//!
//! An error of the replay names the step of the trace, and it shows the
//! state of the model at that step.
//!
//! The driver reads the display stream of the run, which has the events of
//! the nested calls. It compares the last state that the stream showed for
//! each nested call with `code_mode_display.qnt`. It also checks the order
//! rules on the real stream: an event of a nested call comes after the start
//! of its parent, before the end of its parent, and with a higher state.
//!
//! A trace can have a second part: see `Next` in code_mode_display.qnt.
//! - A second round in one run: the model provider gives the two calls
//!   again, with the same call ids. The real run starts that round by
//!   itself.
//! - A second run in the same session, with the same call ids.
//!
//! In the second part, the model has only the calls of that part. Thus the
//! driver compares the facts of that part: the records of the last round of
//! the kernel, the second result message of each call id, and the events
//! of the stream after the ends of the first round.
//!
//! The test parts, and what they decide:
//! - The model provider gives two tool calls: one `exec` call, and a
//!   second `exec` call or a direct tool call. It gives them one time
//!   for each round of a run.
//! - The script engine has no script language. The trace decides when a
//!   script makes a call and when it ends. It obeys the engine contract: the
//!   end of its future drops the calls of the script.
//! - The tools record their start. A script can call three of them:
//!   - `probe`, a read-only tool. It ends when the trace tells it to end, or
//!     at its abort signal, with a known result.
//!   - `writer`, a tool with the mode and the two ends of `write`. A call
//!     runs alone. It does not read its abort signal. The trace tells it
//!     when it has its effect, and when it ends. An error after the effect
//!     is an unknown result.
//!   - `remote`, a tool of a configured MCP server. It ends when the trace
//!     tells it to end. At its abort signal, it ends with an unknown result.
//!
//!   The model calls the fourth tool, `direct`, beside a script.
//! - The client side of the host policy. At a cancel it does what the ACP
//!   adapter does: it denies each question that waits, it denies each later
//!   question, and then it sends the abort. The real adapter is not in this
//!   crate. `crates/cli/tests/code_mode_acp.rs` runs it with the real binary.
//!
//! The trace engine refuses the third attempt. The host still waits for MCP receipts.
//!
//! An unknown result: Sawyer stops the run at the first one. The runtime
//! does not pair the results of that round, so the session has no result
//! message for it, and the kernel keeps the records after the end of the
//! run. Thus the driver compares the records of such a round in each state,
//! as for a live run. The model has no `ended` state for it. The driver
//! reads the abort signal of that stop from the event of the unknown
//! result: the reader of the events sends the signal before it gives that
//! event.
//!
//! The effect of a `writer` call is a fact of the tool, not of the kernel.
//! The driver compares the order of the effects with `effects` of the
//! model. The start of the tool of a `writer` call is such a fact too. The
//! tool adapter of Sawyer does not start a tool that has an abort at the
//! first poll: the call ends with a known error. The driver compares the
//! calls whose tool started with `begun` of the model. After an unknown
//! exclusive result, the runtime holds the second `write` until the stop
//! suppresses it: `replayUnknownWriterTest`.
//!
//! Only fixed traces advance the clock of a script. The
//! step `Tick` of the model is time that passes: the driver gives that time
//! to the real clock of the script, with no real wait, and the clock decides
//! if it counts the time. The step `Late` is a script that returns when its
//! clock is at the time limit. The test engine returns a result then. The
//! driver reads the cause of the end of that script from the real result of
//! `exec`: the failure of the time limit. It reads that result at the
//! tool, because an `exec` call with an unknown result has no result
//! message and no end event.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use quint_connect::{Config, Driver, Result, State, Step};
use sawyer_agent::{
    composition::{KernelCall, KernelCalls, NestedStatus, NestedToolCall, RunEvent, RunStream},
    host_approval::{self, ApprovalAnswer, ApprovalRequest},
    native_admission::RunControl,
    native_authorization::Policy,
    native_configuration::fixtures::{open_session, paused_runtime, settle, start_run},
    ToolExecutionMode,
};
use sawyer_ai::{
    providers::faux::{
        faux_assistant_message, faux_text, faux_tool_call, register_faux_provider,
        FauxResponseStep, RegisterFauxProviderOptions,
    },
    InputContent, Message, StopReason, UserContent, UserMessage,
};
use sawyer_codemode::{
    fixtures::{
        remote_probe, GatedTool, RecordedTool, ScriptCommand, ScriptEnd, TraceEngine, TraceScript,
        WriteCommand, WriterTool,
    },
    ExecTool, Limits, Options, ScriptClock, ScriptSelector, EXEC,
};
use sawyer_runtime_interfaces::Tool;
use sawyer_tools::{native_tool::SelectedTool, AgentTool, ToolError, ABORTED_MESSAGE};
use serde::Deserialize;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// Build a replay error without requiring `anyhow` as a direct dependency.
fn fault<T>(text: impl Into<String>) -> Result<T> {
    Err(std::io::Error::other(text.into()).into())
}

/// The call ids of the two calls of the model. Each round of each run has
/// these two ids.
const CALLS: [&str; 2] = ["tc1", "tc2"];
/// The parts of a session in a trace: the first one, and one after a step
/// `Round` or `Prompt`. See `PARTS` in code_mode_display.qnt.
const PARTS: usize = 2;
/// The read-only tool of the script API: the kind "read" of the model.
const TOOL: &str = "probe";
/// The tool of the script API with the mode and the two ends of `write`:
/// the kind "write" of the model.
const WRITER: &str = "writer";
/// The tool of the script API that is a tool of the configured MCP server
/// `SERVER`: the kind "remote" of the model.
const REMOTE: &str = "remote";
const SERVER: &str = "server";
/// A tool of the run that is not in the script API. The model calls it
/// directly.
const DIRECT: &str = "direct";
/// The time limit of a script in the model, in ticks of its clock:
/// `TIME_LIMIT` in code_mode_calls.qnt.
const TIME_LIMIT_TICKS: u32 = 2;
/// The start of the result of `exec` for a script that the time limit
/// ended.
const TIME_LIMIT_CAUSE: &str = "Script stopped: it reached the time limit";
/// The end of a script that returns when its clock is at the time limit:
/// the step `Late` of the trace. No cause of the model has this name. The
/// cause of the model for that script comes from the result of `exec`.
const LATE: &str = "late";

/// One call that a script made, in the order of the calls.
#[derive(Default)]
struct Made {
    script: usize,
    api: bool,
    /// The host policy got this number of questions for the call.
    asked: usize,
    /// A question waits for its answer.
    answer: Option<oneshot::Sender<ApprovalAnswer>>,
    /// The answers of the client, in order. True is an Allow.
    client: Vec<bool>,
    /// The tool of the call started.
    started: bool,
    /// The gate of a call of `probe` or of `remote` that runs.
    gate: Option<oneshot::Sender<()>>,
    /// The commands of a call of `writer` that runs.
    writer: Option<mpsc::UnboundedSender<WriteCommand>>,
    /// The tool of a call of `writer` started.
    begun: bool,
}

/// The facts of one session that the driver observed.
#[derive(Default)]
struct Facts {
    /// The calls of the scripts of each part, in their order.
    made: Vec<Made>,
    /// The part of the session at the last poll of the run, and the number
    /// of calls that the scripts made before that part. A script starts
    /// only while the driver polls the run, so a script reads the part of
    /// its round here.
    part: usize,
    base: usize,
    /// How each script of each part ended. `None` while it runs, or if it
    /// did not start.
    cause: [[Option<&'static str>; 2]; PARTS],
    /// The clock of each script of each part. `None` for a script that did
    /// not start.
    clocks: [[Option<ScriptClock>; 2]; PARTS],
    /// The trace ended this script of this part with the step `Late`.
    late: [[bool; 2]; PARTS],
    /// The result of `exec` for each script of each part was the
    /// failure of the time limit.
    timed_out: [[bool; 2]; PARTS],
    /// The calls of `writer` that had their effect, in the order of the
    /// effects.
    effects: Vec<usize>,
    /// The gate of the direct tool call that runs.
    direct_gate: Option<oneshot::Sender<()>>,
    /// The three facts of the display stream that follow are facts of one
    /// round of calls: see `new_round`.
    /// The run gave the end of each call of the model.
    returned: [bool; 2],
    /// The run gave the start event of each call of the model.
    opened: [bool; 2],
    /// For each nested call, by its id, the states that the run gave, in
    /// their order.
    shown: BTreeMap<String, Vec<NestedStatus>>,
    /// The client asked for a cancel. The run has its abort signal.
    cancel_asked: bool,
    signal: bool,
    /// A fact that the model cannot have, as text.
    fault: Option<String>,
}

impl Facts {
    /// The stream starts a round of calls: after the end of each call of
    /// the round before, or in a new run.
    fn new_round(&mut self) {
        self.returned = [false; 2];
        self.opened = [false; 2];
        self.shown.clear();
    }

    /// The calls that the scripts of this part made.
    fn made_now(&self) -> &[Made] {
        &self.made[self.base..]
    }
}

type Shared = Arc<Mutex<Facts>>;

/// The commands of the driver for the two scripts of one part.
type Commands<T> = [T; 2];

fn index_of(arguments: &Value) -> usize {
    arguments["k"].as_u64().expect("the number of the call") as usize
}

/// The answer of the ACP adapter to a question after a cancel of the run.
const CANCELLED_ANSWER: &str = "the run was cancelled";

/// The JSON Schema of the arguments of a tool of the script API: the number
/// of the call.
fn number() -> Value {
    json!({
        "type": "object",
        "properties": { "k": { "type": "integer" } },
        "required": ["k"]
    })
}

/// A tool of the script API starts the call with the identity `id`. `keep`
/// gets the record of the call: it keeps the part that ends the tool.
fn begin(facts: &Shared, id: &str, args: &Value, keep: impl FnOnce(&mut Made)) {
    let index = index_of(args);
    let mut facts = facts.lock().unwrap();
    let script = facts.made[index].script;
    // The runtime made the identity of the nested call.
    if !id.starts_with(&format!("{}.", CALLS[script])) {
        facts.fault = Some(format!("the tool got the call id {id}"));
    }
    if facts.made[index].started {
        facts.fault = Some(format!("the tool of call {index} started two times"));
    }
    let made = &mut facts.made[index];
    made.started = true;
    keep(made);
}

/// The start of a call of a tool with a gate. The call ends when the driver
/// opens the gate, or at its abort signal.
fn gated(facts: Shared) -> impl Fn(&str, &Value) -> oneshot::Receiver<()> + Send + Sync + 'static {
    move |id: &str, args: &Value| {
        let (gate, open) = oneshot::channel();
        begin(&facts, id, args, |made| made.gate = Some(gate));
        open
    }
}

/// The read-only tool that a script calls. At its abort signal, it ends with
/// a known result.
fn probe(facts: Shared) -> Arc<dyn AgentTool> {
    Arc::new(GatedTool::new(TOOL, number(), gated(facts)))
}

/// The tool of an MCP server that a script calls. At its abort signal, it
/// ends with an unknown result.
fn remote(facts: Shared) -> SelectedTool {
    remote_probe(SERVER, REMOTE, number(), gated(facts))
}

/// The tool with the mode and the two ends of `write` that a script calls.
/// It ends only at a command of the driver.
fn writer(facts: Shared) -> Arc<dyn AgentTool> {
    let start = {
        let facts = facts.clone();
        move |id: &str, args: &Value| {
            let (commands, receive) = mpsc::unbounded_channel();
            {
                // A call of this tool runs alone: the run starts no second
                // one before the end of the first one.
                let mut facts = facts.lock().unwrap();
                if facts.made.iter().any(|made| made.writer.is_some()) {
                    facts.fault = Some(format!("the call {id} of {WRITER} did not run alone"));
                }
            }
            begin(&facts, id, args, |made| {
                made.writer = Some(commands);
                made.begun = true;
            });
            receive
        }
    };
    let effect = move |args: &Value| facts.lock().unwrap().effects.push(index_of(args));
    Arc::new(WriterTool::new(WRITER, number(), start, effect))
}

/// The tool that the model calls directly, beside a script.
fn direct(facts: Shared) -> Arc<dyn AgentTool> {
    let parameters = json!({ "type": "object", "properties": { "k": { "type": "integer" } } });
    let start = move |id: &str, _: &Value| {
        let (gate, open) = oneshot::channel();
        let mut facts = facts.lock().unwrap();
        // A script cannot reach this tool: it is not in the script API.
        if id != CALLS[1] {
            facts.fault = Some(format!("the direct tool got the call id {id}"));
        }
        facts.direct_gate = Some(gate);
        open
    };
    Arc::new(GatedTool::new(DIRECT, parameters, start))
}

/// The answers of the model provider for one run: the two calls of the
/// model for the first round and for each of `rounds` more rounds, and then
/// the last answer. One more last answer is for a run with a steer.
fn responses(second_script: bool, rounds: usize) -> Vec<FauxResponseStep> {
    let calls = || -> FauxResponseStep {
        let other = if second_script {
            faux_tool_call(EXEC, json!({ "code": "1" }), CALLS[1])
        } else {
            faux_tool_call(DIRECT, json!({}), CALLS[1])
        };
        let first = faux_tool_call(EXEC, json!({ "code": "0" }), CALLS[0]);
        faux_assistant_message(vec![first, other], StopReason::ToolUse).into()
    };
    let done = || -> FauxResponseStep {
        faux_assistant_message(vec![faux_text("done")], StopReason::Stop).into()
    };
    let rounds = (0..=rounds).map(|_| calls());
    rounds.chain([done(), done()]).collect()
}

/// The policy of a run. `None` is the native policy of print mode. The host
/// policy is the policy of ACP mode: the client approves each call of a
/// tool of the script API.
fn authorization(host_policy: bool, facts: &Shared) -> Option<Policy> {
    host_policy.then(|| {
        let seen = facts.clone();
        host_approval::configuration(
            [TOOL, WRITER, REMOTE].map(str::to_owned).into(),
            Arc::new(move |request: ApprovalRequest| {
                let index = index_of(&request.arguments);
                let (answer, wait) = oneshot::channel();
                let closed = {
                    let mut facts = seen.lock().unwrap();
                    let script = facts.made[index].script;
                    if !request
                        .tool_call_id
                        .starts_with(&format!("{}.", CALLS[script]))
                    {
                        facts.fault = Some(format!("a question for {request:?}"));
                    }
                    // After a cancel, the adapter sends no question.
                    let closed = facts.cancel_asked;
                    if !closed {
                        let made = &mut facts.made[index];
                        made.asked += 1;
                        made.answer = Some(answer);
                    }
                    closed
                };
                Box::pin(async move {
                    if closed {
                        return ApprovalAnswer::Deny(CANCELLED_ANSWER.into());
                    }
                    wait.await
                        .unwrap_or_else(|_| ApprovalAnswer::Deny("no answer".into()))
                })
            }),
        )
    })
}

/// The runs of the real controller in one session. Each round of a run has
/// two calls of the model.
struct Run {
    facts: Shared,
    /// The run. `None` after its end.
    stream: Option<RunStream>,
    /// For each part, the commands of each script.
    scripts: Vec<Commands<mpsc::UnboundedSender<ScriptCommand>>>,
    host_policy: bool,
    /// The second call of the model is an `exec` call. If not, it is a
    /// direct tool call.
    second_script: bool,
    /// The trace had the step `Round`, and the driver did not poll the run
    /// after it.
    round_waits: bool,
    tools: Vec<(Arc<dyn Tool>, ToolExecutionMode)>,
    provider: sawyer_ai::providers::faux::FauxProviderHandle,
    session: sawyer_agent::native_session::OpenedSession,
    _directory: tempfile::TempDir,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stream = None;
        self.provider.unregister();
    }
}

impl Run {
    /// A new session, and its first run. `rounds`: the model provider gives
    /// its calls again for this number of rounds after the first one.
    async fn start(host_policy: bool, second_script: bool, rounds: usize) -> Self {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let facts = Shared::default();
        let (mut scripts, mut commands) = (Vec::new(), Vec::new());
        for _ in 0..PARTS {
            let (first, first_commands) = mpsc::unbounded_channel();
            let (second, second_commands) = mpsc::unbounded_channel();
            scripts.push([first, second]);
            commands.push([Some(first_commands), Some(second_commands)]);
        }
        // The tools of the run. The script API has each one but `direct`.
        let view = [
            SelectedTool::Native(probe(facts.clone())),
            SelectedTool::Native(writer(facts.clone())),
            remote(facts.clone()),
            SelectedTool::Native(direct(facts.clone())),
        ];
        // The engine has no script language. The trace decides when a
        // script makes a call and when it ends.
        let engine = TraceEngine::new({
            let facts = facts.clone();
            let commands = Mutex::new(commands);
            move |code: &str, _: &[String], clock: &ScriptClock| {
                let script: usize = code.parse().expect("the number of the script");
                let part = {
                    let mut facts = facts.lock().unwrap();
                    let part = facts.part;
                    facts.clocks[part][script] = Some(clock.clone());
                    part
                };
                let commands = commands.lock().unwrap()[part][script]
                    .take()
                    .expect("one run for each script of a part");
                let facts = facts.clone();
                let ended = move |end: ScriptEnd| {
                    let mut facts = facts.lock().unwrap();
                    let cause = match end {
                        // A script that is late returns a result, as each
                        // other script that returns. The engine does not
                        // read the clock.
                        ScriptEnd::Return if facts.late[part][script] => LATE,
                        ScriptEnd::Return => "return",
                        ScriptEnd::Exception => "exception",
                        ScriptEnd::CallLimit => "calls",
                        ScriptEnd::Dropped => "cancel",
                    };
                    facts.cause[part][script].get_or_insert(cause);
                };
                TraceScript {
                    commands,
                    ended: Box::new(ended),
                }
            }
        });
        let selector = ScriptSelector::of_native(|name| name != DIRECT);
        // CALL_LIMIT in code_mode_calls.qnt.
        let options = Options {
            limits: Limits {
                max_tool_calls: 2,
                ..Limits::default()
            },
            ..Options::default()
        };
        let exec = ExecTool::from_view_with(Arc::new(engine), &view, &selector, options)
            .expect("a script API with three tools");
        // The cause of the end of a script, from the real result of
        // `exec`: the failure of the time limit.
        let exec = RecordedTool::new(Arc::new(exec), {
            let facts = facts.clone();
            move |id: &str, error: &ToolError| {
                if let Some(call) = CALLS.iter().position(|call| *call == id) {
                    let mut facts = facts.lock().unwrap();
                    let part = facts.part;
                    let text = error.to_string();
                    facts.timed_out[part][call] = text.starts_with(TIME_LIMIT_CAUSE);
                    // A cancel during the MCP wait replaces the saved engine outcome.
                    if text.starts_with(ABORTED_MESSAGE.trim_end()) {
                        facts.cause[part][call] = Some("cancel");
                    } else if facts.cause[part][call] == Some("calls")
                        && !facts.timed_out[part][call]
                    {
                        assert!(
                            text.starts_with(
                                "Script stopped: it reached the limit of 2 tool calls."
                            ),
                            "{text}"
                        );
                    }
                }
            }
        });
        let tools = view
            .into_iter()
            .chain([SelectedTool::Native(Arc::new(exec))]);
        let mut run = Self {
            facts,
            stream: None,
            scripts,
            host_policy,
            second_script,
            round_waits: false,
            tools: tools
                .map(|tool| tool.bind(ToolExecutionMode::Parallel))
                .collect(),
            provider: register_faux_provider(RegisterFauxProviderOptions::default()),
            session: open_session(directory.path()).await,
            _directory: directory,
        };
        run.begin(rounds, "run the trace");
        run
    }

    /// Start a run of the session: the first one, or the next one after
    /// the end of the run before it.
    fn begin(&mut self, rounds: usize, prompt: &str) {
        self.provider
            .set_responses(responses(self.second_script, rounds));
        self.stream = Some(start_run(
            &self.session,
            self.provider.get_model(),
            self.tools.iter().cloned().map(Into::into).collect(),
            authorization(self.host_policy, &self.facts),
            prompt,
        ));
    }

    /// The facts of the next part of the session start here.
    fn next_part(&mut self) {
        let mut facts = self.facts.lock().unwrap();
        facts.part += 1;
        facts.base = facts.made.len();
    }

    /// The next prompt of the client, after the end of the run before it.
    /// The new run has one round, a new stream, and no cancel request.
    fn next_prompt(&mut self, second_script: bool) {
        assert!(self.stream.is_none(), "the run before did not end");
        self.next_part();
        {
            let mut facts = self.facts.lock().unwrap();
            facts.new_round();
            facts.cancel_asked = false;
            facts.signal = false;
        }
        self.second_script = second_script;
        self.begin(0, "run the trace again");
    }

    /// Poll the run until it has no more work. The driver does not wait for
    /// a fact that the model expects: it compares the facts after the run
    /// did all that it can do.
    async fn settle(&mut self) {
        // The model provider gave its calls again, and the real run starts
        // that round at this poll. Until here, the kernel and the stream
        // have the round before, and the driver reads its facts after each
        // step of the trace. Thus the next part starts here, and not at
        // the step `Round`.
        if std::mem::take(&mut self.round_waits) {
            self.next_part();
        }
        let mut stream = self.stream.take();
        settle(&mut stream, |event| self.see(event)).await;
        self.stream = stream;
    }

    /// One event of the display stream of the run. The order rules are the
    /// rules of `StreamSafe` in code_mode_display.qnt: an event of a nested
    /// call comes after the start of its parent call and before its end,
    /// and the states of one call only rise.
    fn see(&self, event: &RunEvent) {
        use sawyer_agent::AgentEvent;
        let mut facts = self.facts.lock().unwrap();
        let call_of = |id: &str| CALLS.iter().position(|call| *call == id);
        // An event of a call of the model after the end of each call: the
        // model gave its calls again, and this is the next round.
        let of_call = matches!(
            event,
            RunEvent::Agent(
                AgentEvent::ToolExecutionStart { .. }
                    | AgentEvent::ToolExecutionEnd { .. }
                    | AgentEvent::ToolExecutionSkipped { .. }
            )
        );
        if of_call && facts.returned == [true; 2] {
            facts.new_round();
        }
        // Sawyer stops the run at the first unknown result. The reader of the
        // events sends the abort signal before it gives this event.
        if matches!(
            event,
            RunEvent::Agent(AgentEvent::ToolRecoveryRequired { .. })
        ) {
            facts.signal = true;
        }
        let fault = match event {
            RunEvent::Agent(AgentEvent::ToolExecutionStart { tool_call_id, .. }) => {
                match call_of(tool_call_id) {
                    Some(call) => {
                        facts.opened[call] = true;
                        None
                    }
                    // The controller gives no event of a nested call.
                    None => Some(format!("a start event for the call {tool_call_id}")),
                }
            }
            RunEvent::Agent(
                AgentEvent::ToolExecutionEnd { tool_call_id, .. }
                | AgentEvent::ToolExecutionSkipped { tool_call_id, .. },
            ) => match call_of(tool_call_id) {
                Some(call) => {
                    facts.returned[call] = true;
                    None
                }
                None => Some(format!("an end event for the call {tool_call_id}")),
            },
            RunEvent::Agent(_) => None,
            RunEvent::Nested(nested) => {
                let wrong = match call_of(&nested.parent_tool_call_id) {
                    None => Some("has no parent call of the model"),
                    Some(parent) if !facts.opened[parent] => {
                        Some("came before the start of its parent call")
                    }
                    Some(parent) if facts.returned[parent] => {
                        Some("came after the end of its parent call")
                    }
                    Some(_) => {
                        let states = facts.shown.entry(nested.tool_call_id.clone()).or_default();
                        let rises = states
                            .last()
                            .is_none_or(|last| last.rank() < nested.status.rank());
                        states.push(nested.status);
                        (!rises).then_some("is not above the state before it")
                    }
                };
                wrong.map(|wrong| {
                    format!(
                        "the state {:?} of the call {} {wrong}",
                        nested.status, nested.tool_call_id
                    )
                })
            }
        };
        if fault.is_some() {
            facts.fault = fault;
        }
    }

    /// The calls in the kernel: the records, and the result messages. The
    /// order of the nested records is the order of the slots of the model.
    fn kernel(&self) -> KernelCalls {
        let calls = self.session.composition.kernel_calls();
        calls.expect("the checkpoint of the run")
    }

    /// For each call of the model: the calls of the failure report in its
    /// result message of part `part`. `None` for a result with no report,
    /// and for a call with no result message.
    ///
    /// The report must be the text of the list of the kernel in the same
    /// message.
    fn reports(&self, part: usize) -> Result<Vec<Option<Vec<NestedToolCall>>>> {
        let history = self.session.composition.committed_history();
        let history = history.expect("the history of the session");
        let mut results = Vec::new();
        for entry in history.messages_with_nested() {
            let (message, nested) = entry.or_else(|error| fault(error.to_string()))?;
            if let Message::ToolResult(result) = message {
                results.push((result, nested));
            }
        }
        let report_of = |id: &&str| -> Result<Option<Vec<NestedToolCall>>> {
            let mut of_call = results
                .iter()
                .filter(|(result, _)| result.tool_call_id == **id);
            let Some((result, nested)) = of_call.nth(part) else {
                return Ok(None);
            };
            let text: String = result
                .content
                .iter()
                .filter_map(|block| match block {
                    InputContent::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect();
            let Some((_, report)) = text.split_once("[tool calls]\n") else {
                return Ok(None);
            };
            let list = NestedToolCall::report(nested);
            let same = match nested.is_empty() {
                true => report.starts_with("No tool call of this script ran."),
                false => report.starts_with(&format!("{list}\n")),
            };
            if !same {
                return fault(format!(
                    "the report of {id} is not the list of the kernel\nthe report:\n{report}\n\
                     the list of the kernel:\n{list}"
                ));
            }
            Ok(Some(nested.clone()))
        };
        CALLS.iter().map(report_of).collect()
    }

    /// The call of a script that the kernel recorded in `slot` of the last
    /// round. The arguments of the call have its number.
    fn made_in(&self, slot: usize) -> usize {
        let kernel = self.kernel();
        let nested = last_round(&kernel, &kernel.nested);
        index_of(&nested[slot].arguments)
    }

    /// A script calls the tool of `kind`: a kind of the model. "other" is
    /// a tool that the script API does not have.
    fn call(&mut self, script: usize, kind: &str) {
        let name = match kind {
            "read" => TOOL,
            "write" => WRITER,
            "remote" => REMOTE,
            "other" => DIRECT,
            kind => panic!("the model has no tool of the kind {kind}"),
        };
        let api = name != DIRECT;
        let (part, index) = {
            let mut facts = self.facts.lock().unwrap();
            facts.made.push(Made {
                script,
                api,
                ..Made::default()
            });
            (facts.part, facts.made.len() - 1)
        };
        self.scripts[part][script]
            .send(ScriptCommand::Call {
                name: name.into(),
                args: json!({ "k": index }),
            })
            .expect("the script runs");
    }

    /// Time passes for a script: one tick of the model. The real clock of
    /// the script decides if it counts the time.
    async fn tick(&mut self, script: usize) {
        let tick = Limits::default().timeout / TIME_LIMIT_TICKS;
        let waiting = {
            let facts = self.facts.lock().unwrap();
            let clock = facts.clocks[facts.part][script].as_ref();
            clock.expect("the script runs").advance(tick);
            facts.cause[facts.part][script].is_some()
        };
        if waiting {
            // After engine exit the host also has a deadline on the paused timer.
            tokio::time::advance(tick).await;
        }
    }

    fn finish(&mut self, script: usize, cause: &'static str) {
        let part = {
            let mut facts = self.facts.lock().unwrap();
            let part = facts.part;
            facts.late[part][script] = cause == LATE;
            part
        };
        self.scripts[part][script]
            .send(ScriptCommand::Finish {
                returns: cause == "return" || cause == LATE,
            })
            .expect("the script runs");
    }

    /// The client answers the question of the call in `slot`.
    fn answer(&mut self, slot: usize, allow: bool) {
        let index = self.made_in(slot);
        let mut facts = self.facts.lock().unwrap();
        let made = &mut facts.made[index];
        made.client.push(allow);
        let answer = made.answer.take().expect("a question waits");
        answer
            .send(if allow {
                ApprovalAnswer::Allow
            } else {
                ApprovalAnswer::Deny("the client refused this call".into())
            })
            .expect("the run waits for the answer");
    }

    /// The tool of the call in `slot` ends.
    fn proceed(&mut self, slot: usize) {
        let index = self.made_in(slot);
        let mut facts = self.facts.lock().unwrap();
        let gate = facts.made[index].gate.take().expect("the tool runs");
        gate.send(()).expect("the tool waits");
    }

    /// The `writer` call in `slot` has its effect.
    fn opens(&mut self, slot: usize) {
        let index = self.made_in(slot);
        let facts = self.facts.lock().unwrap();
        let commands = facts.made[index].writer.as_ref();
        commands
            .expect("the writer runs")
            .send(WriteCommand::Open)
            .expect("the writer waits");
    }

    /// The `writer` call in `slot` ends, with a result or with an error.
    fn write_end(&mut self, slot: usize, error: bool) {
        let index = self.made_in(slot);
        let mut facts = self.facts.lock().unwrap();
        let commands = facts.made[index].writer.take();
        commands
            .expect("the writer runs")
            .send(WriteCommand::End { error })
            .expect("the writer waits");
    }

    fn direct_end(&mut self) {
        let gate = self.facts.lock().unwrap().direct_gate.take();
        gate.expect("the direct tool runs")
            .send(())
            .expect("the direct tool waits");
    }

    /// The client asks for a cancel. This is the work of the ACP adapter: it
    /// denies each question that waits, and then it sends the abort.
    fn cancel(&mut self) {
        {
            let mut facts = self.facts.lock().unwrap();
            facts.cancel_asked = true;
            for made in &mut facts.made {
                if let Some(answer) = made.answer.take() {
                    let _ = answer.send(ApprovalAnswer::Deny(CANCELLED_ANSWER.into()));
                }
            }
            facts.signal = true;
        }
        self.stream
            .as_mut()
            .expect("the run did not end")
            .submit_control(RunControl::Abort)
            .expect("the run takes the abort");
    }

    /// A second prompt during the run.
    fn steer(&mut self) {
        let message = UserMessage {
            content: UserContent::Text("a second prompt".into()),
            timestamp: 0,
        };
        self.stream
            .as_mut()
            .expect("the run did not end")
            .submit_control(RunControl::SteerCurrent(message))
            .expect("the run takes the steer");
    }
}

/// The records of `calls` that are in the last round of the calls of the
/// model. The kernel keeps the records of each round of a live run.
fn last_round<'a>(kernel: &KernelCalls, calls: &'a [KernelCall]) -> Vec<&'a KernelCall> {
    let last = kernel.tools.iter().map(|call| call.round).max();
    let in_last = |call: &&KernelCall| Some(call.round) == last;
    calls.iter().filter(in_last).collect()
}

/// The word of the display model for a state of a nested call.
fn word(status: NestedStatus) -> &'static str {
    match status {
        NestedStatus::Pending => "pending",
        NestedStatus::Waiting => "waiting",
        NestedStatus::Running => "running",
        NestedStatus::Completed | NestedStatus::Failed => "done",
        NestedStatus::Skipped => "skipped",
        NestedStatus::Unknown => "unknown",
    }
}

/// The name that the runtime model has for the end of a nested call in a
/// list.
fn end_word(status: NestedStatus) -> &'static str {
    match status {
        NestedStatus::Completed | NestedStatus::Failed => "done",
        NestedStatus::Skipped => "suppressed",
        NestedStatus::Unknown => "uncertain",
        NestedStatus::Pending | NestedStatus::Waiting | NestedStatus::Running => "open",
    }
}

/// Two calls of the model in a real run. `HOST_POLICY` selects the policy of
/// the run: the host policy of ACP mode, or the native policy of print mode.
pub struct Replay<const HOST_POLICY: bool> {
    runtime: tokio::runtime::Runtime,
    run: Option<Run>,
    /// The number of states that the driver compared.
    compared: Arc<Mutex<usize>>,
    /// The number of steps of the trace, and the last step as text.
    steps: usize,
    at: String,
}

impl<const HOST_POLICY: bool> Default for Replay<HOST_POLICY> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const HOST_POLICY: bool> Replay<HOST_POLICY> {
    pub fn new() -> Self {
        Self {
            runtime: paused_runtime(),
            run: None,
            compared: Default::default(),
            steps: 0,
            at: String::new(),
        }
    }
}

impl<const HOST_POLICY: bool> Drop for Replay<HOST_POLICY> {
    fn drop(&mut self) {
        // A replay that compared no state proves nothing.
        if !std::thread::panicking() {
            assert!(
                *self.compared.lock().unwrap() > 0,
                "the replay compared no state"
            );
        }
    }
}

/// The records of the calls, which the kernel has only while the run is
/// live.
fn live<T>(ended: bool, records: Vec<T>) -> Vec<T> {
    if ended {
        Vec::new()
    } else {
        records
    }
}

thread_local! {
    /// The last state of the model, as text. The replay reads the state of
    /// the model before the state of the run, so an error of the driver can
    /// show it.
    static MODEL: RefCell<String> = const { RefCell::new(String::new()) };
}

/// What the test compares, in the words of the model: the facts of the
/// current part of the session.
#[derive(Debug, Default, PartialEq)]
struct View {
    /// For each call of a script: the script, the API flag, and whether the
    /// kernel has the call, in a record or in a result message.
    made: Vec<(usize, bool, bool)>,
    /// The run ended with the pair of the results. The kernel then removed
    /// the records of the calls, and the result messages have the calls. A
    /// run that Sawyer stopped at an unknown result has no such end.
    ended: bool,
    /// Before that end: the state of each call of the model in the records
    /// of the kernel. "absent" for a call with no record.
    calls: Vec<String>,
    /// Before that end: for each nested record of the kernel, its parent
    /// call and its state.
    slots: Vec<(usize, String)>,
    /// For each call of the model: the nested calls in its result message,
    /// each with its number in `made` and its end. `None` for a call with
    /// no result message.
    results: Vec<Option<Vec<(usize, String)>>>,
    /// After the end of the run, for each call of the model: the calls of
    /// the failure report of its script, each with its number in `made` and
    /// its end. `None` for a call with no report.
    reports: Vec<Option<Vec<(usize, String)>>>,
    /// The number of questions that the client got for each call of a
    /// script.
    questions: Vec<usize>,
    /// The answers of the client for each call of a script.
    client: Vec<Vec<bool>>,
    /// How each script ended. "none" for a script that runs.
    cause: Vec<String>,
    /// The run gave the start event of each call of the model.
    started: Vec<bool>,
    /// The last state that the display stream showed for each call of a
    /// script. "none" for a call with no event.
    shown: Vec<String>,
    /// The effects of the `writer` calls, in their order: the script and
    /// the number in `made` of each call.
    effects: Vec<(usize, usize)>,
    /// The `writer` calls whose tool started, as numbers in `made`.
    begun: Vec<usize>,
    signal: bool,
}

#[derive(Debug, Deserialize)]
struct SpecMade {
    script: usize,
    api: bool,
    reached: bool,
}
#[derive(Debug, Deserialize)]
struct SpecQuestion {
    slot: usize,
}
/// One effect of a `write` call of the model.
#[derive(Debug, Deserialize)]
struct SpecEffect {
    script: usize,
    slot: usize,
}
#[derive(Debug, Deserialize)]
struct SpecDecision {
    slot: usize,
    by: String,
    allow: bool,
}
#[derive(Debug, Deserialize)]
struct SpecCode {
    role: BTreeMap<usize, String>,
    cause: BTreeMap<usize, String>,
    made: Vec<SpecMade>,
    questions: Vec<SpecQuestion>,
    decisions: Vec<SpecDecision>,
    effects: Vec<SpecEffect>,
    /// The `write` calls whose tool started, as slots.
    begun: BTreeSet<usize>,
    signal: bool,
    /// The scripts with a failure report, and the list of each report.
    reported: BTreeSet<usize>,
    report: BTreeMap<usize, Vec<SpecListed>>,
}
/// One event of the display stream of the model.
#[derive(Debug, Deserialize)]
struct SpecShown {
    kind: String,
    id: usize,
    state: String,
}
#[derive(Debug, Deserialize)]
struct SpecDisplay<Out = serde::de::IgnoredAny> {
    stream: Vec<SpecShown>,
    /// The place in `stream` of the first event of this round.
    base: usize,
    /// The id of a nested call in `stream` is its slot plus this number.
    shift: usize,
    out: Out,
}
#[derive(Debug, Deserialize)]
struct SpecChild {
    parent: usize,
    status: String,
}
/// One nested call in the result message of its parent call.
#[derive(Debug, Deserialize)]
struct SpecListed {
    call: usize,
    end: String,
}
#[derive(Debug, Deserialize)]
struct SpecNested {
    made: usize,
    children: BTreeMap<usize, SpecChild>,
    results: BTreeMap<usize, Vec<SpecListed>>,
}
#[derive(Debug, Deserialize)]
struct SpecTool {
    status: String,
}
#[derive(Debug, Deserialize)]
struct SpecRound {
    tools: BTreeMap<usize, SpecTool>,
    /// "ready" after the pair of the results: `ended` in the model.
    phase: String,
}
/// The state of the model, or the facts of the run.
#[derive(Debug, Deserialize)]
#[serde(from = "Spec")]
pub struct Observation {
    /// The model marks the state: the run has no automatic step.
    quiet: bool,
    /// For the facts of the run: the last step of the trace.
    at: String,
    view: View,
}
#[derive(Debug, Deserialize)]
pub struct SpecWith<Out = serde::de::IgnoredAny> {
    #[serde(
        alias = "code_mode_trace_host::code_mode_trace_protocol::quiet",
        alias = "code_mode_trace_native::code_mode_trace_protocol::quiet"
    )]
    quiet: bool,
    #[serde(rename = "code_mode_display_protocol::cm::c")]
    code: SpecCode,
    #[serde(rename = "code_mode_trace_protocol::code_mode_display_protocol::d")]
    display: SpecDisplay<Out>,
    #[serde(rename = "code_mode_protocol::rt::n")]
    nested: SpecNested,
    #[serde(rename = "nested_protocol::top::s")]
    round: SpecRound,
}
type Spec = SpecWith;
impl<Out> SpecWith<Out> {
    /// Split the decoded trace state into the run observation and display output.
    pub fn into_parts(self) -> (Observation, Out) {
        let spec = self;
        let scripts = spec.code.role.iter().filter(|(_, role)| *role == "script");
        // The events of this round.
        let stream = &spec.display.stream[spec.display.base..];
        let shift = spec.display.shift;
        let made = &spec.code.made;
        // The calls that reached the runtime, in their order: the call of
        // slot 0, of slot 1, and so on.
        let reached: Vec<usize> = (0..made.len()).filter(|i| made[*i].reached).collect();
        assert_eq!(reached.len(), spec.nested.made, "one slot for each call");
        let slot_of = |index: usize| reached.iter().position(|made| *made == index);
        let ended = spec.round.phase == "ready";
        let view = View {
            made: made
                .iter()
                .map(|made| (made.script, made.api, made.reached))
                .collect(),
            ended,
            calls: live(
                ended,
                [0, 1]
                    .iter()
                    .map(|call| spec.round.tools[call].status.clone())
                    .collect(),
            ),
            slots: live(
                ended,
                (0..spec.nested.made)
                    .map(|slot| {
                        let child = &spec.nested.children[&slot];
                        (child.parent, child.status.clone())
                    })
                    .collect(),
            ),
            results: [0, 1]
                .iter()
                .map(|call| {
                    let list = spec.nested.results[call].iter();
                    ended.then(|| list.map(|l| (reached[l.call], l.end.clone())).collect())
                })
                .collect(),
            reports: [0, 1]
                .iter()
                .map(|call| {
                    let reported = ended && spec.code.reported.contains(call);
                    let list = spec.code.report.get(call).filter(|_| reported);
                    list.map(|list| {
                        list.iter()
                            .map(|l| (reached[l.call], l.end.clone()))
                            .collect()
                    })
                })
                .collect(),
            questions: (0..made.len())
                .map(|index| {
                    let asked = spec.code.questions.iter();
                    asked.filter(|q| Some(q.slot) == slot_of(index)).count()
                })
                .collect(),
            client: (0..made.len())
                .map(|index| {
                    let answers = spec.code.decisions.iter();
                    answers
                        .filter(|d| Some(d.slot) == slot_of(index) && d.by == "client")
                        .map(|d| d.allow)
                        .collect()
                })
                .collect(),
            cause: scripts
                .map(|(script, _)| spec.code.cause[script].clone())
                .collect(),
            started: [0, 1]
                .iter()
                .map(|call| stream.iter().any(|e| e.kind == "start" && e.id == *call))
                .collect(),
            shown: (0..made.len())
                .map(|index| {
                    let id = slot_of(index).map(|slot| slot + shift);
                    let of_call = |e: &&SpecShown| e.kind == "nested" && Some(e.id) == id;
                    let last = stream.iter().rfind(of_call);
                    last.map_or("none", |e| e.state.as_str()).to_owned()
                })
                .collect(),
            effects: spec
                .code
                .effects
                .iter()
                .map(|effect| (effect.script, reached[effect.slot]))
                .collect(),
            begun: spec.code.begun.iter().map(|slot| reached[*slot]).collect(),
            signal: spec.code.signal,
        };
        MODEL.with(|model| *model.borrow_mut() = format!("quiet: {}\n{view:#?}", spec.quiet));
        (
            Observation {
                quiet: spec.quiet,
                at: String::new(),
                view,
            },
            spec.display.out,
        )
    }
}
impl From<Spec> for Observation {
    fn from(spec: Spec) -> Self {
        spec.into_parts().0
    }
}
// The driver compares only a state that the model marks `quiet`. In each
// other state, the run is between two of its own steps.
impl PartialEq for Observation {
    // The replay compares the state of the model (`self`) with the state of
    // the run (`other`).
    fn eq(&self, other: &Self) -> bool {
        let equal = !(self.quiet && other.quiet) || self.view == other.view;
        if !equal {
            // The replay tool prints no difference in a normal build.
            eprintln!(
                "the model and the run differ after {}\nthe model:\n{:#?}\nthe run:\n{:#?}",
                other.at, self.view, other.view
            );
        }
        equal
    }
}

impl<const HOST_POLICY: bool> State<Replay<HOST_POLICY>> for Observation {
    fn from_driver(d: &Replay<HOST_POLICY>) -> Result<Self> {
        let run = d.run.as_ref().expect("a trace starts with Begin");
        // An error names the step, and it shows the state of the model.
        let view = View::of_run(run).or_else(|error| {
            let model = MODEL.with(|model| model.borrow().clone());
            fault(format!("{error}\nafter {}\nthe model:\n{model}", d.at))
        })?;
        Ok(Self {
            quiet: true,
            at: d.at.clone(),
            view,
        })
    }
}

impl View {
    /// The facts of the current part of the session: the calls in the
    /// kernel, and the facts of the test parts.
    fn of_run(run: &Run) -> Result<Self> {
        let kernel = run.kernel();
        let facts = run.facts.lock().unwrap();
        if let Some(text) = &facts.fault {
            return fault(text.clone());
        }
        let call_of = |id: &str| CALLS.iter().position(|call| *call == id);
        // The records of the last round. The result message of each call of
        // the model in this part: each part before it has one message for
        // the same call id.
        let tools = last_round(&kernel, &kernel.tools);
        let nested = last_round(&kernel, &kernel.nested);
        let results: Vec<Option<&Vec<KernelCall>>> = CALLS
            .iter()
            .map(|id| {
                let mut messages = kernel.results.iter().filter(|(call, _)| call == id);
                messages.nth(facts.part).map(|(_, list)| list)
            })
            .collect();
        // The nested calls of this part that the kernel has: in a record,
        // or in a result message. Each one has a different identity, with
        // the prefix of the call that made it. That call is a call of the
        // model.
        let records = nested.iter().map(|call| (*call, true));
        let lists = results.iter().flatten().flat_map(|list| list.iter());
        let mut known = BTreeMap::new();
        let mut parents = Vec::new();
        for (call, recorded) in records.chain(lists.map(|call| (call, false))) {
            let parent = call.parent.as_deref().unwrap_or_default();
            if !call.id.starts_with(&format!("{parent}.")) {
                return fault(format!(
                    "the nested call {} has the parent {parent:?}",
                    call.id
                ));
            }
            let Some(parent) = call_of(parent) else {
                return fault(format!(
                    "the parent of {} is not a call of the model",
                    call.id
                ));
            };
            let index = index_of(&call.arguments);
            if index < facts.base {
                return fault(format!(
                    "the call {} of this part has the number {index} of a call before it",
                    call.id
                ));
            }
            if recorded {
                if known.insert(call.id.as_str(), index).is_some() {
                    return fault(format!("two nested records have the identity {}", call.id));
                }
                parents.push(parent);
            } else {
                // A record and a result message can have the same call.
                let same = *known.entry(call.id.as_str()).or_insert(index) == index;
                if !same {
                    return fault(format!("the call {} has two numbers", call.id));
                }
            }
        }
        // The stream shows only calls that the kernel has.
        for id in facts.shown.keys() {
            if !known.contains_key(id.as_str()) {
                return fault(format!(
                    "the stream showed the call {id}, and the kernel has {kernel:?}"
                ));
            }
        }
        // The identity of each call of a script that the kernel has. `made`
        // is the number of the call among the calls of this part.
        let id_of = |made: usize| {
            let index = facts.base + made;
            known.iter().find(|(_, known)| **known == index)
        };
        let made = facts.made_now();
        let scripts = if run.second_script { 2 } else { 1 };
        // Sawyer stopped the run at an unknown result of a call of the
        // model. The runtime did not pair the results of that round, so the
        // kernel keeps its records after the end of the run.
        let halted = tools.iter().any(|call| call.state == "uncertain");
        let ended = kernel.ended && !halted;
        // A result message has its text at the end of the run.
        let reports = match ended {
            true => run.reports(facts.part)?,
            false => vec![None; CALLS.len()],
        };
        Ok(View {
            made: made
                .iter()
                .enumerate()
                .map(|(index, made)| (made.script, made.api, id_of(index).is_some()))
                .collect(),
            ended,
            calls: live(
                ended,
                CALLS
                    .iter()
                    .map(|id| {
                        let record = tools.iter().find(|call| call.id == *id);
                        record.map_or("absent", |call| call.state).to_owned()
                    })
                    .collect(),
            ),
            slots: live(
                ended,
                parents
                    .into_iter()
                    .zip(&nested)
                    .map(|(parent, call)| (parent, call.state.to_owned()))
                    .collect(),
            ),
            results: results
                .iter()
                .map(|list| {
                    list.map(|list| {
                        list.iter()
                            .map(|call| {
                                let index = index_of(&call.arguments) - facts.base;
                                (index, call.state.to_owned())
                            })
                            .collect()
                    })
                })
                .collect(),
            reports: reports
                .iter()
                .map(|report| {
                    report.as_ref().map(|calls| {
                        calls
                            .iter()
                            .map(|call| {
                                let index = index_of(&call.args) - facts.base;
                                (index, end_word(call.status).to_owned())
                            })
                            .collect()
                    })
                })
                .collect(),
            questions: made.iter().map(|made| made.asked).collect(),
            client: made.iter().map(|made| made.client.clone()).collect(),
            // What the script did, from the test engine. For a script that
            // returned at its time limit, the cause is the one that the
            // result of `exec` has. With no such result, the name of
            // the step stays, and it is equal to no cause of the model.
            cause: (0..scripts)
                .map(|script| {
                    let timed_out = facts.timed_out[facts.part][script];
                    let cause = match facts.cause[facts.part][script] {
                        Some(LATE | "return" | "exception" | "calls") if timed_out => "time",
                        Some(cause) => {
                            if timed_out {
                                return fault(format!(
                                    "the result of script {script} is the time limit, and the script \
                                     ended with the cause {cause}"
                                ));
                            }
                            cause
                        }
                        None => "none",
                    };
                    Ok(cause.to_owned())
                })
                .collect::<Result<_>>()?,
            started: facts.opened.to_vec(),
            shown: (0..made.len())
                .map(|index| {
                    let states = id_of(index).and_then(|(id, _)| facts.shown.get(*id));
                    let last = states.and_then(|states| states.last());
                    last.map_or("none", |state| word(*state)).to_owned()
                })
                .collect(),
            effects: facts
                .effects
                .iter()
                .filter(|index| **index >= facts.base)
                .map(|index| (facts.made[*index].script, index - facts.base))
                .collect(),
            begun: (0..made.len()).filter(|index| made[*index].begun).collect(),
            signal: facts.signal,
        })
    }
}

impl<const HOST_POLICY: bool> Driver for Replay<HOST_POLICY> {
    type State = Observation;

    fn config() -> Config {
        Config {
            state: &[],
            nondet: if HOST_POLICY {
                &["code_mode_trace_host::code_mode_trace_protocol::taken"]
            } else {
                &["code_mode_trace_native::code_mode_trace_protocol::taken"]
            },
        }
    }

    fn step(&mut self, step: &Step) -> Result {
        let pick = |name: &str| step.nondet_picks.get(name).expect("a pick").clone();
        let p = usize::deserialize(pick("p"))?;
        let k = usize::deserialize(pick("k"))?;
        let flag = bool::deserialize(pick("flag"))?;
        let cause = String::deserialize(pick("cause"))?;
        let kind = String::deserialize(pick("kind"))?;
        if step.action_taken == "Begin" {
            self.steps = 0;
        }
        self.steps += 1;
        self.at = format!(
            "step {} of the trace: {} (p {p}, k {k}, flag {flag}, cause {cause:?})",
            self.steps, step.action_taken
        );
        // The second call of the model in the next part: for `Begin` and
        // for `Prompt`.
        let second_script = String::deserialize(pick("role1"))? == "script";
        if step.action_taken == "Begin" {
            // A test with many traces uses one driver for all of them. `k`:
            // the rounds of the run after the first one.
            let old = self.run.take();
            let run = self.runtime.block_on(async {
                drop(old);
                Run::start(HOST_POLICY, second_script, k).await
            });
            self.run = Some(run);
            return Ok(());
        }
        let run = self.run.as_mut().expect("a trace starts with Begin");
        match step.action_taken.as_str() {
            // A step that the run takes by itself, a step of the ACP
            // adapter, and a step with no effect. The replay on the real
            // adapter is `crates/cli/src/modes/acp/display_trace.rs`.
            "Auto" | "Take" | "Ask" | "Respond" | "Idle" | "Hold" => {}
            // The run does all that it can do. The comparison follows.
            "Quiet" => {
                self.runtime.block_on(run.settle());
                *self.compared.lock().unwrap() += 1;
            }
            "Call" => run.call(p, &kind),
            "Tick" => self.runtime.block_on(run.tick(p)),
            "Late" => run.finish(p, LATE),
            "Finish" => run.finish(
                p,
                if cause == "return" {
                    "return"
                } else {
                    "exception"
                },
            ),
            "Answer" => run.answer(k, flag),
            "Proceed" => run.proceed(k),
            "Opens" => run.opens(k),
            "WriteEnd" => run.write_end(k, flag),
            "DirectEnd" => run.direct_end(),
            "Cancel" => run.cancel(),
            "Steer" => run.steer(),
            // The run takes this step by itself, at the next poll.
            "Round" => run.round_waits = true,
            "Prompt" => self
                .runtime
                .block_on(async { run.next_prompt(second_script) }),
            action => return fault(format!("unknown trace action: {action}")),
        }
        Ok(())
    }
}

// `code_mode_trace_host` runs once with the ACP display adapter in
// `crates/cli/src/modes/acp/display_trace.rs`.
sawyer_agent::code_mode_trace_tests!(
    quint_code_mode_calls_native,
    "code_mode_trace_native",
    Replay::<false>::new,
    only_package = "sawyer-codemode"
);
