//! Session identity and default limits for Sawyer runs.

/// Header a sub-agent run's `/v1/messages` requests carry so the daemon can
/// bucket its telemetry separately from the parent session's.
pub const SUBAGENT_ID_HEADER: &str = "x-lattis-subagent-id";

/// Native defaults shared with callers assembling the runtime controller.
pub const DEFAULT_MAX_TURNS: usize = 100;
pub const DEFAULT_MAX_RETRIES: usize = 3;

/// A run's session id and its parent's, for the session headers a model
/// request carries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionIds {
    pub session_id: Option<String>,
    pub parent_session_id: Option<String>,
}
