//! [`resolve_invocation`] layers `Agent` tool call parameters under the agent's
//! frontmatter config to produce the effective spawn settings.
//!
//! **Frontmatter is authoritative**: for every field the rule is
//! `config ?? param ?? default`. The `model_from_params` provenance bit drives
//! the error-vs-warn split downstream (a caller-supplied unresolvable model is a
//! hard error; a frontmatter/inherited one warns and proceeds).

use sawyer_ai::ThinkingLevel;

use crate::config::{AgentConfig, IsolationMode, MemoryScope};

/// Raw `Agent` tool call parameters (everything optional).
#[derive(Clone, Debug, Default)]
pub struct SpawnParams {
    pub model: Option<String>,
    pub thinking: Option<ThinkingLevel>,
    pub max_turns: Option<usize>,
    pub run_in_background: Option<bool>,
    pub inherit_context: Option<bool>,
    pub isolated: Option<bool>,
    pub isolation: Option<IsolationMode>,
}

/// The effective spawn configuration after layering config over params.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedInvocation {
    /// The model string to resolve (config's, else the param's). `None` ⇒ inherit
    /// the parent's model.
    pub model_input: Option<String>,
    /// `true` only when the model came from the caller's params (not frontmatter,
    /// not parent). Drives hard-error vs. warn-and-proceed on an unresolvable model.
    pub model_from_params: bool,
    pub thinking: Option<ThinkingLevel>,
    pub max_turns: Option<usize>,
    pub inherit_context: bool,
    pub run_in_background: bool,
    pub isolated: bool,
    pub isolation: Option<IsolationMode>,
    /// Persistent-memory scope (frontmatter-only; `None` ⇒ no memory block).
    pub memory: Option<MemoryScope>,
}

/// Resolve the effective invocation. Frontmatter wins on every field; params
/// fill gaps; the three strategy booleans default to `false`.
pub fn resolve_invocation(config: &AgentConfig, params: &SpawnParams) -> ResolvedInvocation {
    ResolvedInvocation {
        model_input: config.model.clone().or_else(|| params.model.clone()),
        model_from_params: config.model.is_none() && params.model.is_some(),
        thinking: config.thinking.or(params.thinking),
        max_turns: config.max_turns.or(params.max_turns),
        inherit_context: config
            .inherit_context
            .or(params.inherit_context)
            .unwrap_or(false),
        run_in_background: config
            .run_in_background
            .or(params.run_in_background)
            .unwrap_or(false),
        isolated: config.isolated.or(params.isolated).unwrap_or(false),
        isolation: config.isolation.or(params.isolation),
        memory: config.memory,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AgentSource, ModelTier, PromptMode};

    fn base() -> AgentConfig {
        AgentConfig {
            name: "a".to_string(),
            display_name: None,
            description: "d".to_string(),
            builtin_tool_names: None,
            disallowed_tools: None,
            model: None,
            model_tier: ModelTier::Inherit,
            thinking: None,
            max_turns: None,
            system_prompt: String::new(),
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

    #[test]
    fn frontmatter_wins_over_params() {
        let mut cfg = base();
        cfg.model = Some("anthropic/x".to_string());
        cfg.max_turns = Some(10);
        cfg.inherit_context = Some(false);
        let params = SpawnParams {
            model: Some("haiku".to_string()),
            max_turns: Some(99),
            inherit_context: Some(true),
            ..Default::default()
        };
        let r = resolve_invocation(&cfg, &params);
        assert_eq!(r.model_input.as_deref(), Some("anthropic/x"));
        assert!(!r.model_from_params, "model came from frontmatter");
        assert_eq!(r.max_turns, Some(10));
        // Some(false) from frontmatter survives (not overwritten by the param).
        assert!(!r.inherit_context);
    }

    #[test]
    fn params_fill_gaps_and_set_provenance() {
        let params = SpawnParams {
            model: Some("sonnet".to_string()),
            thinking: Some(ThinkingLevel::High),
            run_in_background: Some(true),
            ..Default::default()
        };
        let r = resolve_invocation(&base(), &params);
        assert_eq!(r.model_input.as_deref(), Some("sonnet"));
        assert!(r.model_from_params, "model came from params");
        assert_eq!(r.thinking, Some(ThinkingLevel::High));
        assert!(r.run_in_background);
    }

    #[test]
    fn booleans_default_to_false_when_both_absent() {
        let r = resolve_invocation(&base(), &SpawnParams::default());
        assert!(!r.inherit_context && !r.run_in_background && !r.isolated);
        assert!(r.model_input.is_none() && !r.model_from_params);
        assert!(r.max_turns.is_none() && r.thinking.is_none());
        assert!(r.memory.is_none());
    }

    #[test]
    fn memory_scope_threads_through_from_frontmatter() {
        use crate::config::MemoryScope;
        let mut cfg = base();
        cfg.memory = Some(MemoryScope::Project);
        let r = resolve_invocation(&cfg, &SpawnParams::default());
        assert_eq!(r.memory, Some(MemoryScope::Project));
    }

    #[test]
    fn max_turns_zero_from_frontmatter_survives() {
        let mut cfg = base();
        cfg.max_turns = Some(0); // unlimited
        let r = resolve_invocation(
            &cfg,
            &SpawnParams {
                max_turns: Some(50),
                ..Default::default()
            },
        );
        assert_eq!(
            r.max_turns,
            Some(0),
            "Some(0) must not be treated as absent"
        );
    }
}
