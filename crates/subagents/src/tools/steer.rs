//! The `steer_subagent` tool sends a course-correcting message to a running or
//! queued sub-agent by id.
//!
//! The message lands on the child's steering queue; the child's loop injects it
//! at its next turn boundary. A steer that arrives before the child starts
//! running buffers on the queue (minted at spawn) and replays when it does.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use sawyer_agent::AgentToolResult;
use sawyer_ai::AbortSignal;
use sawyer_tools::{AgentTool, ToolError, ToolProgressSender};

use crate::manager::SubagentManager;

/// The `steer_subagent` tool. Holds the shared [`SubagentManager`].
pub struct SteerSubagentTool {
    manager: Arc<SubagentManager>,
}

impl SteerSubagentTool {
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        Self { manager }
    }
}

#[derive(Deserialize)]
struct SteerArgs {
    agent_id: String,
    message: String,
}

#[async_trait]
impl AgentTool for SteerSubagentTool {
    fn name(&self) -> &str {
        "steer_subagent"
    }

    fn label(&self) -> &str {
        "steer_subagent"
    }

    fn behavior(&self) -> sawyer_tools::ToolBehavior {
        sawyer_tools::ToolBehavior::Sync
    }

    fn abort_by_drop(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Send a course-correcting message to a running sub-agent you launched. The message is \
         injected at the agent's next turn boundary."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "agent_id": { "type": "string", "description": "The id of the agent to steer." },
                "message": { "type": "string", "description": "The guidance to inject into the agent's conversation." }
            },
            "required": ["agent_id", "message"],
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
        let args: SteerArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::new(format!("invalid steer_subagent arguments: {e}")))?;

        // An unknown id means nothing was steered. Report it as a tool error so
        // the parent cannot read the failure as a delivered message.
        self.manager
            .steer(&args.agent_id, &args.message)
            .map_err(|e| ToolError::new(e.to_string()))?;
        Ok(AgentToolResult::text(format!(
            "Steered agent {}: it will receive your message at its next turn.",
            args.agent_id
        )))
    }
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
    async fn steer_known_and_unknown_ids() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        handle.set_responses(vec![faux_assistant_message(
            vec![faux_text("ok")],
            StopReason::Stop,
        )
        .into()]);
        let mgr = manager(handle.get_model().clone());
        let id = mgr
            .spawn_background("general-purpose", "d", "go", SpawnParams::default(), None)
            .await
            .unwrap();

        let tool = SteerSubagentTool::new(mgr.clone());
        let ok = tool
            .execute(
                "call-1",
                json!({ "agent_id": id, "message": "focus on tests" }),
                None,
                None,
            )
            .await
            .unwrap();
        let ok_text = match &ok.content[0] {
            sawyer_ai::InputContent::Text(t) => t.text.clone(),
            _ => String::new(),
        };
        assert!(ok_text.contains("Steered agent"));

        // An unknown id steered nothing, so the call must come back marked.
        let err = tool
            .execute(
                "call-2",
                json!({ "agent_id": "nope", "message": "hi" }),
                None,
                None,
            )
            .await
            .expect_err("an unknown id is a tool error");
        assert!(err.to_string().contains("no sub-agent"), "{err}");

        mgr.wait_for_all().await;
        handle.unregister();
    }
}
