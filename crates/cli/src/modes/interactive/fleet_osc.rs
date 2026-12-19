//! OSC 5523 side-channel: sawyer → Lattis GUI live sub-agent narrative (name,
//! task description, status, turns/tools, current activity), feeding the
//! Context tab's Fleet section.
//!
//! Host telemetry `SessionContext` rows carry token and cost numbers, but they
//! know nothing about a sub-agent until its first `/v1/messages` request lands.
//! A queued sub-agent is invisible there, and a running one has no name or turn
//! count. This channel carries the live narrative that sawyer computes for its
//! TUI widget (`SubagentRecord` and `AgentActivity`). It uses a private OSC
//! sequence beside `ask.rs` OSC 5522 so the two verbs never collide on the wire.
//! A real terminal strips private OSC sequences. Sawyer talks to the host API
//! only for `/v1/*`. This side-channel is only for the embedding GUI.

use serde::Serialize;

use sawyer_subagents::{SubagentRecord, SubagentStatus};

use super::app::SubagentView;

/// `ESC ] 5523 ;` — a private OSC number distinct from `ask.rs`'s 5522, so the
/// two verbs can never collide.
pub const OSC_FLEET_PREFIX: &[u8] = b"\x1b]5523;fleet;";
/// String Terminator (`ESC \`), matching `ask.rs::OSC_ST`.
pub const OSC_ST: &[u8] = b"\x1b\\";

/// Collapse each sub-agent status to `queued`, `running`, or `done`.
fn status_word(status: SubagentStatus) -> &'static str {
    match status {
        SubagentStatus::Queued => "queued",
        SubagentStatus::Running => "running",
        SubagentStatus::Completed
        | SubagentStatus::Steered
        | SubagentStatus::Aborted
        | SubagentStatus::Stopped
        | SubagentStatus::Error => "done",
    }
}

/// JSON payload for one OSC 5523 fleet snapshot.
#[derive(Serialize)]
struct FleetOscPayload<'a> {
    id: &'a str,
    agent_type: &'a str,
    display_name: &'a str,
    description: &'a str,
    status: &'static str,
    turns: u64,
    tool_uses: u64,
    current_activity: &'a str,
}

fn encode(payload: &FleetOscPayload<'_>) -> Vec<u8> {
    // A raw U+009C is the C1 ST, which closes the OSC early. JSON holds it
    // only inside a string, where `\u009c` is the same character.
    let json = serde_json::to_string(payload)
        .unwrap_or_default()
        .replace('\u{9c}', "\\u009c");
    let mut out = Vec::with_capacity(OSC_FLEET_PREFIX.len() + json.len() + OSC_ST.len());
    out.extend_from_slice(OSC_FLEET_PREFIX);
    out.extend_from_slice(json.as_bytes());
    out.extend_from_slice(OSC_ST);
    out
}

/// Encode one background sub-agent snapshot as an OSC 5523 sequence.
pub fn osc_fleet_bytes(record: &SubagentRecord) -> Vec<u8> {
    encode(&FleetOscPayload {
        id: &record.id,
        agent_type: &record.agent_type,
        display_name: &record.display_name,
        description: &record.description,
        status: status_word(record.status),
        turns: record.activity.turn_count as u64,
        tool_uses: record.activity.tool_uses as u64,
        current_activity: &record.activity.response_text,
    })
}

/// Encode one sub-agent UI view as an OSC 5523 sequence.
pub fn osc_fleet_bytes_from_view(view: &SubagentView) -> Vec<u8> {
    let current_activity = view.active_tools.join(", ");
    encode(&FleetOscPayload {
        id: &view.id,
        agent_type: &view.agent_type,
        display_name: &view.display_name,
        description: &view.description,
        status: status_word(view.status),
        turns: view.turns as u64,
        tool_uses: view.tool_uses as u64,
        current_activity: &current_activity,
    })
}

/// Write an already-encoded OSC sequence straight to stdout — invisible to a
/// real VT, stripped by the GUI's terminal layer. Shared by the background
/// (`process_event`) and foreground (`App::upsert_subagent`/`on_agent_event`)
/// emission points.
pub fn write_osc(bytes: &[u8]) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawyer_subagents::AgentInvocation;

    fn record(status: SubagentStatus) -> SubagentRecord {
        SubagentRecord::new(
            "sub-1".to_string(),
            "Explore".to_string(),
            "explore-auth".to_string(),
            "task".to_string(),
            status,
            AgentInvocation::default(),
            0,
        )
    }

    #[test]
    fn osc_round_trips_prefix_and_terminator() {
        let bytes = osc_fleet_bytes(&record(SubagentStatus::Running));
        assert!(bytes.starts_with(OSC_FLEET_PREFIX));
        assert!(bytes.ends_with(OSC_ST));
        // No raw ESC inside the JSON payload region (safe between marker and ST).
        let inner = &bytes[OSC_FLEET_PREFIX.len()..bytes.len() - OSC_ST.len()];
        assert!(!inner.contains(&0x1b));
    }

    #[test]
    fn payload_carries_the_expected_fields() {
        let mut r = record(SubagentStatus::Running);
        r.activity.turn_count = 3;
        r.activity.tool_uses = 5;
        r.activity.response_text = "grepping for session_id".to_string();
        let bytes = osc_fleet_bytes(&r);
        let inner = &bytes[OSC_FLEET_PREFIX.len()..bytes.len() - OSC_ST.len()];
        let v: serde_json::Value = serde_json::from_slice(inner).expect("valid JSON");
        assert_eq!(v["id"], "sub-1");
        assert_eq!(v["agent_type"], "Explore");
        assert_eq!(v["display_name"], "explore-auth");
        assert_eq!(v["description"], "task");
        assert_eq!(v["status"], "running");
        assert_eq!(v["turns"], 3);
        assert_eq!(v["tool_uses"], 5);
        assert_eq!(v["current_activity"], "grepping for session_id");
    }

    #[test]
    fn osc_from_view_carries_expected_fields_including_foreground_activity() {
        // The path a *foreground* sub-agent's progress actually takes
        // (`App::upsert_subagent` from `SubagentView::from_details`) — it
        // never touches a `SubagentRecord` at all, hence a separate encoder.
        let view = SubagentView {
            id: "sub-2".to_string(),
            agent_type: "Explore".to_string(),
            display_name: "Explore".to_string(),
            description: "grep ACTIVITY_TTL_SECS usage".to_string(),
            status: SubagentStatus::Running,
            turns: 2,
            max_turns: None,
            tool_uses: 3,
            tokens: 500,
            active_tools: vec!["grep".to_string(), "read".to_string()],
            started_at: std::time::Instant::now(),
        };
        let bytes = osc_fleet_bytes_from_view(&view);
        assert!(bytes.starts_with(OSC_FLEET_PREFIX));
        assert!(bytes.ends_with(OSC_ST));
        let inner = &bytes[OSC_FLEET_PREFIX.len()..bytes.len() - OSC_ST.len()];
        let v: serde_json::Value = serde_json::from_slice(inner).expect("valid JSON");
        assert_eq!(v["id"], "sub-2");
        assert_eq!(v["description"], "grep ACTIVITY_TTL_SECS usage");
        assert_eq!(v["status"], "running");
        assert_eq!(v["turns"], 2);
        assert_eq!(v["tool_uses"], 3);
        // No free-text activity field on `SubagentView` — the in-flight tool
        // names stand in for it.
        assert_eq!(v["current_activity"], "grep, read");
    }

    #[test]
    fn status_collapses_terminal_states_to_done() {
        for status in [
            SubagentStatus::Completed,
            SubagentStatus::Steered,
            SubagentStatus::Aborted,
            SubagentStatus::Stopped,
            SubagentStatus::Error,
        ] {
            assert_eq!(status_word(status), "done");
        }
        assert_eq!(status_word(SubagentStatus::Queued), "queued");
        assert_eq!(status_word(SubagentStatus::Running), "running");
    }
}
