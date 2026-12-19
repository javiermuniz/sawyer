//! The three embedded default agent types. They are always available and can be
//! overridden by a same-named `.sawyer/agents/<name>.md` file (see
//! [`crate::registry`]).
//!
//! `general-purpose` uses `Append` mode with an empty `system_prompt`, so it
//! inherits the parent prompt. `Explore` and `Plan` are standalone (`Replace`)
//! read-only agents. Their tool set omits `write` and `edit`, so the runner
//! treats them as read-only and maps `bash` to the restricted `ReadOnlyBash`
//! tool.

use crate::config::{AgentConfig, AgentSource, ModelTier, PromptMode};

/// Built-in tools for read-only agents (`Explore` and `Plan`). `bash` is mapped
/// to the restricted `ReadOnlyBash` tool at spawn time because `write` and
/// `edit` are absent.
fn read_only_tools() -> Vec<String> {
    ["read", "bash", "grep", "find", "ls"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// The three embedded defaults, in advertised order.
pub fn default_agents() -> Vec<AgentConfig> {
    vec![general_purpose(), explore(), plan()]
}

fn general_purpose() -> AgentConfig {
    AgentConfig {
        name: "general-purpose".to_string(),
        display_name: Some("Agent".to_string()),
        description: include_str!("../prompts/general-purpose-description.md")
            .trim_end()
            .to_string(),
        // None ⇒ all built-ins.
        builtin_tool_names: None,
        disallowed_tools: None,
        // None ⇒ inherit the parent's model.
        model: None,
        model_tier: ModelTier::Inherit,
        thinking: None,
        max_turns: None,
        // Empty body + Append ⇒ parent twin (inherits the parent's prompt).
        system_prompt: String::new(),
        prompt_mode: PromptMode::Append,
        // Strategy fields stay None: callers decide per spawn.
        inherit_context: None,
        run_in_background: None,
        isolated: None,
        isolation: None,
        memory: None,
        skills: None,
        enabled: true,
        source: AgentSource::Default,
        is_default: true,
    }
}

fn explore() -> AgentConfig {
    AgentConfig {
        name: "Explore".to_string(),
        display_name: Some("Explore".to_string()),
        description: include_str!("../prompts/explore-description.md")
            .trim_end()
            .to_string(),
        builtin_tool_names: Some(read_only_tools()),
        disallowed_tools: None,
        // Prefer an available lower-cost fast model from the live catalog
        // before inheriting the parent model. Leave `model` unset so an
        // explicit `Agent(model=...)` override still wins.
        model: None,
        model_tier: ModelTier::Fast,
        thinking: None,
        max_turns: None,
        system_prompt: EXPLORE_PROMPT.to_string(),
        prompt_mode: PromptMode::Replace,
        inherit_context: None,
        run_in_background: None,
        isolated: None,
        isolation: None,
        memory: None,
        skills: None,
        enabled: true,
        source: AgentSource::Default,
        is_default: true,
    }
}

fn plan() -> AgentConfig {
    AgentConfig {
        name: "Plan".to_string(),
        display_name: Some("Plan".to_string()),
        description: include_str!("../prompts/plan-description.md")
            .trim_end()
            .to_string(),
        builtin_tool_names: Some(read_only_tools()),
        disallowed_tools: None,
        model: None,
        model_tier: ModelTier::Inherit,
        thinking: None,
        max_turns: None,
        system_prompt: PLAN_PROMPT.to_string(),
        prompt_mode: PromptMode::Replace,
        inherit_context: None,
        run_in_background: None,
        isolated: None,
        isolation: None,
        memory: None,
        skills: None,
        enabled: true,
        source: AgentSource::Default,
        is_default: true,
    }
}

/// Explore subagent system prompt from `crates/subagents/prompts/explore.md`.
const EXPLORE_PROMPT: &str = include_str!("../prompts/explore.md");

/// Plan subagent system prompt from `crates/subagents/prompts/plan.md`.
const PLAN_PROMPT: &str = include_str!("../prompts/plan.md");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PromptMode;

    #[test]
    fn three_defaults_with_expected_shapes() {
        let agents = default_agents();
        assert_eq!(agents.len(), 3);

        let gp = &agents[0];
        assert_eq!(gp.name, "general-purpose");
        assert_eq!(gp.prompt_mode, PromptMode::Append);
        assert!(
            gp.system_prompt.is_empty(),
            "parent twin has an empty prompt"
        );
        assert!(gp.builtin_tool_names.is_none(), "None ⇒ all built-ins");
        assert!(gp.model.is_none(), "inherits parent model");
        assert_eq!(gp.model_tier, ModelTier::Inherit);
        // Strategy fields stay None so callers decide per spawn.
        assert!(gp.inherit_context.is_none());
        assert!(gp.run_in_background.is_none());
        assert!(gp.isolated.is_none());

        for ro in [&agents[1], &agents[2]] {
            assert_eq!(ro.prompt_mode, PromptMode::Replace);
            let tools = ro.builtin_tool_names.as_ref().expect("read-only set");
            assert!(
                !tools.iter().any(|t| t == "write" || t == "edit"),
                "read-only"
            );
            assert!(
                tools.iter().any(|t| t == "bash"),
                "bash present (→ ReadOnlyBash)"
            );
        }
        assert!(agents[1].model.is_none());
        assert_eq!(agents[1].model_tier, ModelTier::Fast);
        assert!(agents[2].model.is_none());
        assert_eq!(agents[2].model_tier, ModelTier::Inherit);
        assert!(agents.iter().all(|a| a.is_default && a.enabled));
    }
}
