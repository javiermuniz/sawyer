//! The `get_subagent_result` tool fetches a sub-agent's status and result by id.
//!
//! With `wait: true`, it blocks until the child reaches a terminal state. With
//! `verbose: true`, it appends the child's conversation transcript. Reading a
//! terminal result marks `result_consumed`, so the interactive shell skips the
//! duplicate background completion notice.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use sawyer_agent::AgentToolResult;
use sawyer_ai::{AbortSignal, AssistantContent, Message, UserContent};
use sawyer_tools::{AgentTool, ToolError, ToolProgressSender};

use crate::manager::SubagentManager;
use crate::record::{SubagentRecord, SubagentStatus};

/// The `get_subagent_result` tool. Holds the shared [`SubagentManager`].
pub struct GetSubagentResultTool {
    manager: Arc<SubagentManager>,
}

impl GetSubagentResultTool {
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        Self { manager }
    }
}

#[derive(Deserialize)]
struct GetResultArgs {
    agent_id: String,
    #[serde(default)]
    wait: Option<bool>,
    #[serde(default)]
    verbose: Option<bool>,
}

#[async_trait]
impl AgentTool for GetSubagentResultTool {
    fn name(&self) -> &str {
        "get_subagent_result"
    }

    fn label(&self) -> &str {
        "get_subagent_result"
    }

    fn description(&self) -> &str {
        "Fetch the status and result of a sub-agent you launched (typically with \
         run_in_background). Pass wait=true to block until it finishes, or verbose=true to \
         include the agent's full conversation transcript."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "agent_id": { "type": "string", "description": "The id returned when the agent was launched." },
                "wait": { "type": "boolean", "description": "If true, block until the agent reaches a terminal state before returning." },
                "verbose": { "type": "boolean", "description": "If true, append the agent's full conversation transcript." }
            },
            "required": ["agent_id"],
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
        let args: GetResultArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::new(format!("invalid get_subagent_result arguments: {e}")))?;

        let wait = args.wait.unwrap_or(false);
        let record = if wait {
            self.manager.wait_for(&args.agent_id).await
        } else {
            self.manager.get_record_snapshot(&args.agent_id)
        };

        // No such run: there is no result to report, so mark the call failed
        // rather than let an unknown id read as a status line.
        let Some(record) = record else {
            return Err(ToolError::new(format!(
                "No sub-agent with id \"{}\".",
                args.agent_id
            )));
        };

        let mut body = summarize(&record);
        if args.verbose.unwrap_or(false) {
            let transcript = render_transcript(
                &self
                    .manager
                    .messages_for(&args.agent_id)
                    .map_err(|e| ToolError::new(e.to_string()))?,
            );
            if !transcript.is_empty() {
                body.push_str("\n\n--- Conversation ---\n");
                body.push_str(&transcript);
            }
        }
        // A failed transcript read leaves the notification available.
        let terminal = record.status.is_terminal();
        if terminal {
            self.manager.mark_result_consumed(&args.agent_id);
        }
        let mut result = AgentToolResult::text(body);
        result.details = serde_json::to_value(sawyer_agent::child_record::ChildResultReceipt::new(
            record.id, terminal,
        ))
        .unwrap_or(Value::Null);
        Ok(result)
    }
}

/// A short status + result summary for the orchestrator.
fn summarize(r: &SubagentRecord) -> String {
    let status = status_word(r.status);
    match r.status {
        SubagentStatus::Queued | SubagentStatus::Running => {
            format!("Agent {} ({}) is {status}.", r.id, r.display_name)
        }
        SubagentStatus::Error => format!(
            "Agent {} ({}) failed: {}",
            r.id,
            r.display_name,
            r.error
                .clone()
                .unwrap_or_else(|| "unknown error".to_string())
        ),
        _ => {
            let result = r.result.clone().unwrap_or_else(|| "No output.".to_string());
            // A partial answer must not read as a whole one (see `progress.rs`).
            let status = if r.truncated {
                format!("{status}, but ran out of output tokens mid-answer")
            } else {
                status.to_string()
            };
            format!("Agent {} ({}) {status}.\n\n{result}", r.id, r.display_name)
        }
    }
}

fn status_word(status: SubagentStatus) -> &'static str {
    match status {
        SubagentStatus::Queued => "queued",
        SubagentStatus::Running => "still running",
        SubagentStatus::Completed => "completed",
        SubagentStatus::Steered => "wrapped up at its turn limit",
        SubagentStatus::Aborted => "aborted (turn limit exceeded)",
        SubagentStatus::Stopped => "stopped",
        SubagentStatus::Error => "errored",
    }
}

/// Render the child's conversation as `[Role]: text` lines for `verbose`.
fn render_transcript(messages: &[Message]) -> String {
    let mut out = String::new();
    for message in messages {
        match message {
            Message::User(u) => {
                if let UserContent::Text(t) = &u.content {
                    push_line(&mut out, "User", t);
                }
            }
            Message::Assistant(a) => {
                let text: String = a
                    .content
                    .iter()
                    .filter_map(|c| match c {
                        AssistantContent::Text(t) => Some(t.text.as_str()),
                        _ => None,
                    })
                    .collect();
                if !text.trim().is_empty() {
                    push_line(&mut out, "Assistant", &text);
                }
            }
            _ => {}
        }
    }
    out
}

fn push_line(out: &mut String, role: &str, text: &str) {
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&format!("[{role}]: {}", text.trim()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invocation::SpawnParams;
    use crate::registry::AgentRegistry;
    use sawyer_ai::providers::faux::{
        faux_assistant_message, faux_text, register_faux_provider, RegisterFauxProviderOptions,
    };
    use sawyer_ai::{Model, StopReason};
    use sawyer_tools::ExecutionEnv;
    use sawyer_tools::NativeEnv;

    fn manager(model: Model) -> Arc<SubagentManager> {
        let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(std::env::temp_dir()));
        Arc::new(SubagentManager::new(crate::SubagentManagerConfig {
            registry: AgentRegistry::new(true, vec![]),
            env,
            cwd: std::env::temp_dir(),
            parent_system_prompt: "PARENT PROMPT".to_string(),
            catalog: vec![model.clone()],
            parent_model: model,
            grace_turns: 5,
            default_max_turns: None,
            sessions_root: None,
            parent_session_path: None,
            max_concurrent: 4,
            global_skill_roots: Vec::new(),
            user_memory_base: std::env::temp_dir().join("sawyer-test-agent-memory"),
            model_scope: crate::ModelScope::AllowAll,
            system_policy: None,
        }))
    }

    #[tokio::test]
    async fn get_result_waits_and_marks_consumed() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        handle.set_responses(vec![faux_assistant_message(
            vec![faux_text("the bg answer")],
            StopReason::Stop,
        )
        .into()]);
        let mgr = manager(handle.get_model().clone());
        let id = mgr
            .spawn_background("general-purpose", "d", "go", SpawnParams::default(), None)
            .await
            .unwrap();

        let tool = GetSubagentResultTool::new(mgr.clone());
        let res = tool
            .execute(
                "call-1",
                json!({ "agent_id": id, "wait": true }),
                None,
                None,
            )
            .await
            .unwrap();
        let text = match &res.content[0] {
            sawyer_ai::InputContent::Text(t) => t.text.clone(),
            _ => String::new(),
        };
        assert!(text.contains("completed"), "reports terminal status");
        assert!(text.contains("the bg answer"), "includes the result");
        assert!(
            mgr.get_record_snapshot(&id).unwrap().result_consumed,
            "reading the result marks it consumed"
        );
        handle.unregister();
    }

    /// An unknown id is a failed call, not a status report: the loop must mark
    /// the result `is_error`, so the parent cannot read it as an answer.
    #[tokio::test]
    async fn get_result_for_unknown_id() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        let mgr = manager(handle.get_model().clone());
        let tool = GetSubagentResultTool::new(mgr);
        let err = tool
            .execute("call-1", json!({ "agent_id": "nope" }), None, None)
            .await
            .expect_err("an unknown id is a tool error");
        assert!(err.to_string().contains("No sub-agent"), "{err}");
        handle.unregister();
    }
}
