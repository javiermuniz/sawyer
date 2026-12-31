//! Replay `specs/agent-runtime/async_ask.qnt` traces against the real `App` and `AskBroker`.
//!
//! Each trace opens real `AskUserTool` calls, forwards `AskEvent` updates into
//! `App`, toggles turns and modals, answers or dismisses active asks, cancels
//! pending asks, and checks the projected UI and tool outcomes against the spec.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use futures::{future::BoxFuture, FutureExt};
use quint_connect::{quint_run, Config, Driver, Result, State, Step};
use sawyer_ai::{Api, Model, ModelCost, Provider};
use sawyer_runtime_interfaces::AbortSignal;
use sawyer_tools::ask_user::{AskAnswer, AskBroker, AskEvent, AskOutcome, AskUserTool};
use sawyer_tools::{AgentTool, AgentToolResult, NativeEnv, ToolError};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;

use super::app::{App, AppInit, Mode};
use super::held::HeldDialog;

#[derive(Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AskUiView {
    streaming: bool,
    modal: String,
    active_ask: i64,
    queued: Vec<i64>,
    pending: BTreeSet<i64>,
    answered: BTreeSet<i64>,
    dismissed: BTreeSet<i64>,
    cancelled: BTreeSet<i64>,
    next_id: i64,
}

struct InFlightAsk {
    signal: AbortSignal,
    future: BoxFuture<'static, std::result::Result<AgentToolResult, ToolError>>,
}

struct AskDriver {
    app: App,
    events: UnboundedReceiver<AskEvent>,
    tool: Arc<AskUserTool>,
    in_flight: BTreeMap<i64, InFlightAsk>,
    answered: BTreeSet<i64>,
    dismissed: BTreeSet<i64>,
    cancelled: BTreeSet<i64>,
    next_id: i64,
    held_seq: u64,
    _dir: tempfile::TempDir,
}

fn test_model() -> Model {
    Model {
        id: "test-model".to_string(),
        name: "test-model".to_string(),
        api: Api::from("sawyer"),
        provider: Provider::from("local"),
        base_url: String::new(),
        reasoning: false,
        thinking_level_map: None,
        input: Vec::new(),
        cost: ModelCost::default(),
        context_window: 8192,
        max_tokens: 4096,
        headers: None,
        compat: None,
    }
}

fn parse_ask_id(id: &str) -> i64 {
    id.strip_prefix("ask-")
        .and_then(|rest| rest.parse::<i64>().ok())
        .expect("ask call id format")
}

impl Default for AskDriver {
    fn default() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let broker = Arc::new(AskBroker::new());
        broker.attach();
        let events = broker.subscribe();
        let tool = Arc::new(AskUserTool::local(
            broker.clone(),
            Arc::new(NativeEnv::new(dir.path())),
        ));
        let model = test_model();
        let mut app = App::new(AppInit {
            models: vec![model.clone()],
            model,
            thinking: None,
            source_label: "test".to_string(),
            git_branch: None,
            cwd: ".".to_string(),
            cwd_path: PathBuf::from(dir.path()),
            session_name: None,
            initial_messages: &[],
            skills: &[],
            enable_skill_commands: false,
        });
        app.ask_broker = Some(broker);
        Self {
            app,
            events,
            tool,
            in_flight: BTreeMap::new(),
            answered: BTreeSet::new(),
            dismissed: BTreeSet::new(),
            cancelled: BTreeSet::new(),
            next_id: 1,
            held_seq: 0,
            _dir: dir,
        }
    }
}

impl AskDriver {
    fn drain_events_and_poll(&mut self) {
        for _ in 0..4 {
            let mut finished = Vec::new();
            for (&id, entry) in &mut self.in_flight {
                if let Some(res) = entry.future.as_mut().now_or_never() {
                    finished.push((id, res));
                }
            }
            for (id, res) in finished {
                self.in_flight.remove(&id);
                match res {
                    Ok(output) => {
                        if output.details.get("cancelled").and_then(Value::as_bool) == Some(true) {
                            self.dismissed.insert(id);
                        } else {
                            self.answered.insert(id);
                        }
                    }
                    Err(_) => {
                        self.cancelled.insert(id);
                    }
                }
            }
            let mut saw_event = false;
            while let Ok(ev) = self.events.try_recv() {
                saw_event = true;
                match ev {
                    AskEvent::Opened {
                        id,
                        resolved,
                        raw_args,
                        ..
                    } => {
                        self.app.on_ask_opened(id, resolved, raw_args);
                    }
                    AskEvent::Cancelled { id } => {
                        self.app.on_ask_cancelled(&id);
                    }
                }
            }
            if !saw_event {
                break;
            }
        }
    }
}

impl State<AskDriver> for AskUiView {
    fn from_driver(driver: &AskDriver) -> Result<Self> {
        let (modal, active_ask) = match &driver.app.mode {
            Mode::Normal => ("normal".to_string(), 0),
            Mode::Ask(state) => ("ask".to_string(), parse_ask_id(&state.tool_call_id)),
            Mode::Held(_) => ("held".to_string(), 0),
            _ => panic!("unexpected mode in ask_trace"),
        };
        let queued = driver
            .app
            .pending_asks
            .iter()
            .map(|state| parse_ask_id(&state.tool_call_id))
            .collect();
        let pending = driver.in_flight.keys().copied().collect();
        Ok(Self {
            streaming: driver.app.is_streaming(),
            modal,
            active_ask,
            queued,
            pending,
            answered: driver.answered.clone(),
            dismissed: driver.dismissed.clone(),
            cancelled: driver.cancelled.clone(),
            next_id: driver.next_id,
        })
    }
}

impl Driver for AskDriver {
    type State = AskUiView;

    fn config() -> Config {
        Config {
            state: &["async_ask_fixed::async_ask_protocol::k"],
            nondet: &[],
        }
    }

    fn step(&mut self, step: &Step) -> Result {
        match step.action_taken.as_str() {
            "init" => {
                *self = Self::default();
            }
            "StartTurn" => {
                self.app.start_turn();
            }
            "EndTurn" => {
                self.app.end_turn();
            }
            "OpenAsk" => {
                let id = self.next_id;
                self.next_id += 1;
                let call_id = format!("ask-{id}");
                let signal = AbortSignal::new();
                let args = json!({
                    "questions": [{
                        "id": "choice",
                        "kind": "text",
                        "prompt": format!("Question {id}?")
                    }]
                });
                let tool = Arc::clone(&self.tool);
                let sig = signal.clone();
                let mut future =
                    async move { tool.execute(&call_id, args, Some(sig), None).await }.boxed();
                assert!(
                    future.as_mut().now_or_never().is_none(),
                    "ask_user must suspend until resolved or cancelled"
                );
                self.in_flight.insert(id, InFlightAsk { signal, future });
                self.drain_events_and_poll();
            }
            "AnswerActive" => {
                let answered =
                    self.app
                        .answer_ask_external(AskOutcome::Answered(vec![AskAnswer {
                            id: "choice".to_string(),
                            value: Value::String("yes".to_string()),
                            label: Some("yes".to_string()),
                            freeform: None,
                        }]));
                assert!(answered, "AnswerActive must resolve an open ask");
                self.drain_events_and_poll();
            }
            "DismissActive" => {
                let dismissed = self.app.answer_ask_external(AskOutcome::Dismissed);
                assert!(dismissed, "DismissActive must dismiss an open ask");
                self.drain_events_and_poll();
            }
            "CancelAsk" => {
                let cancel_id = i64::deserialize(
                    step.nondet_picks
                        .get("cancel_id")
                        .expect("cancel_id nondet pick")
                        .clone(),
                )?;
                let entry = self
                    .in_flight
                    .get(&cancel_id)
                    .expect("pending ask to cancel");
                entry.signal.abort();
                self.drain_events_and_poll();
            }
            "OpenHeld" => {
                self.held_seq += 1;
                self.app.open_held_dialog(HeldDialog::empty(self.held_seq));
            }
            "CloseHeld" => {
                // Alternate between key dismissal (Esc) and direct close to cover both paths.
                if self.held_seq % 2 == 1 {
                    let esc = ratatui::crossterm::event::KeyEvent::new(
                        ratatui::crossterm::event::KeyCode::Esc,
                        ratatui::crossterm::event::KeyModifiers::NONE,
                    );
                    let _ = self.app.on_key(esc);
                } else {
                    self.app.close_held();
                }
            }
            "ClearAsks" => {
                self.app.clear_asks();
                self.drain_events_and_poll();
            }
            action => panic!("unknown async_ask action: {action}"),
        }
        Ok(())
    }
}

#[quint_run(
    spec = "../../specs/agent-runtime/async_ask.qnt",
    main = "async_ask_fixed",
    max_samples = 128,
    max_steps = 25
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_async_ask() -> impl Driver {
    AskDriver::default()
}
