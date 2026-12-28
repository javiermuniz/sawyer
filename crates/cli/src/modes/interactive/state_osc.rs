//! OSC 5524 side-channel for interactive turn lifecycle state.
//!
//! Sawyer emits compact private OSC sequences to stdout when readiness changes
//! between `idle`, `busy`, and `blocked`. Real terminals ignore unknown private
//! OSC sequences. Embedding hosts parse and strip them from the PTY stream.

use serde::Serialize;

use super::app::{App, Mode};
use super::fleet_osc;

/// Private OSC 5524 prefix, distinct from `ask.rs` (5522) and `fleet_osc.rs` (5523).
pub const OSC_STATE_PREFIX: &[u8] = b"\x1b]5524;state;";
/// String Terminator (`ESC \`), matching `ask.rs` and `fleet_osc.rs`.
pub const OSC_ST: &[u8] = b"\x1b\\";

/// Main-session readiness state reported to the embedding host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadinessState {
    Idle,
    Busy,
    Blocked,
}

impl ReadinessState {
    /// Return the wire keyword for this state.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Busy => "busy",
            Self::Blocked => "blocked",
        }
    }
}

/// Compute the current readiness state from interactive reducer state.
pub fn readiness_for_app(app: &App) -> ReadinessState {
    if !app.mode.is_normal() {
        ReadinessState::Blocked
    } else if app.is_streaming() || app.is_compacting() {
        ReadinessState::Busy
    } else {
        ReadinessState::Idle
    }
}

/// Return a short modal tag when `mode` is not [`Mode::Normal`].
pub fn modal_name(mode: &Mode) -> Option<&'static str> {
    match mode {
        Mode::Normal => None,
        Mode::Ask(_) => Some("ask"),
        Mode::PlanGate(_) => Some("plan_gate"),
        Mode::ModelPicker => Some("model_picker"),
        Mode::ProtocolPicker(_) => Some("protocol_picker"),
        Mode::Held(_) => Some("held"),
        Mode::Ledger => Some("ledger"),
        Mode::Tasks => Some("tasks"),
    }
}

/// JSON payload for one OSC 5524 readiness update.
#[derive(Serialize)]
struct StateOscPayload<'a> {
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    modal: Option<&'a str>,
}

fn encode(payload: &StateOscPayload<'_>) -> Vec<u8> {
    // Raw U+009C is the C1 ST terminator and would close the OSC early.
    let json = serde_json::to_string(payload)
        .unwrap_or_default()
        .replace('\u{9c}', "\\u009c");
    let mut out = Vec::with_capacity(OSC_STATE_PREFIX.len() + json.len() + OSC_ST.len());
    out.extend_from_slice(OSC_STATE_PREFIX);
    out.extend_from_slice(json.as_bytes());
    out.extend_from_slice(OSC_ST);
    out
}

/// Encode a readiness state as an OSC 5524 sequence.
#[cfg(test)]
pub fn osc_state_bytes(state: ReadinessState) -> Vec<u8> {
    osc_state_bytes_with_modal(state, None)
}

/// Encode a readiness state with an optional modal label as an OSC 5524 sequence.
pub fn osc_state_bytes_with_modal(state: ReadinessState, modal: Option<&str>) -> Vec<u8> {
    encode(&StateOscPayload {
        state: state.as_str(),
        modal,
    })
}

/// Track the last emitted readiness state and suppress duplicate transitions.
#[derive(Default)]
pub struct StateOscTracker {
    last: Option<ReadinessState>,
}

impl StateOscTracker {
    /// Return encoded OSC bytes when the readiness state changed.
    pub fn next_bytes(&mut self, app: &App) -> Option<Vec<u8>> {
        let state = readiness_for_app(app);
        if self.last == Some(state) {
            return None;
        }
        self.last = Some(state);
        let modal = matches!(state, ReadinessState::Blocked)
            .then(|| modal_name(&app.mode))
            .flatten();
        Some(osc_state_bytes_with_modal(state, modal))
    }

    /// Write an OSC 5524 sequence to stdout if the readiness state changed.
    pub fn sync(&mut self, app: &App) {
        if let Some(bytes) = self.next_bytes(app) {
            fleet_osc::write_osc(&bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modes::interactive::app::{AppInit, PendingPlan};
    use crate::modes::interactive::ask::AskState;
    use sawyer_ai::{Model, ModelCost};
    use sawyer_tools::ask_user::parse_questions;
    use std::path::PathBuf;

    fn test_model() -> Model {
        Model {
            id: "test-model".to_string(),
            name: "Test Model".to_string(),
            api: "anthropic-messages".to_string(),
            provider: "anthropic".to_string(),
            base_url: "https://example.invalid".to_string(),
            reasoning: false,
            input: vec![],
            cost: ModelCost::default(),
            context_window: 100_000,
            max_tokens: 4096,
            headers: None,
            compat: None,
            thinking_level_map: None,
        }
    }

    fn test_app() -> App {
        let model = test_model();
        App::new(AppInit {
            models: vec![model.clone()],
            model,
            thinking: None,
            cwd: "~/repo".to_string(),
            cwd_path: PathBuf::from("/tmp/repo"),
            source_label: "direct (local)".into(),
            git_branch: None,
            session_name: None,
            initial_messages: &[],
            skills: &[],
            enable_skill_commands: false,
        })
    }

    fn decode_payload(bytes: &[u8]) -> serde_json::Value {
        assert!(bytes.starts_with(OSC_STATE_PREFIX));
        assert!(bytes.ends_with(OSC_ST));
        let inner = &bytes[OSC_STATE_PREFIX.len()..bytes.len() - OSC_ST.len()];
        assert!(!inner.contains(&0x1b), "payload must not contain raw ESC");
        assert!(
            !std::str::from_utf8(inner).unwrap().contains('\u{9c}'),
            "payload must not contain raw C1 ST"
        );
        serde_json::from_slice(inner).expect("valid JSON payload")
    }

    #[test]
    fn encodes_idle_busy_and_blocked_sequences() {
        let idle = decode_payload(&osc_state_bytes(ReadinessState::Idle));
        assert_eq!(idle, serde_json::json!({ "state": "idle" }));

        let busy = decode_payload(&osc_state_bytes(ReadinessState::Busy));
        assert_eq!(busy, serde_json::json!({ "state": "busy" }));

        let blocked = decode_payload(&osc_state_bytes_with_modal(
            ReadinessState::Blocked,
            Some("ask"),
        ));
        assert_eq!(
            blocked,
            serde_json::json!({ "state": "blocked", "modal": "ask" })
        );
    }

    #[test]
    fn escapes_c1_st_in_payload() {
        let bytes = osc_state_bytes_with_modal(ReadinessState::Blocked, Some("modal\u{9c}bad"));
        let inner = &bytes[OSC_STATE_PREFIX.len()..bytes.len() - OSC_ST.len()];
        let raw = std::str::from_utf8(inner).expect("utf-8");
        assert!(!raw.contains('\u{9c}'));
        assert!(raw.contains("\\u009c"));
        let decoded = decode_payload(&bytes);
        assert_eq!(decoded["modal"], "modal\u{9c}bad");
    }

    #[test]
    fn tracker_emits_initial_idle_and_suppresses_duplicates() {
        let app = test_app();
        let mut tracker = StateOscTracker::default();

        let first = tracker.next_bytes(&app).expect("initial idle emitted");
        assert_eq!(decode_payload(&first)["state"], "idle");
        assert!(
            tracker.next_bytes(&app).is_none(),
            "duplicate idle is suppressed"
        );
    }

    #[test]
    fn tracker_reports_manual_compaction_without_a_turn() {
        let mut app = test_app();
        let mut tracker = StateOscTracker::default();
        app.start_manual_compaction();
        assert!(!app.is_streaming());
        assert_eq!(
            tracker.next_bytes(&app),
            Some(osc_state_bytes(ReadinessState::Busy))
        );
        assert!(tracker.next_bytes(&app).is_none());
        app.mode = Mode::Ledger;
        assert_eq!(readiness_for_app(&app), ReadinessState::Blocked);
        app.mode = Mode::Normal;
        app.end_manual_compaction();
        assert_eq!(
            tracker.next_bytes(&app),
            Some(osc_state_bytes(ReadinessState::Idle))
        );
    }

    #[test]
    fn tracker_follows_turn_start_end_and_modal_transitions() {
        let mut app = test_app();
        let mut tracker = StateOscTracker::default();

        // Startup ready -> idle.
        let b = tracker.next_bytes(&app).expect("idle");
        assert_eq!(decode_payload(&b)["state"], "idle");

        // Turn start -> busy.
        app.start_turn();
        let b = tracker.next_bytes(&app).expect("busy");
        assert_eq!(decode_payload(&b)["state"], "busy");
        assert!(tracker.next_bytes(&app).is_none());

        // Entering Ask mid-turn -> blocked.
        let ask_json = serde_json::json!({
            "questions": [{ "id": "q1", "prompt": "Proceed?", "kind": "confirm" }]
        });
        let parsed = parse_questions(&ask_json).expect("valid ask");
        app.mode = Mode::Ask(Box::new(AskState::from_args(
            "call-1".into(),
            parsed,
            ask_json,
        )));
        let b = tracker.next_bytes(&app).expect("blocked on ask");
        assert_eq!(
            decode_payload(&b),
            serde_json::json!({ "state": "blocked", "modal": "ask" })
        );

        // Exiting Ask while turn is still active -> re-emits busy.
        app.mode = Mode::Normal;
        let b = tracker.next_bytes(&app).expect("back to busy");
        assert_eq!(decode_payload(&b)["state"], "busy");

        // Turn ends into PlanGate -> blocked.
        app.end_turn();
        app.mode = Mode::PlanGate(PendingPlan {
            title: Some("Plan".into()),
            plan: "Step 1".into(),
            edited: false,
        });
        let b = tracker.next_bytes(&app).expect("blocked on plan gate");
        assert_eq!(
            decode_payload(&b),
            serde_json::json!({ "state": "blocked", "modal": "plan_gate" })
        );

        // Switching to another modal suppresses duplicate blocked emission.
        app.mode = Mode::ModelPicker;
        assert!(tracker.next_bytes(&app).is_none());
        app.mode = Mode::ProtocolPicker(Box::new(test_model()));
        assert!(tracker.next_bytes(&app).is_none());

        // Returning to normal when no turn runs -> idle.
        app.mode = Mode::Normal;
        let b = tracker.next_bytes(&app).expect("idle after modal");
        assert_eq!(decode_payload(&b)["state"], "idle");
    }

    #[test]
    fn tracker_emits_idle_on_resume_and_blocked_for_ledger_and_abort() {
        let model = test_model();
        let resumed_messages = vec![(
            sawyer_ai::Message::User(sawyer_ai::UserMessage {
                content: sawyer_ai::UserContent::Text("previous turn".into()),
                timestamp: 1,
            }),
            Vec::new(),
        )];
        let mut app = App::new(AppInit {
            models: vec![model.clone()],
            model,
            thinking: None,
            cwd: "~/repo".to_string(),
            cwd_path: PathBuf::from("/tmp/repo"),
            source_label: "direct (local)".into(),
            git_branch: None,
            session_name: Some("restored".into()),
            initial_messages: &resumed_messages,
            skills: &[],
            enable_skill_commands: false,
        });
        let mut tracker = StateOscTracker::default();

        // Resumed session emits idle immediately when prompt is ready.
        let b = tracker.next_bytes(&app).expect("resumed idle");
        assert_eq!(decode_payload(&b)["state"], "idle");

        // Opening Ledger modal emits blocked with modal tag.
        app.mode = Mode::Ledger;
        let b = tracker.next_bytes(&app).expect("ledger blocked");
        assert_eq!(
            decode_payload(&b),
            serde_json::json!({ "state": "blocked", "modal": "ledger" })
        );

        // Exiting Ledger returns to idle.
        app.mode = Mode::Normal;
        let b = tracker.next_bytes(&app).expect("idle after ledger");
        assert_eq!(decode_payload(&b)["state"], "idle");

        // Starting and aborting a turn transitions busy -> idle.
        app.start_turn();
        let b = tracker.next_bytes(&app).expect("busy on turn");
        assert_eq!(decode_payload(&b)["state"], "busy");
        app.turn_aborted = true;
        app.end_turn();
        let b = tracker.next_bytes(&app).expect("idle on abort");
        assert_eq!(decode_payload(&b)["state"], "idle");
    }
}
