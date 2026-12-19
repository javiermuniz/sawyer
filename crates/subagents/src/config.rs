//! [`AgentConfig`] holds the configuration for a sub-agent type. Both embedded
//! defaults ([`crate::defaults`]) and custom agents ([`crate::custom`]) use it.
//!
//! Several fields distinguish absent (`None`) from an explicit value:
//! - `builtin_tool_names: None` means all built-ins, `Some(vec![])` means no
//!   built-ins, and `Some(names)` means only those tools.
//! - `model: None` falls back to `model_tier` (or inherits the parent model).
//! - Strategy flags (`inherit_context`, `run_in_background`, `isolated`) use
//!   `None` so the caller decides per spawn. Setting `Some(false)` locks that
//!   option. Default agents leave them `None`.

use sawyer_ai::ThinkingLevel;

/// Controls how a sub-agent system prompt is assembled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptMode {
    /// The config's `system_prompt` is the whole prompt (standalone agent).
    Replace,
    /// The config's `system_prompt` is appended to the parent's prompt (the
    /// agent becomes a "parent twin"). An empty `system_prompt` ⇒ pure twin.
    Append,
}

/// Filesystem isolation mode for a spawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsolationMode {
    /// Runs in a temporary git worktree and leaves changes on a branch.
    Worktree,
}

/// Controls how background sub-agent completions are delivered to the parent.
/// `Async` sends one notification per completion. `Smart` batches completions
/// from one parallel spawn into a single notification (see `group_join.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JoinMode {
    /// Sends one `<task-notification>` and one parent turn per completion.
    Async,
    /// Group-join: hold a parallel batch's completions and deliver them together.
    #[default]
    Smart,
}

impl JoinMode {
    /// Parse a settings string; unknown/absent ⇒ the default (`Smart`).
    pub fn from_setting(s: Option<&str>) -> Self {
        match s.map(|x| x.trim().to_ascii_lowercase()).as_deref() {
            Some("async") => Self::Async,
            Some("smart") | Some("group") | Some("group-join") => Self::Smart,
            _ => Self::default(),
        }
    }
}

/// Persistent-memory scope for an agent (deferred to a later milestone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryScope {
    User,
    Project,
    Local,
}

/// Where an agent config was loaded from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentSource {
    /// An embedded default (general-purpose / Explore / Plan).
    Default,
    /// `<cwd>/.sawyer/agents/<name>.md`.
    Project,
    /// `<global config dir>/agents/<name>.md`.
    Global,
}

/// Automatic model selection when neither frontmatter nor caller sets a model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModelTier {
    /// Inherit the parent model.
    #[default]
    Inherit,
    /// Prefer an allowed lower-cost fast model from the live catalog before
    /// inheriting the parent model.
    Fast,
}

/// One sub-agent type's configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentConfig {
    /// Agent type name. For custom agents this is the `.md` filename stem;
    /// resolution is case-insensitive (see [`crate::registry`]).
    pub name: String,
    /// Optional UI label. Falls back to `name`.
    pub display_name: Option<String>,
    /// Shown in the `Agent` tool's type list.
    pub description: String,
    /// Built-in tool names (tri-state — see module docs). `None` = all built-ins.
    pub builtin_tool_names: Option<Vec<String>>,
    /// Tools to remove even if they are otherwise present.
    pub disallowed_tools: Option<Vec<String>>,
    /// `provider/modelId` or a fuzzy name. `None` falls back to `model_tier`.
    pub model: Option<String>,
    /// Automatic model tier when neither frontmatter nor caller sets a model.
    pub model_tier: ModelTier,
    /// Reasoning level; `None` = inherit.
    pub thinking: Option<ThinkingLevel>,
    /// Max agentic turns; `None` = use the default. `Some(0)` means unlimited
    /// (callers normalize before use).
    pub max_turns: Option<usize>,
    /// The agent's instructions (the markdown body for custom agents). May be
    /// empty (parent-twin in [`PromptMode::Append`]).
    pub system_prompt: String,
    pub prompt_mode: PromptMode,
    /// Strategy defaults — `None` = caller decides per spawn (do not coerce to
    /// `false`; that would lock the call-site's intent).
    pub inherit_context: Option<bool>,
    pub run_in_background: Option<bool>,
    pub isolated: Option<bool>,
    /// Filesystem isolation; `None` = none.
    pub isolation: Option<IsolationMode>,
    /// Persistent-memory scope (deferred); `None` = no memory.
    pub memory: Option<MemoryScope>,
    /// Skills to preload (full `SKILL.md` content) into this agent's prompt.
    /// When `None` or empty, nothing is preloaded and `PromptMode::Append`
    /// strips the parent `<available_skills>` block. Resolved by name through
    /// `sawyer-skills` at spawn time.
    pub skills: Option<Vec<String>>,
    /// `false` only when explicitly disabled; absent/true ⇒ enabled.
    pub enabled: bool,
    pub source: AgentSource,
    /// `true` for the embedded defaults (informational).
    pub is_default: bool,
}
