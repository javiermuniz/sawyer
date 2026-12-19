//! Queue-mode choice in the Sawyer RPC protocol.

/// How a queue is drained at each poll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QueueMode {
    /// Drain one message per poll (default).
    #[default]
    OneAtATime,
    /// Drain every queued message at once.
    All,
}
