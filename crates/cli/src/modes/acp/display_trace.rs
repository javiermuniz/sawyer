//! Replay the adapter steps of the display model on a real ACP session.
//!
//! Model: `specs/agent-runtime/code_mode_display.qnt`, through the trace
//! module of `code_mode_calls_trace.qnt`. The model gives the events of a
//! run and the approval requests of the host policy, in their order on the
//! two channels. The real adapter writes the messages, and the test compares
//! each one with the messages of the model.
//!
//! The run is a test part here. `crates/codemode/tests/quint_code_mode_calls.rs`
//! replays the same traces on a real run, and it compares the events.
use super::*;
use futures::{future::BoxFuture, FutureExt};
use quint_connect::{Config, Driver, Result, State, Step};
use sawyer_agent::composition::{NestedStatus, NestedToolCall};
use sawyer_agent::host_approval::ApprovalRequest;
use sawyer_agent::{AgentEvent, AgentToolResult};
use sawyer_runtime_host::SkipCauseCode;
use std::collections::BTreeMap;

#[path = "../../../../codemode/tests/quint_code_mode_calls.rs"]
mod calls_trace;

/// The call ids of the two calls of the model.
const CALLS: [&str; 2] = ["tc1", "tc2"];

/// The slots of the model for nested calls. A nested call of a later round
/// of a run has the id of its slot plus this number for each earlier round.
const SLOTS: usize = 5;

/// The id on the wire of the nested call with the id `k` in the model. The
/// adapter reads no number from an id, so the number is the id of the model.
fn nested_id(parent: usize, k: usize) -> String {
    format!("{}.{}", CALLS[parent], k + 1)
}

fn arguments(k: usize) -> Value {
    json!({ "path": k.to_string() })
}

/// One message of the adapter, in the words of the model.
#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Sent {
    kind: String,
    nested: bool,
    id: usize,
    /// For a nested call: the call of the model that made it. If not, -1.
    parent: i64,
    status: String,
}

impl Sent {
    /// `id`: the call id on the wire. The id of a nested call has the id of
    /// its parent call.
    fn new(kind: &str, id: &Value, status: &str) -> Self {
        let id = id.as_str().expect("the id of a call");
        let call_of = |id: &str| {
            let call = CALLS.iter().position(|call| *call == id);
            call.expect("a call of the model")
        };
        let (nested, id, parent) = match id.split_once('.') {
            Some((parent, number)) => {
                let number = number.parse::<usize>().expect("the id of the model");
                (true, number - 1, call_of(parent) as i64)
            }
            None => (false, call_of(id), -1),
        };
        Self {
            kind: kind.into(),
            nested,
            id,
            parent,
            status: status.into(),
        }
    }

    /// A message with no call: the answer to a prompt, or the next prompt
    /// of the client.
    fn plain(kind: &str) -> Self {
        Self {
            kind: kind.into(),
            nested: false,
            id: 0,
            parent: -1,
            status: String::new(),
        }
    }
}

struct Replay {
    session: Option<Session<Vec<u8>>>,
    /// Each message that the adapter wrote.
    out: Vec<Sent>,
    /// The wait of the run for the answer about a nested call, by its id
    /// in the model.
    waits: BTreeMap<usize, BoxFuture<'static, ApprovalAnswer>>,
    /// The request id of the question about a nested call, by its id in
    /// the model.
    asked: BTreeMap<usize, Value>,
    /// The id of a nested call in the model is its slot plus this number.
    shift: usize,
    dir: tempfile::TempDir,
    runtime: tokio::runtime::Runtime,
}

impl Replay {
    fn new() -> Self {
        Self {
            session: None,
            out: Vec::new(),
            waits: BTreeMap::new(),
            asked: BTreeMap::new(),
            shift: 0,
            dir: tempfile::tempdir().unwrap(),
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        }
    }

    /// A new session with one prompt that runs.
    fn begin(&mut self) {
        self.waits.clear();
        self.asked.clear();
        self.out.clear();
        self.shift = 0;
        let mut session = self
            .runtime
            .block_on(fixture(self.dir.path(), SessionMode::Ephemeral));
        session.streaming = true;
        self.session = Some(session);
    }

    /// The next round of the run: the model gives its calls again. A nested
    /// call gets a new id.
    fn round(&mut self) {
        self.shift += SLOTS;
    }

    /// The client sends the next prompt, after the answer to the one before.
    /// A nested call can get an id of the run before.
    fn prompt(&mut self) {
        self.shift = 0;
        let session = self.session();
        session.run_id = Some(json!(2));
        session.request_id = Some(json!(2));
        session.stop = "end_turn";
        session.streaming = true;
        self.out.push(Sent::plain("prompt"));
    }

    /// The adapter answers the prompt.
    fn respond(&mut self) {
        let runtime = &self.runtime;
        let session = self.session.as_mut().expect("a trace starts with Begin");
        runtime.block_on(session.finish_turn(End::Success));
    }

    fn session(&mut self) -> &mut Session<Vec<u8>> {
        self.session.as_mut().expect("a trace starts with Begin")
    }

    /// The adapter takes one event of the run. `k`: the call of the model,
    /// or the id of the nested call in the model.
    fn take(&mut self, kind: &str, k: usize, parent: usize, state: &str) {
        let call = || (CALLS[k].to_owned(), "exec".to_owned());
        let event = match kind {
            "start" => {
                let (tool_call_id, tool_name) = call();
                AgentEvent::ToolExecutionStart {
                    tool_call_id,
                    tool_name,
                    args: json!({ "code": "0" }),
                }
            }
            // A call with an unknown result. The run stops after it.
            "recovery" => {
                let (tool_call_id, tool_name) = call();
                AgentEvent::ToolRecoveryRequired {
                    tool_call_id,
                    tool_name,
                    reason: "the result is unknown".into(),
                }
            }
            // The end of a call that did not run.
            "end" if state == "suppressed" => {
                let (tool_call_id, tool_name) = call();
                AgentEvent::ToolExecutionSkipped {
                    tool_call_id,
                    tool_name,
                    cause: SkipCauseCode::PolicyDenied,
                    reason: "skipped".into(),
                    is_error: true,
                }
            }
            "end" => {
                let (tool_call_id, tool_name) = call();
                AgentEvent::ToolExecutionEnd {
                    tool_call_id,
                    tool_name,
                    result: AgentToolResult::text("result"),
                    is_error: false,
                }
            }
            "nested" => {
                let status = match state {
                    "pending" => NestedStatus::Pending,
                    "running" => NestedStatus::Running,
                    "done" => NestedStatus::Completed,
                    "skipped" => NestedStatus::Skipped,
                    "unknown" => NestedStatus::Unknown,
                    state => panic!("unknown state of a nested call: {state}"),
                };
                let nested = NestedToolCall {
                    parent_tool_call_id: CALLS[parent].into(),
                    tool_call_id: nested_id(parent, k),
                    tool_name: "read".into(),
                    args: arguments(k),
                    status,
                    cause: (status == NestedStatus::Skipped).then_some(SkipCauseCode::PolicyDenied),
                };
                let runtime = &self.runtime;
                let session = self.session.as_mut().expect("a trace starts with Begin");
                return runtime.block_on(session.publish_nested(&nested));
            }
            kind => panic!("unknown event of the model: {kind}"),
        };
        let runtime = &self.runtime;
        let session = self.session.as_mut().expect("a trace starts with Begin");
        runtime.block_on(session.publish(&event));
    }

    /// The adapter takes the approval request for the nested call with the
    /// id `k` in the model. `waits`: the run still waits for this answer.
    fn ask(&mut self, k: usize, parent: usize, waits: bool) {
        let session = self.session();
        let wait = session.approvals.ask()(ApprovalRequest {
            tool_call_id: nested_id(parent, k),
            tool_name: "read".into(),
            arguments: arguments(k),
            parent: Some(CALLS[parent].into()),
        });
        let request = session
            .approval_events
            .try_recv()
            .expect("the approval request");
        if waits {
            self.waits.insert(k, wait);
        } else {
            // The run ended the call before the adapter took the request.
            // The runtime dropped the wait.
            drop(wait);
        }
        let runtime = &self.runtime;
        let session = self.session.as_mut().expect("a trace starts with Begin");
        runtime.block_on(session.permission(request));
    }

    /// The client answers the question about the nested call in slot `k`.
    fn answer(&mut self, k: usize, allow: bool) {
        let k = k + self.shift;
        let id = self.asked.remove(&k).expect("the adapter asked the client");
        let option = if allow { "allow" } else { "deny" };
        let frame = json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"selected","optionId":option}}});
        let runtime = &self.runtime;
        let session = self.session.as_mut().expect("a trace starts with Begin");
        assert!(runtime
            .block_on(session.decode(&frame.to_string()))
            .is_none());
        // The answer reaches the wait of the run.
        let wait = self.waits.remove(&k).expect("the run waits");
        let got = wait.now_or_never().expect("the wait has its answer");
        assert_eq!(got == ApprovalAnswer::Allow, allow, "{got:?}");
    }

    /// Read each new message of the adapter.
    fn read(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let frames: Vec<Value> = serde_json::Deserializer::from_slice(&session.out)
            .into_iter()
            .collect::<std::result::Result<_, _>>()
            .expect("the adapter writes JSON");
        session.out.clear();
        for frame in frames {
            let update = &frame["params"]["update"];
            let sent = match (frame["method"].as_str(), update["sessionUpdate"].as_str()) {
                (Some("session/update"), Some("tool_call")) => {
                    Sent::new("call", &update["toolCallId"], "")
                }
                (Some("session/update"), Some("tool_call_update")) => {
                    // A final update with the text of an unknown result is
                    // the status "unknown" of the model.
                    let text = &update["content"][0]["content"]["text"];
                    let status = if update["status"] == "in_progress" {
                        "in_progress"
                    } else if text == sawyer_agent::composition::UNKNOWN_RESULT {
                        "unknown"
                    } else {
                        "final"
                    };
                    Sent::new("update", &update["toolCallId"], status)
                }
                (Some("session/request_permission"), _) => {
                    let sent = Sent::new("ask", &frame["params"]["toolCall"]["toolCallId"], "");
                    self.asked.insert(sent.id, frame["id"].clone());
                    sent
                }
                // The model has no host event, and no text for a call with
                // an unknown result.
                (Some("_dev.sawyer/event"), _)
                | (Some("session/update"), Some("agent_message_chunk")) => continue,
                // The answer to the prompt.
                (None, _) if frame.get("result").is_some() => Sent::plain("response"),
                _ => panic!("a message that the model does not have: {frame}"),
            };
            self.out.push(sent);
        }
    }
}

/// The messages of the adapter in the model: the field `out` of `d`.
#[derive(Debug, PartialEq, Deserialize)]
struct Observation {
    out: Vec<Sent>,
}

impl State<Replay> for Observation {
    fn from_driver(d: &Replay) -> Result<Self> {
        Ok(Self { out: d.out.clone() })
    }
}

impl Driver for Replay {
    type State = Observation;

    fn config() -> Config {
        Config {
            state: &[DISPLAY],
            nondet: &["code_mode_trace_host::code_mode_trace_protocol::taken"],
        }
    }

    fn step(&mut self, step: &Step) -> Result {
        let pick = |name: &str| step.nondet_picks.get(name).expect("a pick").clone();
        let p = usize::deserialize(pick("p"))?;
        let k = usize::deserialize(pick("k"))?;
        let flag = bool::deserialize(pick("flag"))?;
        let kind = String::deserialize(pick("kind"))?;
        let state = String::deserialize(pick("state"))?;
        match step.action_taken.as_str() {
            "Begin" => self.begin(),
            "Take" => self.take(&kind, k, p, &state),
            "Ask" => self.ask(k, p, flag),
            "Answer" => self.answer(k, flag),
            // The adapter at a cancel request: it denies each question that
            // waits, and each later one.
            "Cancel" => self.session().cancel_callbacks(),
            "Respond" => self.respond(),
            "Round" => self.round(),
            "Prompt" => self.prompt(),
            // A step of the run, of a script, or of a tool. The adapter gets
            // its effect as an event or as an approval request.
            "Auto" | "Quiet" | "Hold" | "Idle" | "Call" | "Finish" | "Tick" | "Late"
            | "Proceed" | "Opens" | "WriteEnd" | "DirectEnd" | "Steer" => {}
            action => panic!("unknown trace action: {action}"),
        }
        self.read();
        Ok(())
    }
}

/// The state variable of the display model in the trace module.
const DISPLAY: &str = "code_mode_trace_protocol::code_mode_display_protocol::d";

/// Combined driver that checks the real host run and the ACP adapter on one
/// `code_mode_trace_host` trace pass.
struct HostAndDisplay {
    calls: calls_trace::Replay<true>,
    display: Replay,
}

impl HostAndDisplay {
    fn new() -> Self {
        Self {
            calls: calls_trace::Replay::<true>::new(),
            display: Replay::new(),
        }
    }
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(from = "calls_trace::SpecWith<Vec<Sent>>")]
struct HostAndDisplayObservation {
    calls: calls_trace::Observation,
    display: Observation,
}

impl From<calls_trace::SpecWith<Vec<Sent>>> for HostAndDisplayObservation {
    fn from(spec: calls_trace::SpecWith<Vec<Sent>>) -> Self {
        let (calls, out) = spec.into_parts();
        Self {
            calls,
            display: Observation { out },
        }
    }
}

impl State<HostAndDisplay> for HostAndDisplayObservation {
    fn from_driver(d: &HostAndDisplay) -> Result<Self> {
        Ok(Self {
            calls: calls_trace::Observation::from_driver(&d.calls)?,
            display: Observation::from_driver(&d.display)?,
        })
    }
}

impl Driver for HostAndDisplay {
    type State = HostAndDisplayObservation;

    fn config() -> Config {
        Config {
            state: &[],
            nondet: &["code_mode_trace_host::code_mode_trace_protocol::taken"],
        }
    }

    fn step(&mut self, step: &Step) -> Result {
        self.calls.step(step)?;
        self.display.step(step)?;
        Ok(())
    }
}

sawyer_agent::code_mode_trace_tests!(
    quint_code_mode_display_acp,
    "code_mode_trace_host",
    HostAndDisplay::new
);

/// The messages of the adapter after the events that a test gave it.
fn messages(replay: &mut Replay) -> Vec<Sent> {
    replay.read();
    std::mem::take(&mut replay.out)
}

fn call(id: &str) -> Sent {
    Sent::new("call", &json!(id), "")
}

fn closes(id: &str) -> Sent {
    Sent::new("update", &json!(id), "final")
}

/// The final update of a call with an unknown result.
fn closes_unknown(id: &str) -> Sent {
    Sent::new("update", &json!(id), "unknown")
}

// `promptAnnounceTest` of the model: a call of a later round has the id of a
// call that ended. The adapter announces it again, before its nested call.
#[test]
fn a_later_call_with_the_same_id_gets_a_tool_call_of_its_own() {
    let mut replay = Replay::new();
    replay.begin();
    replay.take("start", 0, 0, "");
    replay.take("end", 0, 0, "done");
    replay.round();
    replay.take("start", 0, 0, "");
    replay.take("nested", SLOTS, 0, "done");
    replay.take("end", 0, 0, "done");
    replay.respond();
    let nested = nested_id(0, SLOTS);
    assert_eq!(
        messages(&mut replay),
        [
            call("tc1"),
            closes("tc1"),
            call("tc1"),
            call(&nested),
            closes(&nested),
            closes("tc1"),
            Sent::plain("response"),
        ]
    );
}

// A call with an unknown result has no end event. The adapter closes it at
// the end of the turn, after the last state of its nested call. Each of the
// two final updates has the text of an unknown result: `unknownTest` of the
// model, and the rule `UnknownIsTold`.
#[test]
fn a_call_with_an_unknown_result_gets_its_final_update_before_the_answer() {
    let mut replay = Replay::new();
    replay.begin();
    replay.take("start", 0, 0, "");
    replay.take("nested", 0, 0, "running");
    replay.take("recovery", 0, 0, "");
    replay.take("nested", 0, 0, "unknown");
    replay.respond();
    let nested = nested_id(0, 0);
    assert_eq!(
        messages(&mut replay),
        [
            call("tc1"),
            call(&nested),
            Sent::new("update", &json!(nested), "in_progress"),
            closes_unknown(&nested),
            closes_unknown("tc1"),
            Sent::plain("response"),
        ]
    );
}

// The text of an unknown result is for a call with a recovery event only.
// A call that the end of the turn closes with no such event did not get a
// result for a different cause. A later call with the id of a call with an
// unknown result is a different call.
#[test]
fn only_a_call_with_a_recovery_event_gets_the_text_of_an_unknown_result() {
    let mut replay = Replay::new();
    replay.begin();
    replay.take("start", 0, 0, "");
    replay.take("start", 1, 0, "");
    replay.take("recovery", 1, 0, "");
    replay.respond();
    assert_eq!(
        messages(&mut replay),
        [
            call("tc1"),
            call("tc2"),
            closes_unknown("tc2"),
            closes("tc1"),
            Sent::plain("response"),
        ]
    );
    // The next turn: the call `tc2` has no recovery event.
    replay.prompt();
    replay.take("start", 1, 0, "");
    replay.respond();
    assert_eq!(
        messages(&mut replay),
        [
            Sent::plain("prompt"),
            call("tc2"),
            closes("tc2"),
            Sent::plain("response"),
        ]
    );
}

// The wire form of the final update of a call with an unknown result: the
// status is `failed`, and the content is the shared text.
#[test]
fn the_final_update_of_an_unknown_result_has_the_status_failed_and_the_shared_text() {
    let mut replay = Replay::new();
    replay.begin();
    replay.take("start", 0, 0, "");
    replay.take("nested", 0, 0, "unknown");
    replay.take("recovery", 0, 0, "");
    replay.respond();
    let session = replay.session.as_ref().expect("a session");
    let frames: Vec<Value> = serde_json::Deserializer::from_slice(&session.out)
        .into_iter()
        .collect::<std::result::Result<_, _>>()
        .expect("the adapter writes JSON");
    let updates: Vec<&Value> = frames
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["sessionUpdate"] == "tool_call_update")
        .collect();
    let ids: Vec<&Value> = updates.iter().map(|update| &update["toolCallId"]).collect();
    assert_eq!(ids, [&json!(nested_id(0, 0)), &json!("tc1")]);
    for update in updates {
        assert_eq!(update["status"], "failed", "{update}");
        assert_eq!(
            update["content"],
            json!([{"type": "content", "content": {
                "type": "text",
                "text": sawyer_agent::composition::UNKNOWN_RESULT
            }}]),
            "{update}"
        );
    }
}

// The run stops while calls are open. The adapter closes the last call that
// the client got first, so a nested call closes before its parent call.
#[test]
fn the_end_of_a_turn_closes_the_open_calls_from_the_last_one() {
    let mut replay = Replay::new();
    replay.begin();
    replay.take("start", 0, 0, "");
    replay.take("start", 1, 0, "");
    replay.take("nested", 0, 0, "pending");
    replay.take("nested", 1, 1, "pending");
    replay.respond();
    let (first, second) = (nested_id(0, 0), nested_id(1, 1));
    assert_eq!(
        messages(&mut replay),
        [
            call("tc1"),
            call("tc2"),
            call(&first),
            call(&second),
            closes(&second),
            closes(&first),
            closes("tc2"),
            closes("tc1"),
            Sent::plain("response"),
        ]
    );
}
