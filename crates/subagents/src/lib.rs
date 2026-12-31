//! `sawyer-subagents` provides native sub-agent support for Sawyer.
//!
//! This crate drives Sawyer's agent loop, tools, and environment directly for
//! child agents. It includes:
//! - Agent configuration ([`config`]), embedded defaults ([`defaults`]), a
//!   registry ([`registry`]), and custom `.md` agent loading ([`custom`]).
//! - Foreground and background execution ([`manager`], [`runner`]), progress
//!   and final-result formatting ([`progress`]), and persisted child sessions.
//! - Parent tools ([`tools`]): `Agent`, `get_subagent_result`, and
//!   `steer_subagent`.
//! - Optional worktree isolation ([`worktree`]) using temporary `git worktree`
//!   checkouts on `sawyer-agent-<id>` branches.
//! - Optional parent-context inheritance ([`context`]) that flattens recent
//!   parent turns into the child prompt prefix.

pub mod config;
pub mod context;
pub mod custom;
pub mod defaults;
pub mod env;
pub mod error;
pub mod group_join;
pub mod invocation;
pub mod manager;
pub mod memory;
pub mod model_resolve;
pub mod model_scope;
pub mod progress;
pub mod prompts;
pub mod record;
pub mod registry;
pub mod runner;
pub mod scope;
pub mod tools;
pub mod worktree;

pub use config::{
    AgentConfig, AgentSource, IsolationMode, JoinMode, MemoryScope, ModelTier, PromptMode,
};
pub use context::build_parent_context;
pub use custom::load_custom_agents;
pub use defaults::default_agents;
pub use env::{detect_env, EnvInfo};
pub use error::SubagentError;
pub use group_join::JoinMsg;
pub use invocation::{resolve_invocation, ResolvedInvocation, SpawnParams};
pub use manager::{SubagentManager, SubagentManagerConfig};
pub use memory::{build_memory_block, build_read_only_memory_block, resolve_memory_dir};
pub use model_resolve::{resolve_fast_model, resolve_model};
pub use model_scope::ModelScope;
pub use progress::{final_result, progress_result, SubagentProgressDetails};
pub use prompts::build_agent_system_prompt;
pub use record::{AgentActivity, AgentInvocation, LifetimeUsage, SubagentRecord, SubagentStatus};
pub use registry::{AgentRegistry, BUILTIN_TOOL_NAMES};
pub use runner::{run_subagent, RecordSink, RunSpec};
pub use scope::is_read_only;
pub use tools::agent::AGENT_TOOL_GUIDELINE;
pub use tools::{AgentLaunchTool, SteerSubagentTool};
pub use worktree::{create_worktree, finalize_worktree, prune_orphans};

/// Names of the tools registered on the parent agent. Sub-agents never inherit
/// these tools so children cannot spawn nested sub-agents recursively.
pub mod tool_names {
    pub const AGENT: &str = "agent";
    /// Legacy title-case name retained only for rendering older stored sessions.
    pub const STORED_AGENT: &str = "Agent";
    /// Legacy result tool name retained only for rendering older stored sessions.
    pub const STORED_GET_RESULT: &str = "get_subagent_result";
    pub const STEER: &str = "steer_subagent";

    /// Active sub-agent parent tools for membership checks when scoping a child's tools.
    pub const ALL: [&str; 2] = [AGENT, STEER];
}

/// Crate version, sourced from Cargo metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
