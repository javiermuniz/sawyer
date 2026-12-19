//! Structured errors for sub-agent management, execution, memory, and worktrees.

use std::path::PathBuf;

/// Error returned by sub-agent setup, execution, memory, or worktree operations.
#[derive(Debug, thiserror::Error)]
pub enum SubagentError {
    /// The requested agent type does not exist in the registry.
    #[error("unknown agent type \"{0}\"")]
    UnknownAgentType(String),

    /// A caller-supplied model query matched no model in the catalog.
    #[error("{0}")]
    ModelNotFound(String),

    /// A caller-supplied model resolved outside the configured allow-set.
    #[error("Model \"{provider}/{id}\" is not permitted for sub-agents — {detail}")]
    ModelNotPermitted {
        provider: String,
        id: String,
        detail: String,
    },

    /// No sub-agent record or control handle matched the requested id.
    #[error("no sub-agent with id \"{0}\"")]
    NotFound(String),

    /// A resume request targeted a sub-agent that is still active.
    #[error("sub-agent {0} is already running")]
    AlreadyRunning(String),

    /// A resume request targeted a sub-agent with no captured history.
    #[error("sub-agent {0} has no completed session")]
    NoCompletedSession(String),

    /// A steer request targeted a sub-agent whose steering channel is closed.
    #[error("sub-agent {0} is no longer running")]
    NotRunning(String),

    /// A resumed child session belongs to a different parent session.
    #[error("sub-agent belongs to a different parent")]
    WrongParent,

    /// An agent name failed memory path validation.
    #[error("Unsafe agent name for memory directory: {0:?}")]
    UnsafeMemoryName(String),

    /// A memory directory path resolved to a symbolic link.
    #[error("Refusing to use symlinked memory directory: {}", .0.display())]
    SymlinkedMemoryDir(PathBuf),

    /// Creating the memory directory failed.
    #[error("Failed to create memory directory {}: {source}", path.display())]
    MemoryDirCreate {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A git worktree isolation operation failed.
    #[error("{0}")]
    Worktree(String),

    /// Opening, registering, or reading a session failed.
    #[error("{0}")]
    Session(String),

    /// Starting or driving the child agent runner failed.
    #[error("{0}")]
    Runner(String),

    /// A blocking worker task failed to join.
    #[error("blocking task failed: {0}")]
    BlockingTask(String),
}
