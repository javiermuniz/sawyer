//! Replay the traces of `specs/agent-runtime/plan_mode_api_trace.qnt` on a
//! real run.
//!
//! Each trace is one run of the real runtime controller in a real session.
//! The real parts are the kernel, the runner, the controller, the native
//! policy, the `exec` tool, the read-only `bash` of plan mode, and the
//! tool lists of the interactive mode: `RunTools` makes the list of each
//! mode, and `ModeLists::set` gives the session a list. The interactive
//! shell calls that same function at the start of a run and at each change
//! of the mode.
//!
//! The model gives the inputs: a change of the mode, a call of a script, the
//! end of a tool, and the end of a script. Between two inputs, the run takes
//! its own steps. The model has them as automatic steps, and the driver does
//! nothing for them. In each state that the model marks `quiet`, the driver
//! lets the run do all that it can do, and it compares the run with the
//! model.
//!
//! What the driver compares, and where it reads each fact:
//! - The mode and the number of changes: the policy revision of the session
//!   in the kernel. It names the list and its serial.
//! - The state of each call, and the nested calls: the records of the
//!   kernel. After the end of the run: the result messages of the kernel.
//! - A call that a list refused: the record of the kernel, or the result
//!   message. The message of a call of the model has the reason of the list,
//!   and that reason tells the model the mode.
//! - The tool that started for a call: the tool itself records it. The
//!   limited `bash` is the real read-only tool on an environment of the
//!   test, so only that tool reaches the environment.
//! - The script API of a script: the names that the real `exec` gave
//!   to the engine.
//! - The tools and the system text of each model request: the request that
//!   the model provider got.
//!
//! The test parts, and what they decide:
//! - The model provider gives two tool calls, and then the last answer.
//!   With the flag of `Begin`, it changes the mode while it makes its first
//!   answer.
//! - The script engine has no script language. The trace decides when a
//!   script makes a call and when it ends.
//! - The tools `read`, `write`, and `bash` of the full list record their
//!   start, and each one ends when the trace tells it to end.
use super::*;
use quint_connect::{Config, Driver, Result, State, Step};
use sawyer_agent::composition::{KernelCall, KernelCalls, RunStream};
use sawyer_agent::native_configuration::fixtures::{
    open_session, paused_runtime, replay_plan_mode_traces, settle, start_run_with,
};
use sawyer_agent::native_session::OpenedSession;
use sawyer_ai::providers::faux::{
    faux_assistant_message, faux_text, faux_tool_call, register_faux_provider, FauxProviderHandle,
    FauxResponseStep, RegisterFauxProviderOptions,
};
use sawyer_ai::{Context, StopReason};
use sawyer_codemode::fixtures::{GatedEnv, GatedTool, ScriptCommand, TraceEngine, TraceScript};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use tokio::sync::{mpsc, oneshot};

/// The call ids of the two calls of the model.
const CALLS: [&str; 2] = ["tc1", "tc2"];
/// The start of the reason of each list for a tool that it withholds.
const REASON: &str = "Plan mode is";

/// A nested call, in the order of the records of the kernel.
#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Slot {
    parent: usize,
    status: String,
}

/// One call of a script.
#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Made {
    script: usize,
    tool: String,
    /// The script API of the script has the tool.
    shown: bool,
}

/// The tool of a call started. `call`: the number of the call of the
/// model, or the slot of the nested call.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct Started {
    nested: bool,
    call: usize,
    /// The tool is the tool of the read-only view.
    limited: bool,
}

/// A list refused a call.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct Refused {
    nested: bool,
    call: usize,
    withheld: bool,
}

/// The list of one model request: 0 is the full list, and 1 is the
/// read-only view.
#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Request {
    tools: usize,
    text: usize,
}

/// A nested call in the result message of its parent call.
#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Listed {
    call: usize,
    end: String,
}

/// What the test compares: `Seen` of plan_mode_api.qnt.
#[derive(Debug, Default, PartialEq, Deserialize)]
struct Seen {
    plan: bool,
    version: u64,
    ended: bool,
    calls: Vec<String>,
    slots: Vec<Slot>,
    made: Vec<Made>,
    starts: BTreeSet<Started>,
    refused: BTreeSet<Refused>,
    requests: Vec<Request>,
    results: Vec<Vec<Listed>>,
}

/// The facts of one session that the test parts observed.
#[derive(Default)]
struct Facts {
    /// The mode that the user selected.
    plan: bool,
    /// The script API that each script got at its start.
    apis: [Option<Vec<String>>; 2],
    made: Vec<Made>,
    /// The number of the calls that the scripts gave to `exec`.
    sent: usize,
    starts: Vec<Started>,
    /// The gate of each tool that runs, by the flag `nested` and the number
    /// of its call.
    gates: BTreeMap<(bool, usize), oneshot::Sender<()>>,
    requests: Vec<Request>,
    /// A fact that the model cannot have, as text.
    fault: Option<String>,
}

type Shared = Arc<Mutex<Facts>>;

/// The command of a call. Its last word names the call: `d` and the number
/// of a call of the model, or `n` and the slot of a nested call. The
/// read-only `bash` permits the command.
fn command(nested: bool, call: usize) -> Value {
    let kind = if nested { 'n' } else { 'd' };
    json!({ "command": format!("ls {kind}{call}") })
}

/// The call that a command names.
fn call_of(command: &str) -> Option<(bool, usize)> {
    let word = command.rsplit(' ').next()?;
    let nested = match word.chars().next()? {
        'n' => true,
        'd' => false,
        _ => return None,
    };
    Some((nested, word[1..].parse().ok()?))
}

impl Facts {
    /// The tool of a call started. The result is the gate of the tool.
    fn start(&mut self, command: &str, limited: bool) -> oneshot::Receiver<()> {
        let (gate, open) = oneshot::channel();
        match call_of(command) {
            Some((nested, call)) => {
                self.started(nested, call, limited);
                self.gates.insert((nested, call), gate);
            }
            None => self.fault = Some(format!("a tool got the command {command:?}")),
        }
        open
    }

    fn started(&mut self, nested: bool, call: usize, limited: bool) {
        let again = |start: &Started| start.nested == nested && start.call == call;
        if self.starts.iter().any(again) {
            self.fault = Some(format!(
                "the call {call} (nested: {nested}) started two times"
            ));
        }
        self.starts.push(Started {
            nested,
            call,
            limited,
        });
    }
}

/// One run of the real controller in a new session.
struct Run {
    facts: Shared,
    /// The run. `None` after its end.
    stream: Option<RunStream>,
    /// The commands of the driver for each script.
    scripts: [mpsc::UnboundedSender<ScriptCommand>; 2],
    /// The calls of the model that are `exec` calls.
    script: [bool; 2],
    /// The tool lists of the session, as in the interactive shell.
    lists: Arc<Mutex<ModeLists>>,
    provider: FauxProviderHandle,
    session: OpenedSession,
    _directory: tempfile::TempDir,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stream = None;
        self.provider.unregister();
    }
}

/// The inputs of the step `Begin`.
struct Begin {
    plan: bool,
    script: [bool; 2],
    /// The tool of each call of the model that is not an `exec` call.
    gives: [String; 2],
    /// The user changes the mode while the model makes its first answer.
    flips: bool,
}

impl Run {
    async fn start(begin: Begin) -> Self {
        let Begin {
            plan,
            script,
            gives,
            flips,
        } = begin;
        let directory = tempfile::tempdir().expect("a temporary directory");
        let facts = Shared::default();
        facts.lock().unwrap().plan = plan;
        let (first, first_commands) = mpsc::unbounded_channel();
        let (second, second_commands) = mpsc::unbounded_channel();
        let commands = Mutex::new([Some(first_commands), Some(second_commands)]);
        let engine = TraceEngine::new({
            let facts = facts.clone();
            move |code: &str, api: &[String], _: &sawyer_codemode::ScriptClock| {
                let script: usize = code.parse().expect("the number of the script");
                let commands = commands.lock().unwrap()[script]
                    .take()
                    .expect("one run for each script");
                let mut facts = facts.lock().unwrap();
                // Only the `exec` of the read-only view has no `write`
                // in its script API.
                let limited = !api.iter().any(|name| name == "write");
                facts.started(false, script, limited);
                facts.apis[script] = Some(api.to_vec());
                TraceScript {
                    commands,
                    ended: Box::new(|_| {}),
                }
            }
        });
        // The tools of the full list. Each one records its start.
        let tool = |name: &'static str| {
            let facts = facts.clone();
            let parameters = json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"]
            });
            let start = move |_: &str, args: &Value| {
                let command = args["command"].as_str().unwrap_or_default();
                facts.lock().unwrap().start(command, false)
            };
            let tool: Arc<dyn AgentTool> = Arc::new(GatedTool::new(name, parameters, start));
            SelectedTool::Native(tool)
        };
        // The environment of the read-only `bash`. Only that tool uses it.
        let env: Arc<dyn ExecutionEnv> = Arc::new(GatedEnv::new({
            let facts = facts.clone();
            move |command: &str| facts.lock().unwrap().start(command, true)
        }));
        // Each tool of a list is in the script API of that list. The
        // default script API has only tools that read.
        let process = RunTools::with_scripts(
            vec![tool("read"), tool("write"), tool("bash")],
            |_| true,
            Arc::new(engine),
        );
        // The names of the tools of each list: the full list, and then the
        // read-only view.
        let names = [false, true].map(|plan| -> BTreeSet<String> {
            let list = process.list(plan, env.clone());
            let names = list.tools.iter().map(|(tool, _)| tool.definition().name);
            names.collect()
        });
        let session = open_session(directory.path()).await;
        let lists = Arc::new(Mutex::new(ModeLists::new(process, env)));
        let provider = register_faux_provider(RegisterFauxProviderOptions::default());

        // The model provider records the list of each request.
        let request = {
            let facts = facts.clone();
            move |context: &Context| {
                let tools: BTreeSet<String> = context
                    .tools
                    .iter()
                    .flatten()
                    .map(|tool| tool.name.clone())
                    .collect();
                let system = context.system_prompt.as_deref().unwrap_or_default();
                let text = usize::from(system.contains(PLAN_MODE_PREAMBLE));
                let mut facts = facts.lock().unwrap();
                match names.iter().position(|list| *list == tools) {
                    Some(tools) => facts.requests.push(Request { tools, text }),
                    None => facts.fault = Some(format!("a request with the tools {tools:?}")),
                }
            }
        };
        let calls = {
            let (facts, lists) = (facts.clone(), lists.clone());
            let composition = session.composition.clone();
            let request = request.clone();
            move |_: usize, context: &Context| {
                request(context);
                if flips {
                    // The user changes the mode while the model answers.
                    let plan = {
                        let mut facts = facts.lock().unwrap();
                        facts.plan = !facts.plan;
                        facts.plan
                    };
                    if let Err(error) = lists.lock().unwrap().set(&composition, plan) {
                        facts.lock().unwrap().fault = Some(format!("the mode change: {error}"));
                    }
                }
                let call = |p: usize| {
                    if script[p] {
                        faux_tool_call(EXEC, json!({ "code": p.to_string() }), CALLS[p])
                    } else {
                        faux_tool_call(gives[p].as_str(), command(false, p), CALLS[p])
                    }
                };
                faux_assistant_message(vec![call(0), call(1)], StopReason::ToolUse)
            }
        };
        let done = move |_: usize, context: &Context| {
            request(context);
            faux_assistant_message(vec![faux_text("done")], StopReason::Stop)
        };
        provider.set_responses(vec![
            FauxResponseStep::Factory(Box::new(calls)),
            FauxResponseStep::Factory(Box::new(done)),
        ]);

        // The start of a run in the shell: the session gets the list of the
        // mode, and the run gets the lists of the session.
        let tools = lists
            .lock()
            .unwrap()
            .set(&session.composition, plan)
            .expect("the tool list of the mode");
        let stream = start_run_with(&session, provider.get_model(), tools, "run the trace");
        Self {
            facts,
            stream: Some(stream),
            scripts: [first, second],
            script,
            lists,
            provider,
            session,
            _directory: directory,
        }
    }

    /// The user changes the mode: the action of the shell for the key.
    fn toggle(&mut self) -> Result {
        let plan = {
            let mut facts = self.facts.lock().unwrap();
            facts.plan = !facts.plan;
            facts.plan
        };
        let changed = self
            .lists
            .lock()
            .unwrap()
            .set(&self.session.composition, plan);
        changed
            .map(|_| ())
            .or_else(|error| fault(format!("the mode change: {error}")))
    }

    /// The script of the call `p` calls `tool`. A tool outside the script
    /// API is not a function of the script, so the script makes no call.
    fn call(&mut self, p: usize, tool: &str) -> Result {
        let slot = {
            let mut facts = self.facts.lock().unwrap();
            let Some(api) = &facts.apis[p] else {
                return fault(format!("the script of the call {p} did not start"));
            };
            let shown = api.iter().any(|name| name == tool);
            facts.made.push(Made {
                script: p,
                tool: tool.to_owned(),
                shown,
            });
            if !shown {
                return Ok(());
            }
            facts.sent += 1;
            facts.sent - 1
        };
        let call = ScriptCommand::Call {
            name: tool.to_owned(),
            args: command(true, slot),
        };
        self.scripts[p]
            .send(call)
            .or_else(|_| fault(format!("the script {p} does not run")))
    }

    /// The tool of a call ends.
    fn open(&mut self, nested: bool, call: usize) -> Result {
        match self.facts.lock().unwrap().gates.remove(&(nested, call)) {
            // A tool that ended at its abort signal has no receiver.
            Some(gate) => {
                let _ = gate.send(());
                Ok(())
            }
            None => fault(format!(
                "no tool runs for the call {call} (nested: {nested})"
            )),
        }
    }

    /// The tool of the call `p` of the model ends: a tool, or a script.
    fn end(&mut self, p: usize) -> Result {
        if !self.script[p] {
            return self.open(false, p);
        }
        let finish = ScriptCommand::Finish { returns: true };
        self.scripts[p]
            .send(finish)
            .or_else(|_| fault(format!("the script {p} does not run")))
    }

    /// The facts of the run, in the words of the model.
    fn seen(&self) -> Result<Seen> {
        let kernel = self.session.composition.kernel_calls();
        let kernel =
            kernel.or_else(|error| fault(format!("the checkpoint of the run: {error}")))?;
        let facts = self.facts.lock().unwrap();
        if let Some(text) = &facts.fault {
            return fault(text.clone());
        }
        let (label, version) = list_of(&kernel.policy_revision)?;
        let call_of_id = |id: &str| CALLS.iter().position(|call| *call == id);
        // The parent of a nested call is a call of the model, and the
        // command of the call has its slot.
        let nested = |call: &KernelCall| -> Result<(usize, usize)> {
            let parent = call.parent.as_deref().and_then(call_of_id);
            let slot = call.arguments["command"].as_str().and_then(call_of);
            match (parent, slot) {
                (Some(parent), Some((true, slot))) => Ok((parent, slot)),
                _ => fault(format!("the kernel has the nested call {call:?}")),
            }
        };
        let mut slots = Vec::new();
        let mut refused = BTreeSet::new();
        for call in &kernel.nested {
            let (parent, slot) = nested(call)?;
            slots.push(Slot {
                parent,
                status: call.state.to_owned(),
            });
            if call.withheld {
                refused.insert(Refused {
                    nested: true,
                    call: slot,
                    withheld: true,
                });
            }
        }
        let mut results = vec![Vec::new(); CALLS.len()];
        for (parent, list) in &kernel.results {
            for call in list {
                let (parent_of_call, slot) = nested(call)?;
                if call_of_id(parent) != Some(parent_of_call) {
                    return fault(format!("the message of {parent} lists the call {call:?}"));
                }
                results[parent_of_call].push(Listed {
                    call: slot,
                    end: call.state.to_owned(),
                });
                if call.withheld {
                    refused.insert(Refused {
                        nested: true,
                        call: slot,
                        withheld: true,
                    });
                }
            }
        }
        // A call of the model that a list refused: its record while the
        // run is live, and then its result message, with the reason of the
        // list.
        for (p, id) in CALLS.iter().enumerate() {
            let record = kernel.tools.iter().find(|call| call.id == *id);
            let message = kernel.values.iter().find(|(call, _)| call == id);
            if record.is_some_and(|call| call.withheld)
                || message.is_some_and(|(_, value)| value.to_string().contains(REASON))
            {
                refused.insert(Refused {
                    nested: false,
                    call: p,
                    withheld: true,
                });
            }
        }
        Ok(Seen {
            plan: label == "plan",
            version,
            ended: kernel.ended,
            calls: live(&kernel, || {
                let state = |id: &&str| {
                    let record = kernel.tools.iter().find(|call| call.id == **id);
                    record.map_or("absent", |call| call.state).to_owned()
                };
                CALLS.iter().map(state).collect()
            }),
            slots: live(&kernel, || slots),
            made: facts.made.clone(),
            starts: facts.starts.iter().cloned().collect(),
            refused,
            requests: facts.requests.clone(),
            results: if kernel.ended { results } else { Vec::new() },
        })
    }
}

/// The records of the calls, which the kernel has only while the run is
/// live.
fn live<T>(kernel: &KernelCalls, records: impl FnOnce() -> Vec<T>) -> Vec<T> {
    if kernel.ended {
        Vec::new()
    } else {
        records()
    }
}

/// The label and the serial of the tool list in a policy revision of the
/// session: `<policy>#tools:<label>:<serial>`.
fn list_of(revision: &str) -> Result<(&str, u64)> {
    let parts = revision.split_once("#tools:").and_then(|(_, list)| {
        let (label, serial) = list.rsplit_once(':')?;
        Some((label, serial.parse().ok()?))
    });
    parts.map_or_else(
        || fault(format!("the session has the policy revision {revision:?}")),
        Ok,
    )
}

/// An error of the replay.
fn fault<T>(text: String) -> Result<T> {
    Err(std::io::Error::other(text).into())
}

struct Replay {
    runtime: tokio::runtime::Runtime,
    run: Option<Run>,
    /// The number of states that the driver compared.
    compared: usize,
    /// The number of steps of the trace, and the last step as text.
    steps: usize,
    at: String,
}

impl Replay {
    fn new() -> Self {
        Self {
            runtime: paused_runtime(),
            run: None,
            compared: 0,
            steps: 0,
            at: String::new(),
        }
    }
}

impl Drop for Replay {
    fn drop(&mut self) {
        // A replay that compared no state proves nothing.
        if !std::thread::panicking() {
            assert!(self.compared > 0, "the replay compared no state");
        }
    }
}

/// The state of the model, or the facts of the run.
#[derive(Debug, Deserialize)]
struct Observation {
    /// The model marks the state: the run has no automatic step.
    quiet: bool,
    seen: Seen,
    /// For the facts of the run: the last step of the trace.
    #[serde(skip)]
    at: String,
}

// The driver compares only a state that the model marks `quiet`. In each
// other state, the run is between two of its own steps.
impl PartialEq for Observation {
    // The replay compares the state of the model (`self`) with the state of
    // the run (`other`).
    fn eq(&self, other: &Self) -> bool {
        let equal = !(self.quiet && other.quiet) || self.seen == other.seen;
        if !equal {
            // The replay tool prints no difference in a normal build.
            eprintln!(
                "the model and the run differ after {}\nthe model:\n{:#?}\nthe run:\n{:#?}",
                other.at, self.seen, other.seen
            );
        }
        equal
    }
}

impl State<Replay> for Observation {
    fn from_driver(d: &Replay) -> Result<Self> {
        let run = d.run.as_ref().expect("a trace starts with Begin");
        let seen = run.seen();
        let seen = seen.or_else(|error| fault(format!("{error}\nafter {}", d.at)))?;
        Ok(Self {
            quiet: true,
            seen,
            at: d.at.clone(),
        })
    }
}

impl Driver for Replay {
    type State = Observation;

    fn config() -> Config {
        Config {
            state: &[],
            nondet: &["taken"],
        }
    }

    fn step(&mut self, step: &Step) -> Result {
        let pick = |name: &str| step.nondet_picks.get(name).expect("a pick").clone();
        let flag = |name: &str| bool::deserialize(pick(name));
        let text = |name: &str| String::deserialize(pick(name));
        let p = usize::deserialize(pick("p"))?;
        let k = usize::deserialize(pick("k"))?;
        let tool = text("tool")?;
        if step.action_taken == "Begin" {
            self.steps = 0;
        }
        self.steps += 1;
        self.at = format!(
            "step {} of the trace: {} (p {p}, k {k}, tool {tool:?})",
            self.steps, step.action_taken
        );
        if step.action_taken == "Begin" {
            let begin = Begin {
                plan: flag("plan")?,
                script: [flag("script0")?, flag("script1")?],
                gives: [text("a")?, text("b")?],
                flips: flag("flag")?,
            };
            // A test with many traces uses one driver for all of them.
            let old = self.run.take();
            let run = self.runtime.block_on(async {
                drop(old);
                Run::start(begin).await
            });
            self.run = Some(run);
            return Ok(());
        }
        let run = self.run.as_mut().expect("a trace starts with Begin");
        match step.action_taken.as_str() {
            // A step that the run takes by itself, and a step with no
            // effect.
            "Auto" | "Idle" => Ok(()),
            // The run does all that it can do. The comparison follows.
            "Quiet" => {
                self.runtime.block_on(settle(&mut run.stream, |_| {}));
                self.compared += 1;
                Ok(())
            }
            "Toggle" => run.toggle(),
            "Call" => run.call(p, &tool),
            "Proceed" => run.open(true, k),
            "End" => run.end(p),
            action => fault(format!("unknown trace action: {action}")),
        }
    }
}

#[test]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_plan_mode_api_live_run() -> Result {
    replay_plan_mode_traces(Replay::new)
}
