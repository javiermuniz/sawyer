//! `present_plan` is the entry point for the interactive plan gate.
//!
//! Available only in plan mode (appended by [`crate::plan_mode_tools`]). The
//! model calls it when a plan is ready. The result sets `terminate` so the run
//! ends and the interactive UI opens the approval gate. [`parse_plan`] is
//! shared with the TUI reducer so both sides accept the same payload shape.

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{AgentTool, AgentToolResult, ToolError, ToolProgressSender};
use sawyer_runtime_interfaces::AbortSignal;

/// A presented plan, as authored by the model.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanArgs {
    /// Short (~6 word) label for the plan card header.
    #[serde(default)]
    pub title: Option<String>,
    /// The full plan, markdown.
    pub plan: String,
}

/// Parse a `present_plan` args payload. Shared by [`PresentPlanTool::execute`]
/// and the TUI reducer (which stashes the plan at `ToolExecutionStart`, *before*
/// the loop's schema validation runs) — one parser guarantees the gate and the
/// tool never disagree about what a valid call looks like. A whitespace-only
/// plan is rejected: an empty card would gate the session on nothing.
pub fn parse_plan(args: &Value) -> Result<PlanArgs, String> {
    let parsed = serde_json::from_value::<PlanArgs>(args.clone())
        .map_err(|e| format!("invalid present_plan arguments: {e}"))?;
    if parsed.plan.trim().is_empty() {
        return Err("invalid present_plan arguments: plan must not be empty".to_string());
    }
    Ok(parsed)
}

/// The `present_plan` tool. Stateless: validates the plan and terminates the
/// run so the user can decide at the gate.
pub struct PresentPlanTool;

#[async_trait]
impl AgentTool for PresentPlanTool {
    fn name(&self) -> &str {
        "present_plan"
    }

    fn behavior(&self) -> crate::ToolBehavior {
        crate::ToolBehavior::Sync
    }

    fn abort_by_drop(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Present your finished implementation plan to the user for review and \
         approval. `plan` is the full plan in markdown; `title` is a short \
         (~6 word) label. Call this tool ALONE — it must be the ONLY tool call \
         in your message, never batched with other calls — and only once the \
         plan is complete. The session pauses for the user's decision after \
         this call."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "Short (~6 word) label for the plan" },
                "plan": { "type": "string", "description": "The complete plan, in markdown" }
            },
            "required": ["plan"],
            "additionalProperties": false
        })
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        _signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        // Defensive: the loop already validated `args` against `parameters()`.
        let _ = parse_plan(&args).map_err(ToolError::new)?;
        Ok(AgentToolResult::text(
            "Plan presented to the user for review. The session is now paused \
             for their decision — do not continue.",
        )
        .terminating())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_plan_with_and_without_title() {
        let full = parse_plan(&json!({
            "title": "migrate transcript cache",
            "plan": "1. do the thing\n2. test it"
        }))
        .expect("valid plan parses");
        assert_eq!(full.title.as_deref(), Some("migrate transcript cache"));
        assert!(full.plan.contains("do the thing"));

        let untitled = parse_plan(&json!({ "plan": "just one step" })).expect("title optional");
        assert_eq!(untitled.title, None);
    }

    #[test]
    fn parse_rejects_bad_shapes() {
        // Missing plan entirely.
        assert!(parse_plan(&json!({ "title": "x" })).is_err());
        // Empty / whitespace-only plan.
        assert!(parse_plan(&json!({ "plan": "" })).is_err());
        assert!(parse_plan(&json!({ "plan": "  \n\t " })).is_err());
        // Unknown field.
        assert!(parse_plan(&json!({ "plan": "x", "steps": [] })).is_err());
        // Wrong types.
        assert!(parse_plan(&json!({ "plan": 42 })).is_err());
        assert!(parse_plan(&json!({ "plan": "x", "title": 1 })).is_err());
    }

    #[tokio::test]
    async fn execute_returns_terminating_confirmation() {
        let result = PresentPlanTool
            .execute("call-1", json!({ "plan": "1. ship it" }), None, None)
            .await
            .expect("valid args execute");
        assert!(result.terminate, "present_plan ends the run");
        let text = match &result.content[0] {
            sawyer_ai::InputContent::Text(t) => t.text.clone(),
            other => panic!("expected text content, got {other:?}"),
        };
        assert!(
            text.contains("paused"),
            "confirmation tells the model to stop"
        );
    }

    #[tokio::test]
    async fn execute_rejects_empty_plan() {
        let err = PresentPlanTool
            .execute("call-1", json!({ "plan": "   " }), None, None)
            .await
            .expect_err("empty plan errors");
        assert!(err.to_string().contains("must not be empty"));
    }
}
