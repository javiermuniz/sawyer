//! [`AgentRegistry`] stores embedded defaults overlaid with custom agents,
//! with case-insensitive lookup and tri-state tool-name resolution.
//!
//! Insertion order is preserved (defaults first, then custom). Adding a custom
//! agent with an existing name replaces that entry in place without merging
//! fields.

use crate::config::AgentConfig;
use crate::defaults::default_agents;

/// Default local tools for a child. The launcher can grant extra remote tools.
pub const BUILTIN_TOOL_NAMES: &[&str] = &["read", "ls", "find", "grep", "write", "edit", "bash"];

/// All built-in names as owned `String`s.
fn all_builtins() -> Vec<String> {
    BUILTIN_TOOL_NAMES.iter().map(|s| s.to_string()).collect()
}

/// Defaults ∪ user agents, resolvable by (case-insensitive) name.
#[derive(Clone, Debug, Default)]
pub struct AgentRegistry {
    /// Ordered: defaults first (unless suppressed), then custom overlay.
    agents: Vec<AgentConfig>,
    child_defaults: Vec<String>,
}

impl AgentRegistry {
    /// Builds a registry. Setting `include_defaults` to `false` omits the three
    /// embedded agents while keeping custom agents. Entries in `custom` are
    /// applied in order, and a matching name replaces the existing entry in
    /// place. Pass global agents before project agents so project agents win.
    pub fn new(include_defaults: bool, custom: Vec<AgentConfig>) -> Self {
        let mut agents: Vec<AgentConfig> = Vec::new();
        if include_defaults {
            for cfg in default_agents() {
                upsert(&mut agents, cfg);
            }
        }
        for cfg in custom {
            upsert(&mut agents, cfg);
        }
        Self {
            agents,
            ..Self::default()
        }
    }

    /// Keep implicit defaults distinct from explicit lists for the local search policy.
    pub fn with_child_defaults(mut self, names: &[String]) -> Self {
        self.child_defaults = names.to_vec();
        self
    }

    pub(crate) fn tools_for_config(&self, config: &AgentConfig) -> Vec<String> {
        config.builtin_tool_names.clone().unwrap_or_else(|| {
            let mut tools = all_builtins();
            tools.extend_from_slice(&self.child_defaults);
            tools
        })
    }

    /// Resolves a type name by exact match first, then case-insensitive match
    /// in insertion order. Returns `None` for an unknown type. Disabled agents
    /// still resolve here because callers check `enabled` separately.
    pub fn resolve(&self, name: &str) -> Option<&AgentConfig> {
        if let Some(cfg) = self.agents.iter().find(|a| a.name == name) {
            return Some(cfg);
        }
        let lower = name.to_ascii_lowercase();
        self.agents
            .iter()
            .find(|a| a.name.to_ascii_lowercase() == lower)
    }

    /// Canonical name for a (possibly differently-cased) type, if it resolves.
    pub fn resolve_name(&self, name: &str) -> Option<&str> {
        self.resolve(name).map(|c| c.name.as_str())
    }

    /// Returns names of all enabled agents in order (for the `Agent` tool and
    /// spawning).
    pub fn available_types(&self) -> Vec<&str> {
        self.agents
            .iter()
            .filter(|a| a.enabled)
            .map(|a| a.name.as_str())
            .collect()
    }

    /// Returns names of all agents, including disabled ones.
    pub fn all_types(&self) -> Vec<&str> {
        self.agents.iter().map(|a| a.name.as_str()).collect()
    }

    /// A parent may expose only Agent while an enabled child selects this tool.
    pub fn permits_child_tool(&self, name: &str) -> bool {
        self.agents.iter().any(|config| {
            config.enabled
                && !config
                    .disallowed_tools
                    .as_ref()
                    .is_some_and(|names| names.iter().any(|n| n == name))
                && config.builtin_tool_names.as_ref().map_or_else(
                    || {
                        BUILTIN_TOOL_NAMES.contains(&name)
                            || self.child_defaults.iter().any(|n| n == name)
                    },
                    |names| names.iter().any(|n| n == name),
                )
        })
    }

    /// Return the explicit list or the defaults for an enabled type.
    pub fn tool_names_for(&self, name: &str) -> Option<Vec<String>> {
        let cfg = self.resolve(name).filter(|a| a.enabled)?;
        Some(self.tools_for_config(cfg))
    }
}

/// Insert `cfg`, replacing an existing entry with the same exact `name` in place
/// (preserving order), else appending. Mirrors `Map.set`.
fn upsert(agents: &mut Vec<AgentConfig>, cfg: AgentConfig) {
    if let Some(slot) = agents.iter_mut().find(|a| a.name == cfg.name) {
        *slot = cfg;
    } else {
        agents.push(cfg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AgentConfig, AgentSource, ModelTier, PromptMode};

    fn custom(name: &str, tools: Option<Vec<&str>>, enabled: bool) -> AgentConfig {
        AgentConfig {
            name: name.to_string(),
            display_name: None,
            description: format!("{name} desc"),
            builtin_tool_names: tools.map(|v| v.iter().map(|s| s.to_string()).collect()),
            disallowed_tools: None,
            model: None,
            model_tier: ModelTier::Inherit,
            thinking: None,
            max_turns: None,
            system_prompt: "body".to_string(),
            prompt_mode: PromptMode::Replace,
            inherit_context: None,
            run_in_background: None,
            isolated: None,
            isolation: None,
            memory: None,
            skills: None,
            enabled,
            source: AgentSource::Project,
            is_default: false,
        }
    }

    #[test]
    fn defaults_present_and_resolvable_case_insensitively() {
        let reg = AgentRegistry::new(true, vec![]);
        assert!(reg.resolve("general-purpose").is_some());
        assert_eq!(reg.resolve_name("explore"), Some("Explore"));
        assert_eq!(reg.resolve_name("EXPLORE"), Some("Explore"));
        assert!(reg.resolve("nope").is_none());
    }

    #[test]
    fn none_tools_resolve_to_all_builtins() {
        let reg = AgentRegistry::new(true, vec![]);
        let gp = reg.tool_names_for("general-purpose").expect("enabled");
        assert_eq!(gp.len(), BUILTIN_TOOL_NAMES.len());
        // Explore's explicit read-only set is returned verbatim.
        let ex = reg.tool_names_for("Explore").expect("enabled");
        assert_eq!(ex, vec!["read", "bash", "grep", "find", "ls"]);
    }

    #[test]
    fn child_grants_only_extend_implicit_defaults() {
        let reg = AgentRegistry::new(true, vec![custom("locked", Some(vec![]), true)])
            .with_child_defaults(&["lookup".into()]);
        assert!(reg
            .resolve("general-purpose")
            .unwrap()
            .builtin_tool_names
            .is_none());
        assert!(reg.permits_child_tool("lookup"));
        assert!(reg
            .tool_names_for("general-purpose")
            .unwrap()
            .contains(&"lookup".into()));
        assert!(!reg
            .tool_names_for("Explore")
            .unwrap()
            .contains(&"lookup".into()));
        assert_eq!(reg.tool_names_for("locked"), Some(vec![]));
    }

    #[test]
    fn empty_tools_means_zero_builtins() {
        let reg = AgentRegistry::new(true, vec![custom("locked", Some(vec![]), true)]);
        assert_eq!(reg.tool_names_for("locked"), Some(Vec::<String>::new()));
    }

    #[test]
    fn custom_overrides_default_in_place() {
        let over = custom("Explore", Some(vec!["read"]), true);
        let reg = AgentRegistry::new(true, vec![over]);
        // Same position, replaced value (read-only override → just `read`).
        assert_eq!(
            reg.tool_names_for("Explore"),
            Some(vec!["read".to_string()])
        );
        // Order preserved: Explore is still the 2nd type.
        assert_eq!(reg.all_types(), vec!["general-purpose", "Explore", "Plan"]);
    }

    #[test]
    fn later_custom_wins_project_over_global() {
        // Caller orders global first, project second.
        let global = custom("aud", Some(vec!["read", "grep"]), true);
        let project = custom("aud", Some(vec!["read"]), true);
        let reg = AgentRegistry::new(true, vec![global, project]);
        assert_eq!(reg.tool_names_for("aud"), Some(vec!["read".to_string()]));
    }

    #[test]
    fn disabled_agents_resolve_but_are_unavailable() {
        let reg = AgentRegistry::new(true, vec![custom("hidden", None, false)]);
        assert!(reg.resolve("hidden").is_some(), "still resolvable");
        assert!(!reg.available_types().contains(&"hidden"), "not advertised");
        assert!(reg.all_types().contains(&"hidden"), "listed");
        assert!(
            reg.tool_names_for("hidden").is_none(),
            "no tools for disabled"
        );
    }

    #[test]
    fn defaults_can_be_suppressed() {
        let reg = AgentRegistry::new(false, vec![custom("only", None, true)]);
        assert_eq!(reg.all_types(), vec!["only"]);
        assert!(reg.resolve("Explore").is_none());
    }
}
