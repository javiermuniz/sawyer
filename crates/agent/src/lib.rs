//! Sawyer session composition, native tools and provider configuration for the shared controller.

pub mod compaction;
pub mod composition;
pub mod config;
#[cfg(any(test, feature = "legacy-test-support"))]
mod env;
pub mod event_stream;
pub mod host_approval;
pub mod queue;
pub use sawyer_runtime_host::projection as runtime_adapter;
pub use sawyer_runtime_session::runtime_archive;
#[cfg(test)]
mod runtime_binding;
#[cfg(test)]
mod runtime_context;
pub use sawyer_runtime_session::runtime_import;
pub use sawyer_runtime_session::runtime_profile;
pub mod child_report;
pub use child_report::TRUNCATED_EMPTY;
pub mod native_admission;
/// The authorization policy of a run with no host approval. It is public for
/// the tests of other crates that need the real policy object.
pub mod native_authorization;
pub mod native_completion;
pub mod native_configuration;
pub mod native_session;
#[cfg(test)]
#[path = "native_tool/tests.rs"]
mod native_tool_tests;
mod provenance;
pub mod session;
#[cfg(test)]
mod style;
pub mod types;

#[cfg(any(test, feature = "legacy-test-support"))]
pub use compaction::{compact_session, first_kept_entry_id, LegacyCompactionError};
pub use compaction::{
    compaction_trigger_tokens, estimate_context_tokens, estimate_tokens, should_compact,
    CompactionDetails, CompactionError, CompactionInfo, CompactionResult, CompactionSettings,
    GeneratedSummary, InputOmission, SummaryRequest, DEFAULT_THRESHOLD_PERCENT,
};
pub use config::SessionIds;
pub use event_stream::{AgentEventStream, BoxAgentEventStream};
pub use queue::QueueMode;
#[cfg(test)]
use sawyer_tools::{AgentTool, ToolProgressSender};
pub use session::{
    build_session_context, ModelRef, SessionContext, SessionEntry, SessionMetadata, SESSION_VERSION,
};
#[cfg(any(test, feature = "legacy-test-support"))]
pub use session::{ReadOnlySession, Session, SessionError};
pub use types::{AgentEvent, AgentToolResult, ToolExecutionMode};

/// Crate version, sourced from Cargo metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod test_support;

pub use sawyer_runtime_host::controller::{
    DeliveryReport, JobBatchMember, JobDelivery, JobEvent, JobLimits, JobOutput, JobSnapshot,
    JobSupervisor, ToolRegistration, DEFAULT_GROUP_JOIN_TIMEOUT, DEFAULT_JOB_TIMEOUT,
    DEFAULT_SYNC_GRACE, MANAGE_JOB_NAME, RUN_IN_BACKGROUND_PARAM,
};
pub use sawyer_runtime_session::child_record;
pub use sawyer_runtime_session::location as session_location;
