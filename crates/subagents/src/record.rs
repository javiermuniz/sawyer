//! Per-spawn state: [`SubagentRecord`] (lifecycle and result), [`AgentActivity`]
//! (live stats for the UI), and the [`AgentInvocation`] snapshot.

use sawyer_ai::ThinkingLevel;
use serde::{Deserialize, Serialize};

use crate::config::IsolationMode;

/// Terminal and active states of a sub-agent run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentStatus {
    /// Waiting on the concurrency limit (background only).
    Queued,
    Running,
    /// Finished naturally.
    Completed,
    /// Hit the soft turn limit, wrapped up within the grace window.
    Steered,
    /// Exceeded the grace window after the soft limit — hard aborted.
    Aborted,
    /// Stopped by the user / a parent abort.
    Stopped,
    Error,
}

impl SubagentStatus {
    /// Whether this is a failure-ish terminal state (for notification styling).
    pub fn is_error(self) -> bool {
        matches!(self, Self::Error | Self::Stopped | Self::Aborted)
    }

    /// Returns `true` when the run is no longer `Queued` or `Running`.
    /// Terminal updates prune finished runs from the live widget.
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

/// Lifetime token usage accumulated per assistant `message_end`. `total` sums
/// `input`, `output`, and `cache_write`. `cache_read` is excluded because each
/// turn re-reads the cumulative cached prefix and summing it over-counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LifetimeUsage {
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
}

impl LifetimeUsage {
    pub fn add(&mut self, input: u64, output: u64, cache_write: u64) {
        self.input += input;
        self.output += output;
        self.cache_write += cache_write;
    }

    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_write
    }
}

/// Live, mutable activity for the widget — updated as the run streams.
#[derive(Clone, Debug, Default)]
pub struct AgentActivity {
    /// Completed tool calls so far.
    pub tool_uses: usize,
    /// Agentic turns completed.
    pub turn_count: usize,
    /// The soft turn limit, if any (for the `↻N≤M` display).
    pub max_turns: Option<usize>,
    /// Names of tools currently executing.
    pub active_tools: Vec<String>,
    /// Latest streamed assistant text (current message).
    pub response_text: String,
    pub usage: LifetimeUsage,
}

/// Resolved spawn parameters captured for UI display.
#[derive(Clone, Debug, Default)]
pub struct AgentInvocation {
    /// Short model label, only set when different from the parent's.
    pub model_name: Option<String>,
    pub thinking: Option<ThinkingLevel>,
    pub max_turns: Option<usize>,
    pub isolated: bool,
    pub inherit_context: bool,
    pub run_in_background: bool,
    pub isolation: Option<IsolationMode>,
}

/// One sub-agent run's record.
#[derive(Clone, Debug)]
pub struct SubagentRecord {
    pub id: String,
    pub agent_type: String,
    pub display_name: String,
    pub description: String,
    pub status: SubagentStatus,
    /// Final assistant text on success.
    pub result: Option<String>,
    /// Error message on failure.
    pub error: Option<String>,
    /// The run's last assistant turn stopped at the output-token cap
    /// (`StopReason::Length`). When `result` is also empty the run is an
    /// [`SubagentStatus::Error`]; when it carries partial text the parent is
    /// told the answer is cut short. Without this the two cases are
    /// indistinguishable from a clean, empty completion.
    pub truncated: bool,
    pub activity: AgentActivity,
    pub started_at: i64,
    pub completed_at: Option<i64>,
    pub invocation: AgentInvocation,
    /// Path to the child's persisted session file, when one exists.
    pub session_path: Option<String>,
    /// Set to `true` after `get_subagent_result` returns this result to the
    /// parent, so the shell skips a duplicate background completion notice.
    pub result_consumed: bool,
}

impl SubagentRecord {
    /// A fresh record in the given initial status.
    pub fn new(
        id: String,
        agent_type: String,
        display_name: String,
        description: String,
        status: SubagentStatus,
        invocation: AgentInvocation,
        started_at: i64,
    ) -> Self {
        let max_turns = invocation.max_turns;
        Self {
            id,
            agent_type,
            display_name,
            description,
            status,
            result: None,
            error: None,
            truncated: false,
            activity: AgentActivity {
                max_turns,
                ..Default::default()
            },
            started_at,
            completed_at: None,
            invocation,
            session_path: None,
            result_consumed: false,
        }
    }
}
