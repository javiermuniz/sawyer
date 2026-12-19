//! Formats a [`SubagentRecord`] into an [`AgentToolResult`] for live progress
//! (`ToolExecutionUpdate`) and final results. `content` holds text for the
//! parent model, and `details` holds structured JSON for the TUI renderer.

use sawyer_agent::AgentToolResult;
use serde::{Deserialize, Serialize};

use crate::record::{SubagentRecord, SubagentStatus};

/// Discriminator tag for sub-agent progress and completion `details` payloads.
pub const SUBAGENT_DETAILS_KIND: &str = "subagent";

/// Structured `details` payload emitted on sub-agent progress and completion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentProgressDetails {
    pub kind: String,
    pub id: String,
    #[serde(rename = "type", default)]
    pub agent_type: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    pub status: SubagentStatus,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub turns: usize,
    #[serde(default)]
    pub max_turns: Option<usize>,
    #[serde(default)]
    pub tool_uses: usize,
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub active_tools: Vec<String>,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub session_path: Option<String>,
}

impl SubagentProgressDetails {
    /// Build structured details from a sub-agent record snapshot.
    pub fn from_record(r: &SubagentRecord) -> Self {
        let a = &r.activity;
        let duration_ms = r
            .completed_at
            .map(|c| (c - r.started_at).max(0))
            .unwrap_or(0);
        Self {
            kind: SUBAGENT_DETAILS_KIND.to_string(),
            id: r.id.clone(),
            agent_type: r.agent_type.clone(),
            display_name: r.display_name.clone(),
            description: r.description.clone(),
            status: r.status,
            truncated: r.truncated,
            turns: a.turn_count,
            max_turns: a.max_turns,
            tool_uses: a.tool_uses,
            tokens: a.usage.total(),
            active_tools: a.active_tools.clone(),
            duration_ms,
            session_path: r.session_path.clone(),
        }
    }

    /// Deserialize a `details` JSON value if it carries `kind == "subagent"`.
    pub fn from_value(value: &serde_json::Value) -> Option<Self> {
        let parsed = Self::deserialize(value).ok()?;
        (parsed.kind == SUBAGENT_DETAILS_KIND).then_some(parsed)
    }
}

/// Prefixed to a partial answer whose last turn stopped at the output-token cap,
/// so the parent does not read a cut-off answer as a complete one.
const TRUNCATED_PARTIAL: &str = include_str!("../prompts/truncated-partial.md");

/// A live-progress partial (sent on each meaningful state change).
pub fn progress_result(r: &SubagentRecord) -> AgentToolResult {
    let mut res = AgentToolResult::text(status_line(r));
    res.details = details(r);
    res
}

/// The terminal result: the child's answer in `content` (so the parent model
/// reads it), with structured stats in `details`.
pub fn final_result(r: &SubagentRecord) -> AgentToolResult {
    let content = match r.status {
        SubagentStatus::Error => format!(
            "Agent failed: {}",
            r.error
                .clone()
                .unwrap_or_else(|| "unknown error".to_string())
        ),
        _ => {
            let body = r.result.clone().unwrap_or_else(|| "No output.".to_string());
            // Both notes can apply — a run can wrap up at the turn limit and
            // still have its final answer cut off at the token cap.
            let notes: Vec<&str> = status_note(r.status)
                .into_iter()
                .chain(r.truncated.then_some(TRUNCATED_PARTIAL.trim()))
                .collect();
            if notes.is_empty() {
                body
            } else {
                format!("{}\n\n{body}", notes.join(" "))
            }
        }
    };
    let mut res = AgentToolResult::text(content);
    res.details = details(r);
    res
}

/// One-line live status, e.g. `Explore · ↻3≤30 · 2 tools · 12.4k tok`.
fn status_line(r: &SubagentRecord) -> String {
    let a = &r.activity;
    let turns = match a.max_turns {
        Some(m) => format!("↻{}≤{m}", a.turn_count),
        None => format!("↻{}", a.turn_count),
    };
    let activity = if a.active_tools.is_empty() {
        String::new()
    } else {
        format!(" · {}", a.active_tools.join(", "))
    };
    format!(
        "{} · {turns} · {} tool{} · {} tok{activity}",
        r.display_name,
        a.tool_uses,
        if a.tool_uses == 1 { "" } else { "s" },
        a.usage.total(),
    )
}

/// Structured payload for the widget and notification renderer.
fn details(r: &SubagentRecord) -> serde_json::Value {
    serde_json::to_value(SubagentProgressDetails::from_record(r)).unwrap_or(serde_json::Value::Null)
}

/// A short prefix for non-plain terminal states, prepended to the result body.
fn status_note(status: SubagentStatus) -> Option<&'static str> {
    match status {
        SubagentStatus::Steered => Some("(wrapped up at the turn limit)"),
        SubagentStatus::Aborted => Some("(aborted: max turns exceeded)"),
        SubagentStatus::Stopped => Some("(stopped)"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{AgentInvocation, SubagentRecord};

    fn rec(status: SubagentStatus, result: Option<&str>) -> SubagentRecord {
        let mut r = SubagentRecord::new(
            "abc".into(),
            "Explore".into(),
            "Explore".into(),
            "find x".into(),
            status,
            AgentInvocation::default(),
            0,
        );
        r.result = result.map(str::to_string);
        r.activity.turn_count = 3;
        r.activity.tool_uses = 2;
        r
    }

    #[test]
    fn final_result_puts_answer_in_content() {
        let res = final_result(&rec(SubagentStatus::Completed, Some("here it is")));
        let text = match &res.content[0] {
            sawyer_ai::InputContent::Text(t) => t.text.clone(),
            _ => String::new(),
        };
        assert_eq!(text, "here it is");
        assert_eq!(res.details["kind"], "subagent");
        assert_eq!(res.details["status"], "completed");
        assert_eq!(res.details["turns"], 3);
    }

    #[test]
    fn steered_and_error_carry_notes() {
        let steered = final_result(&rec(SubagentStatus::Steered, Some("partial")));
        let t = match &steered.content[0] {
            sawyer_ai::InputContent::Text(t) => t.text.clone(),
            _ => String::new(),
        };
        assert!(t.starts_with("(wrapped up at the turn limit)"));
        assert!(t.contains("partial"));

        let mut errrec = rec(SubagentStatus::Error, None);
        errrec.error = Some("boom".into());
        let err = final_result(&errrec);
        let t = match &err.content[0] {
            sawyer_ai::InputContent::Text(t) => t.text.clone(),
            _ => String::new(),
        };
        assert_eq!(t, "Agent failed: boom");
    }

    /// A truncated answer must not reach the parent looking whole.
    #[test]
    fn truncated_partial_answer_is_flagged_to_the_parent() {
        let mut r = rec(SubagentStatus::Completed, Some("half an ans"));
        r.truncated = true;
        let res = final_result(&r);
        let t = match &res.content[0] {
            sawyer_ai::InputContent::Text(t) => t.text.clone(),
            _ => String::new(),
        };
        assert!(t.starts_with("(cut short:"), "{t}");
        assert!(t.contains("half an ans"));
        assert_eq!(res.details["truncated"], true);
    }

    /// A run can both wrap up at the turn limit and get cut off at the token
    /// cap; the parent needs to be told about each.
    #[test]
    fn steered_and_truncated_notes_combine() {
        let mut r = rec(SubagentStatus::Steered, Some("partial"));
        r.truncated = true;
        let res = final_result(&r);
        let t = match &res.content[0] {
            sawyer_ai::InputContent::Text(t) => t.text.clone(),
            _ => String::new(),
        };
        assert!(t.contains("(wrapped up at the turn limit)"), "{t}");
        assert!(t.contains("(cut short:"), "{t}");
        assert!(t.contains("partial"));
    }

    #[test]
    fn progress_line_is_human_readable() {
        let line = status_line(&rec(SubagentStatus::Running, None));
        assert!(line.contains("Explore"));
        assert!(line.contains("↻3"));
        assert!(line.contains("2 tools"));
    }
}
