//! The `Agent` tool launches, resumes, and manages sub-agents for the parent.
//!
//! Foreground calls block until the child finishes and stream live progress
//! through `on_update`. The child's answer returns in `content`, and structured
//! stats ride in `details` for the TUI. Background calls return an id
//! immediately and notify on completion.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use sawyer_agent::AgentToolResult;
use sawyer_ai::{AbortSignal, ThinkingLevel};
use sawyer_tools::{AgentTool, ToolError, ToolProgressSender};

use crate::config::IsolationMode;
use crate::invocation::SpawnParams;
use crate::manager::SubagentManager;
use crate::progress::final_result;

/// The `Agent` tool. Holds the shared [`SubagentManager`] and a pre-rendered
/// description built from the live agent-type registry.
pub struct AgentLaunchTool {
    manager: Arc<SubagentManager>,
    description: String,
}

impl AgentLaunchTool {
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        let description = build_description(&manager);
        Self {
            manager,
            description,
        }
    }
}

#[derive(Deserialize)]
struct AgentArgs {
    prompt: String,
    description: String,
    subagent_type: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    max_turns: Option<usize>,
    #[serde(default)]
    isolated: Option<bool>,
    /// Runs detached, returns an id immediately, and notifies on completion.
    #[serde(default)]
    run_in_background: Option<bool>,
    /// Resumes a prior sub-agent by id, continuing its conversation with `prompt`.
    #[serde(default)]
    resume: Option<String>,
    /// Prepends flattened parent conversation context to the child prompt.
    #[serde(default)]
    inherit_context: Option<bool>,
    /// Filesystem isolation mode (`"worktree"`).
    #[serde(default)]
    isolation: Option<String>,
}

#[async_trait]
impl AgentTool for AgentLaunchTool {
    fn name(&self) -> &str {
        "Agent"
    }

    fn label(&self) -> &str {
        "Agent"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "prompt": { "type": "string", "description": "The task for the agent. Must be self-contained — the agent has not seen this conversation." },
                "description": { "type": "string", "description": "A short (3-5 word) description of the task (shown in the UI)." },
                "subagent_type": { "type": "string", "description": "Which agent type to use (see the list above)." },
                "model": { "type": "string", "description": "Optional model override: \"provider/modelId\" or a fuzzy name (for example \"haiku\" or \"sol\"). Pass a smaller model for routine research or mechanical tasks. Omit to use the agent's default." },
                "thinking": { "type": "string", "description": "Thinking level: off, minimal, low, medium, high, xhigh." },
                "max_turns": { "type": "number", "description": "Maximum agentic turns before wrapping up. Omit for the default.", "minimum": 1 },
                "isolated": { "type": "boolean", "description": "If true, the agent gets only built-in tools (no extension tools)." },
                "run_in_background": { "type": "boolean", "description": "If true, launch detached: returns an id immediately and notifies on completion. Poll with get_subagent_result." },
                "resume": { "type": "string", "description": "Resume a previous sub-agent by its id, continuing from where it left off with this prompt." },
                "inherit_context": { "type": "boolean", "description": "If true, fork the current conversation into the agent as starting context." },
                "isolation": { "type": "string", "description": "Filesystem isolation: \"worktree\" runs the agent in a temporary git worktree." }
            },
            "required": ["prompt", "description", "subagent_type"],
            "additionalProperties": false
        })
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let args: AgentArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::new(format!("invalid Agent arguments: {e}")))?;

        let params = SpawnParams {
            model: present(args.model.as_deref()).map(str::to_string),
            thinking: parse_thinking(args.thinking.as_deref()),
            max_turns: args.max_turns,
            run_in_background: args.run_in_background,
            inherit_context: args.inherit_context,
            isolated: args.isolated,
            isolation: parse_isolation(args.isolation.as_deref()),
        };

        // Resume takes precedence: continue a prior child from its stored
        // conversation plus this prompt (foreground; honors max_turns).
        if let Some(resume_id) = present(args.resume.as_deref()) {
            let record = self
                .manager
                .resume(resume_id, &args.prompt, params)
                .await
                .map_err(|e| ToolError::new(e.to_string()))?;
            return Ok(final_result(&record));
        }

        // Background: launch detached, return an id immediately.
        let run_in_background = params.run_in_background.unwrap_or(false);
        if run_in_background {
            let id = self
                .manager
                .spawn_background(
                    &args.subagent_type,
                    &args.description,
                    &args.prompt,
                    params,
                    signal,
                )
                .await
                .map_err(|e| ToolError::new(e.to_string()))?;
            return Ok(background_started(&id));
        }

        // Foreground: block this tool call until the child finishes.
        let outcome = match on_update {
            Some(tx) => {
                self.manager
                    .spawn_and_wait_streaming(
                        &args.subagent_type,
                        &args.description,
                        &args.prompt,
                        params,
                        signal,
                        tx,
                    )
                    .await
            }
            None => {
                self.manager
                    .spawn_and_wait(
                        &args.subagent_type,
                        &args.description,
                        &args.prompt,
                        params,
                        signal,
                    )
                    .await
            }
        };

        match outcome {
            Ok(record) => Ok(final_result(&record)),
            // No child launched (unknown agent type, invalid or disallowed
            // caller model, or worktree creation error). Return a tool error so
            // the parent sees the failure and can adjust instead of mistaking
            // the message for a child answer.
            Err(error) => Err(ToolError::new(error.to_string())),
        }
    }
}

/// The result returned when a background spawn launches: a human-readable
/// confirmation in `content` (what the parent model reads) plus a structured
/// `details` marker the TUI uses to render the started-in-background state.
fn background_started(id: &str) -> AgentToolResult {
    let mut res = AgentToolResult::text(format!(
        "Started agent {id} in the background. It will run to completion and you will be \
         notified; call get_subagent_result with agent_id \"{id}\" to fetch the result (pass \
         wait=true to block until it finishes), or steer_subagent to nudge it."
    ));
    res.details = json!({ "kind": "subagent", "status": "background", "id": id });
    res
}

/// Delegation policy text shared between the `Agent` tool and system prompt.
pub const AGENT_TOOL_GUIDELINE: &str = include_str!("../../prompts/agent-tool-guideline.md");

/// Build the tool description from the live agent-type registry.
fn build_description(manager: &SubagentManager) -> String {
    let list = manager
        .type_listing()
        .into_iter()
        .map(|(name, desc)| format!("- {name}: {desc}"))
        .collect::<Vec<_>>()
        .join("\n");
    let description = include_str!("../../prompts/agent-description.md")
        .trim_end()
        .replace("{types}", &list);
    let policy = AGENT_TOOL_GUIDELINE.trim_end();
    format!("{description}\n\n{policy}")
}

/// Read an optional string argument, treating empty or whitespace-only as absent.
///
/// Models that fill every schema property with a zero value send `"resume": ""`
/// and `"model": ""` alongside a real spawn. Both then read as present: `""`
/// takes the resume path and fails with `no sub-agent with id ""`, and an empty
/// model string fuzzy-matches the first entry in the catalog (every id contains
/// the empty substring). `thinking` and `isolation` need no guard — their parsers
/// already map an unrecognized string to `None`.
fn present(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// Parse a thinking-level string; `off`/invalid/absent ⇒ `None`.
fn parse_thinking(s: Option<&str>) -> Option<ThinkingLevel> {
    match s.map(|x| x.trim().to_ascii_lowercase()).as_deref() {
        Some("minimal") => Some(ThinkingLevel::Minimal),
        Some("low") => Some(ThinkingLevel::Low),
        Some("medium") => Some(ThinkingLevel::Medium),
        Some("high") => Some(ThinkingLevel::High),
        Some("xhigh") => Some(ThinkingLevel::Xhigh),
        _ => None,
    }
}

/// Parse an isolation-mode string; only `worktree` is recognized (others ⇒ `None`).
fn parse_isolation(s: Option<&str>) -> Option<IsolationMode> {
    match s.map(|x| x.trim().to_ascii_lowercase()).as_deref() {
        Some("worktree") => Some(IsolationMode::Worktree),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::AgentRegistry;
    use sawyer_ai::providers::faux::{
        faux_assistant_message, faux_text, register_faux_provider, RegisterFauxProviderOptions,
    };
    use sawyer_ai::{Model, StopReason};
    use sawyer_tools::ExecutionEnv;
    use sawyer_tools::NativeEnv;

    fn manager(model: Model) -> Arc<SubagentManager> {
        manager_with_catalog(vec![model.clone()], model)
    }

    fn manager_with_catalog(catalog: Vec<Model>, parent: Model) -> Arc<SubagentManager> {
        let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(std::env::temp_dir()));
        Arc::new(SubagentManager::new(crate::SubagentManagerConfig {
            registry: AgentRegistry::new(true, vec![]),
            env,
            cwd: std::env::temp_dir(),
            parent_system_prompt: "PARENT PROMPT".to_string(),
            catalog,
            parent_model: parent,
            grace_turns: 5,
            default_max_turns: None,
            sessions_root: None, // no persisted child sessions in this e2e
            parent_session_path: None,
            max_concurrent: 4,
            global_skill_roots: Vec::new(),
            user_memory_base: std::env::temp_dir().join("sawyer-test-agent-memory"),
            model_scope: crate::ModelScope::AllowAll,
            system_policy: None,
        }))
    }

    #[test]
    fn description_lists_available_types() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        let tool = AgentLaunchTool::new(manager(handle.get_model().clone()));
        let d = tool.description();
        assert!(d.contains("general-purpose"));
        assert!(d.contains("Explore"));
        assert!(d.contains("Plan"));
        assert!(d.contains("Work directly by default on single-feature implementation"));
        assert!(d.contains("do not fan out parallel `general-purpose` writers"));
        assert!(d.contains("pass a smaller `model` when one is available"));
        assert!(!d.contains("{types}"));

        let schema = tool.parameters();
        let model_desc = schema["properties"]["model"]["description"]
            .as_str()
            .expect("model parameter description");
        assert!(model_desc.contains("smaller model"), "{model_desc}");
        handle.unregister();
    }

    /// A model that fills every schema property with a zero value sends
    /// `"resume": ""` and `"model": ""` on an ordinary spawn. Both must read as
    /// absent: `""` must not take the resume path, and it must not fuzzy-match
    /// the first model in the catalog.
    #[tokio::test]
    async fn empty_optional_strings_are_treated_as_absent() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        handle.set_responses(vec![faux_assistant_message(
            vec![faux_text("auth lives in auth.rs")],
            StopReason::Stop,
        )
        .into()]);

        // A decoy first in the catalog: an unguarded empty `model` resolves to
        // it, because every id contains the empty substring.
        let parent = handle.get_model().clone();
        let mut decoy = parent.clone();
        decoy.id = "decoy-model".to_string();
        decoy.name = "Decoy".to_string();
        let mgr = manager_with_catalog(vec![decoy, parent.clone()], parent);

        let tool = AgentLaunchTool::new(mgr.clone());
        let res = tool
            .execute(
                "call-1",
                json!({
                    "subagent_type": "general-purpose",
                    "description": "find auth",
                    "prompt": "where is auth handled?",
                    "resume": "",
                    "model": ""
                }),
                None,
                None,
            )
            .await
            .unwrap();

        let text = match &res.content[0] {
            sawyer_ai::InputContent::Text(t) => t.text.clone(),
            _ => String::new(),
        };
        assert_eq!(
            text, "auth lives in auth.rs",
            "an empty `resume` must spawn a child, not fail resolving id \"\""
        );

        let records = mgr.records();
        assert_eq!(records.len(), 1);
        assert!(
            records[0].invocation.model_name.is_none(),
            "an empty `model` must inherit the parent's, not the first catalog entry"
        );

        handle.unregister();
    }

    /// A launch that never produced a child must come back marked. Unmarked, a
    /// parent cannot tell it apart from a child's answer — which is how one bad
    /// argument turned into six identical retries in a real session.
    #[tokio::test]
    async fn a_failed_launch_is_a_tool_error() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        let mgr = manager(handle.get_model().clone());
        let tool = AgentLaunchTool::new(mgr.clone());
        let err = tool
            .execute(
                "call-1",
                json!({
                    "subagent_type": "general-purpose",
                    "description": "find auth",
                    "prompt": "where is auth handled?",
                    "model": "no-such-model"
                }),
                None,
                None,
            )
            .await
            .expect_err("an unresolvable caller model is a tool error");
        assert!(err.to_string().contains("Model not found"), "{err}");
        assert!(mgr.records().is_empty(), "nothing should have launched");
        handle.unregister();
    }

    #[test]
    fn present_trims_and_drops_blank() {
        assert_eq!(present(Some(" abc ")), Some("abc"));
        assert_eq!(present(Some("")), None);
        assert_eq!(present(Some("   ")), None);
        assert_eq!(present(None), None);
    }
}
