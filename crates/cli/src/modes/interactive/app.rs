//! Pure view + input state for the interactive TUI.
//!
//! [`App`] holds the transcript, the editor, the current model/thinking, and the
//! UI mode. [`App::on_key`] folds a key press into an [`Action`] for the shell to
//! apply; [`App::on_agent_event`] folds agent events into the transcript;
//! [`App::on_paste`] inserts bracketed-paste text atomically. All of this is
//! synchronous and unit-tested; the IO shell lives in `mod.rs`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;

use sawyer_agent::composition::{NestedStatus, NestedToolCall};
use sawyer_agent::AgentEvent;
use sawyer_ai::{
    AssistantContent, AssistantMessageEvent, ImageContent, InputContent, Message, Model,
    StopReason, ThinkingLevel, Usage, UserContent, UserMessage,
};
use sawyer_subagents::{SubagentRecord, SubagentStatus};
use sawyer_tools::AskBroker;

use super::ask::AskState;
use super::commands::{self, Command};
use super::editor::Editor;
use super::header::Header;
use super::markdown;
use super::tool_format::{format_tool_call, oneline, rel_path, tool_phase_verb};
use crate::modes::list_select::{self, ListSelect, MatchMode, Selection};

/// Cap of the tokens/sec ring buffer ([`App::rate_samples`]) feeding the status
/// line's sparkline — the last ~24 one-second buckets of output.
const RATE_SAMPLES: usize = 24;

/// What a key press / command resolves to — applied by the shell against the
/// live Sawyer session composition.
#[derive(Debug)]
pub enum Action {
    None,
    /// Send the editor text as a new prompt. The shell also drains
    /// [`App::pending_images`] into the user message.
    SendPrompt(String),
    Steer(String),
    /// Steer a specific **sub-agent** (not the parent): inject `text` into the
    /// child's steering queue. Emitted by [`App::submit`] when the user is
    /// "entered" into a running sub-agent (Ctrl-A). The shell routes it to
    /// [`SubagentManager::steer`](sawyer_subagents::SubagentManager::steer).
    SteerSubagent {
        id: String,
        text: String,
    },
    /// Flush the banked follow-up chips ([`App::queued`]) as the next turn now —
    /// emitted when the user presses Enter on an empty composer with chips still
    /// queued (e.g. after aborting a turn, which keeps them; see [`App::submit`]).
    FlushQueued,
    ReviewHeld,
    SendHeld,
    DropHeld,
    Abort,
    Background,
    Tasks(Option<String>),
    /// Cancel a running shell job or sub-agent selected in the `/tasks` workbench.
    CancelTask {
        id: String,
        is_subagent: bool,
    },
    /// Show the current output of a task selected in the `/tasks` workbench.
    InspectTask {
        id: String,
        is_subagent: bool,
    },
    Quit,
    SetModel(Box<Model>),
    RefreshModels,
    SwitchModel(String),
    SetThinking(Option<ThinkingLevel>),
    /// The user changed the mode (plan ↔ build), and the reducer already
    /// flipped `agent_mode`. The shell gives the session the tool list of
    /// the new mode, also for a live run. If the session refuses the change,
    /// the shell calls [`App::agent_mode_refused`].
    ApplyAgentMode,
    /// The plan gate's `[1] approve & build`: the shell restores the full tool
    /// set + clears the plan preamble (the `SetAgentMode(Normal)` work — the
    /// reducer already flipped `agent_mode`) and starts the build turn on the
    /// carried synthetic prompt (the `SendPrompt` tail, no @file expansion).
    ApprovePlan(String),
    /// The plan gate was dismissed (keep planning / Esc / Ctrl-C): the shell
    /// drains any follow-up parked while the gate was open
    /// (`agent.take_pending_and_run()` — the `PromptDone` tail skipped at gate
    /// entry), so a background completion is never stranded.
    PlanGateDismissed,
    /// Suspend the TUI, open the staged plan in `$EDITOR`, and reload it.
    EditPlan,
    /// Walk the working tree in the background to populate `@file` completion.
    LoadFileIndex,
    /// Reset the conversation context in place (same session), abandoning the
    /// current branch. Distinct from [`Action::NewSession`], which starts a new
    /// session id.
    ClearContext,
    NewSession,
    /// Manually compact the session context with optional instructions.
    Compact(Option<String>),
    CancelCompaction,
    /// Copy `text` (the last assistant reply) to the clipboard.
    CopyLast(String),
    /// Show session info + stats (composed by the shell).
    SessionInfo,
    Account(&'static str),
    /// Export the transcript as markdown to an optional path.
    Export(Option<String>),
    /// Set the session display name.
    SetName(String),
    /// Re-open the resume picker.
    Resume,
    /// Fork the session at the current position.
    Fork,
    /// Show the session branch tree.
    Tree,
    /// List available agent types + running/queued sub-agents (read-only
    /// `/agents`). Composed by the shell, where the [`SubagentManager`] lives.
    Agents,
    /// Run a skill invoked as `/<name> [args]` (S3): the shell reads the skill's
    /// file and injects its content (plus `User: <args>` when given) as a turn.
    RunSkill {
        name: String,
        args: Option<String>,
    },
    /// Paste from the clipboard: attach an image if present, else insert
    /// text at the cursor.
    Paste,
}

/// Tone for an inline [`Item::Notice`] status line: a calm informational note
/// (context compaction) vs a warning-toned transient (a turn retry). Selects the
/// glyph + color in `view::render_item`.
pub enum NoticeTone {
    Calm,
    Warn,
}

/// Tool-specific rendering metadata stored on [`Item::ToolResult`].
#[derive(Clone, Debug, Default)]
pub enum ToolDetail {
    #[default]
    Plain,
    Read {
        /// Highlight on first expansion and reflow without rerunning syntect.
        highlighted: OnceLock<Vec<Line<'static>>>,
        path: Option<String>,
        offset: usize,
    },
    Grep,
    Find,
    Ls,
    Bash,
    BashBackground,
    Skill {
        description: Option<String>,
        rendered: Vec<Line<'static>>,
    },
    Subagent {
        rendered: OnceLock<Vec<Line<'static>>>,
    },
    Remote,
}

/// One rendered transcript entry. Assistant/diff/thinking entries cache their
/// styled lines (rendered once at finalize) so redraws are cheap.
pub enum Item {
    /// Keep launch metadata stable when the terminal width changes.
    Header(Header),
    User(String),
    /// Incoming peer agent message or delivery failure notice.
    AgentMessage(super::ingress::HostMessage),
    /// A finalized assistant answer block. `marker` identifies the beginning
    /// of a contiguous reply, so the view can separate it from preceding tools
    /// without adding a glyph to each streamed sub-block.
    Assistant {
        lines: Vec<Line<'static>>,
        marker: bool,
    },
    /// Streamed reasoning. Collapses to a one-line `✶ thought for Ns · N lines`
    /// summary; the full block is revealed by Ctrl-O (`expand_tools`), like tool
    /// output. `secs` is the reasoning duration (None in tests without a clock);
    /// `count` is the non-empty source line count shown in the summary.
    Thinking {
        rendered: Vec<Line<'static>>,
        secs: Option<u64>,
        count: usize,
    },
    Tool {
        label: String,
    },
    /// A finished tool's output. Successful output truncates unless tools are
    /// expanded with Ctrl-O. Errors auto-open to the last 6 lines and expand
    /// fully on Ctrl-O. `summary` is an optional muted stat headline (for
    /// example, `12 passed`, `3 matches`, `42 lines`, `exit ok`) computed by
    /// [`result_summary`] at fold time.
    ToolResult {
        output: String,
        is_error: bool,
        summary: Option<String>,
        /// For file-content tools (`read`/`ls`/`grep`/`find`), this carries their
        /// `name args` label so the result renders as one collapsed line
        /// (`▸ read src/x.rs · 156 lines`). Their `•` call line is suppressed at
        /// Start ([`is_collapsible_tool`]). File content stays hidden until Ctrl-O.
        /// Errors auto-open to the last 6 lines and expand fully on Ctrl-O. `None`
        /// keeps the classic preview.
        ///
        /// `bash` is also collapsible. Its label is the caller's `description`
        /// (`▸ bash <summary> · done`). Unlike file tools, its
        /// [`command`](Item::ToolResult::command) echoes as the first line of the
        /// expanded body.
        collapsed: Option<String>,
        /// The raw shell command for a `bash` result — rendered as a green
        /// `$ <command>` echo above the output when expanded. `None` for every
        /// other tool.
        command: Option<String>,
        /// Tool category and rich-render metadata.
        detail: ToolDetail,
    },
    Diff {
        label: Option<String>,
        path: String,
        old: String,
        new: String,
    },
    System(String),
    /// Pre-rendered, styled lines shown verbatim (no role label, no `· ` prefix)
    /// — the git-log-style `/tree` graph, built by the IO shell via
    /// `tree::tree_graph_lines`.
    Tree(Vec<Line<'static>>),
    /// A startup or runtime diagnostic.
    Warning(String),
    Error(String),
    /// Completion notification box for a finished background sub-agent.
    ///
    /// Carries the raw stats and styles them at render time in
    /// `view::render_item`, replacing the one-line `System` notice.
    SubagentNotification {
        agent_type: String,
        display_name: String,
        description: String,
        status: SubagentStatus,
        /// First few sanitized lines of the child's result (when any).
        result_preview: Option<String>,
        tokens: u64,
        duration_ms: i64,
        transcript_path: Option<String>,
    },
    /// Completion card for a finished background shell job.
    JobNotification {
        id: String,
        short_id: String,
        description: String,
        command: String,
        status: String,
        exit_code: Option<i32>,
        elapsed_ms: u64,
        summary: Option<String>,
        output: String,
    },
    /// A calm/warning inline status line (M8). `Calm` narrates a context
    /// compaction; `Warn` narrates a turn retry. See [`NoticeTone`].
    Notice {
        text: String,
        tone: NoticeTone,
    },
    /// A read-only `/context` breakdown: colored %-of-window header + a chars/4
    /// per-category estimate + headroom. Built by [`estimate_context`].
    Context(ContextEstimate),
    /// A `present_plan` call's plan, rendered as a violet framed card. `lines`
    /// is the markdown-rendered body (pre-rendered like `Assistant`); `edited`
    /// marks a plan revised through the $EDITOR round-trip.
    Plan {
        title: Option<String>,
        lines: Vec<Line<'static>>,
        edited: bool,
    },
    /// Post-answer receipt for an `ask_user` call.
    ///
    /// A single pair renders as `◈ <header>  →  <answer>`. Multiple pairs render
    /// as an aligned Q&A frame.
    AskReceipt {
        pairs: Vec<(String, String)>,
    },
    /// The call of an `exec` script. The row shows `label`. With Ctrl-O,
    /// the row also shows `code`: the complete script.
    Script {
        label: String,
        code: String,
    },
    /// The nested calls of one tool call, as a group of child rows. Each row
    /// shows the state of its call in plain text. `parent`: the label of the
    /// tool call, as the head of the group. `None` for a group that is
    /// directly under the row of its tool call.
    NestedCalls {
        parent: Option<String>,
        calls: Vec<NestedRow>,
    },
}

/// One nested call of a tool call, with its last state.
#[derive(Clone, Debug, PartialEq)]
pub struct NestedRow {
    /// `<parent id>.<number>`.
    pub id: String,
    /// The [`format_tool_call`] line of the call.
    pub label: String,
    pub status: NestedStatus,
    /// The state in plain text. See [`NestedToolCall::state_text`].
    pub state: String,
}

/// One message of a resumed session, with the nested calls of a tool result.
pub type SeedMessage = (Message, Vec<NestedToolCall>);

/// The plan awaiting a decision in the plan gate, stashed at
/// `ToolExecutionStart`. In-memory only — not persisted, and a
/// resumed session never re-raises the gate (the plan text lives in the
/// session's tool-call history).
pub struct PendingPlan {
    pub title: Option<String>,
    /// The plan markdown, verbatim — the approve / $EDITOR payload.
    pub plan: String,
    /// Set by the $EDITOR round-trip; an edited plan is embedded verbatim in
    /// the approval prompt (the presented one in history is superseded).
    pub edited: bool,
}

/// One audit record per finished tool call, accumulated in [`App::ledger`] and
/// shown by the `/ledger` overlay ([`Mode::Ledger`]). `label` is the
/// [`format_tool_call`] one-liner captured at `ToolExecutionStart` (or the bare
/// `tool_name` when no matching start was seen); `summary` mirrors the muted stat
/// headline [`result_summary`] computes for the transcript's `Item::ToolResult`.
pub struct LedgerEntry {
    pub tool_name: String,
    pub label: String,
    pub is_error: bool,
    pub summary: Option<String>,
}

/// The `/context` breakdown the reducer pushes as [`Item::Context`]. Category
/// counts are chars/4 ESTIMATES over the transcript (no tokenizer); `percent`
/// and `headroom` come from the authoritative `used` token count so they match
/// the footer. Built by [`estimate_context`]; every field is read in
/// `view::render_item`.
pub struct ContextEstimate {
    pub user: u64,
    pub assistant: u64,
    pub thinking: u64,
    pub tool: u64,
    /// Sum of the four category estimates.
    pub total: u64,
    pub context_window: u64,
    /// Rounded percent of `context_window` occupied by the authoritative `used`
    /// count (0 when the window is unknown) — same formula as the footer.
    pub percent: u64,
    /// Approx tokens remaining before the window (`context_window − used`).
    pub headroom: u64,
}

/// Top-level input mode and its modal state.
pub enum Mode {
    Normal,
    Held(super::held::HeldDialog),
    ModelPicker,
    ProtocolPicker(Box<Model>),
    Ledger,
    /// Interactive workbench for currently running background jobs and sub-agents.
    Tasks,
    /// The plan-gate chooser: a `present_plan` run ended and the plan awaits
    /// approval or dismissal.
    PlanGate(PendingPlan),
    /// The `ask_user` panel: a tool called `ask_user` and waits for the user's
    /// answer.
    Ask(Box<AskState>),
}

impl Mode {
    pub fn is_normal(&self) -> bool {
        matches!(self, Self::Normal)
    }

    pub fn is_held(&self) -> bool {
        matches!(self, Self::Held(_))
    }

    pub fn is_plan_gate(&self) -> bool {
        matches!(self, Self::PlanGate(_))
    }

    pub fn is_ask(&self) -> bool {
        matches!(self, Self::Ask(_))
    }

    pub fn ask(&self) -> Option<&AskState> {
        match self {
            Self::Ask(state) => Some(state),
            _ => None,
        }
    }

    pub fn plan_gate(&self) -> Option<&PendingPlan> {
        match self {
            Self::PlanGate(plan) => Some(plan),
            _ => None,
        }
    }

    pub fn plan_gate_mut(&mut self) -> Option<&mut PendingPlan> {
        match self {
            Self::PlanGate(plan) => Some(plan),
            _ => None,
        }
    }
}

/// The agent's autonomy mode. Minimal today: `Normal` (full tools) vs `Plan`
/// (read-only — research only, no file writes). The seam for future presets
/// (manual / auto-edits / full-auto), which need the approvals subsystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentMode {
    Normal,
    Plan,
}

impl AgentMode {
    fn other(self) -> Self {
        match self {
            Self::Normal => Self::Plan,
            Self::Plan => Self::Normal,
        }
    }
}

/// One ranked `@file` match: the relative path plus the char indices of it the
/// query matched (used to highlight those characters in the popup row).
pub struct MentionMatch {
    pub path: String,
    pub positions: Vec<usize>,
}

/// `@file` autocomplete popup state.
pub struct Mention {
    /// Char index of the `@` on the current line.
    pub at_col: usize,
    /// Ranked path matches.
    pub matches: Vec<MentionMatch>,
    pub selected: usize,
}

/// Live view of one running background shell job.
#[derive(Clone, Debug)]
pub struct JobView {
    pub id: String,
    pub short_id: String,
    pub description: String,
    pub command: String,
    pub started_at: Instant,
    pub output_tail: String,
}

/// One active row in the running tasks workbench.
pub enum ActiveTask<'a> {
    Job(&'a JobView),
    Subagent(&'a SubagentView),
}

/// A UI projection of one live sub-agent (foreground `details` or a background
/// record), keyed by `id`. A single `Option<String>` slot can't represent
/// *concurrent* sub-agents — the old `streaming_tool` would clobber one with the
/// next (§13.D); this is the additional per-id reducer state the widget renders.
pub struct SubagentView {
    pub id: String,
    pub agent_type: String,
    pub display_name: String,
    pub description: String,
    pub status: SubagentStatus,
    pub turns: usize,
    pub max_turns: Option<usize>,
    pub tool_uses: usize,
    pub tokens: u64,
    pub active_tools: Vec<String>,
    /// When this view was first seen — drives the widget's elapsed timer (it is
    /// preserved across progress upserts so the clock doesn't reset per update).
    pub started_at: Instant,
}

impl SubagentView {
    /// Build from the live `details` payload of a foreground `ToolExecutionUpdate`.
    /// Return `None` unless the payload decodes as [`sawyer_subagents::SubagentProgressDetails`].
    /// Child-provided strings are sanitized because they can carry model output.
    fn from_details(d: &serde_json::Value) -> Option<Self> {
        let details = sawyer_subagents::SubagentProgressDetails::from_value(d)?;
        let clean = |s: &str| super::sanitize::for_display(s).into_owned();
        Some(Self {
            id: details.id,
            agent_type: clean(&details.agent_type),
            display_name: clean(&details.display_name),
            description: clean(&details.description),
            status: details.status,
            turns: details.turns,
            max_turns: details.max_turns,
            tool_uses: details.tool_uses,
            tokens: details.tokens,
            active_tools: details.active_tools.iter().map(|t| clean(t)).collect(),
            started_at: Instant::now(),
        })
    }

    /// Build from a background [`SubagentRecord`] (the `SubagentStarted` /
    /// `SubagentProgress` path). Child-provided strings are sanitized.
    fn from_record(r: &SubagentRecord) -> Self {
        let clean = |s: &str| super::sanitize::for_display(s).into_owned();
        Self {
            id: r.id.clone(),
            agent_type: clean(&r.agent_type),
            display_name: clean(&r.display_name),
            description: clean(&r.description),
            status: r.status,
            turns: r.activity.turn_count,
            max_turns: r.activity.max_turns,
            tool_uses: r.activity.tool_uses,
            tokens: r.activity.usage.total(),
            active_tools: r.activity.active_tools.iter().map(|t| clean(t)).collect(),
            started_at: Instant::now(),
        }
    }
}

pub struct LiveTool {
    pub call_id: String,
    pub name: String,
    pub label: String,
    pub command: Option<String>,
    pub read_path: Option<String>,
    pub read_offset: usize,
    pub skill_name: Option<String>,
}

pub struct CompactionStatus {
    pub started: Instant,
    pub overflow: bool,
}

/// Live streaming state for one active turn.
#[derive(Default)]
pub struct ActiveTurn {
    /// When the active turn began, driving the spinner and elapsed clock.
    pub started: Option<Instant>,
    /// Automatic compaction has its own clock within the turn.
    pub compaction: Option<CompactionStatus>,
    /// In-progress assistant markdown tail not yet committed to scrollback.
    pub text: Option<String>,
    /// Raw assistant markdown already committed to `App::items` during this message.
    pub committed_text: String,
    /// Markdown definitions available to subsequent blocks of this message.
    pub(super) definitions: String,
    /// In-progress reasoning for the streaming turn.
    pub thinking: Option<String>,
    /// Live partial output of the currently running tool.
    pub tool_output: Option<String>,
    /// Start metadata shared by the mutable and committed tool result view.
    pub live_tool: Option<LiveTool>,
    /// Phase verb for the currently executing tool.
    pub active_tool: Option<String>,
    /// Streamed characters so far in this turn (answer and reasoning).
    pub turn_chars: u64,
    /// Recent per-second output-token counts (capped at `RATE_SAMPLES`).
    pub rate_samples: Vec<u64>,
    /// Second-bucket (elapsed since `started`) of the last pushed rate sample.
    rate_secs: u64,
    /// Token estimate at the last pushed rate sample.
    rate_tokens: u64,
}

impl ActiveTurn {
    /// Create a turn with a live clock.
    pub fn started_now() -> Self {
        Self {
            started: Some(Instant::now()),
            ..Self::default()
        }
    }

    /// Create a turn without a clock for deterministic reducer tests.
    pub fn unclocked() -> Self {
        Self::default()
    }

    /// Fold `added_chars` streamed characters into the turn token estimate and
    /// push one tokens-per-second sample each elapsed second.
    fn observe_output(&mut self, added_chars: usize) {
        self.turn_chars += added_chars as u64;
        let Some(started) = self.started else {
            return;
        };
        let secs = started.elapsed().as_secs();
        if secs > self.rate_secs {
            let tokens = self.turn_chars / 4;
            self.rate_samples
                .push(tokens.saturating_sub(self.rate_tokens));
            if self.rate_samples.len() > RATE_SAMPLES {
                self.rate_samples.remove(0);
            }
            self.rate_secs = secs;
            self.rate_tokens = tokens;
        }
    }

    /// Return true if any assistant text has streamed for this message.
    pub fn has_streamed_text(&self) -> bool {
        !self.committed_text.is_empty()
            || self.text.as_deref().is_some_and(|s| !s.trim().is_empty())
    }

    /// Clear transient streaming buffers while keeping the turn's start clock.
    fn clear_buffers(&mut self) {
        self.text = None;
        self.committed_text.clear();
        self.definitions.clear();
        self.thinking = None;
        self.tool_output = None;
        self.live_tool = None;
        self.active_tool = None;
        self.turn_chars = 0;
        self.rate_samples.clear();
        self.rate_secs = 0;
        self.rate_tokens = 0;
    }
}

/// Start-time metadata stashed for an in-flight tool call.
struct PendingToolMeta {
    label: String,
    range: Option<String>,
    bash_command: Option<String>,
    read_path: Option<String>,
    read_offset: usize,
    skill_name: Option<String>,
    /// The nested calls of this call, in their order.
    nested: Vec<NestedRow>,
}

/// Loading state for the `@file` autocomplete path index.
enum FileIndex {
    Unloaded,
    Loading,
    Ready(Vec<String>),
}

/// Initial inputs required to construct [`App`].
pub struct AppInit<'a> {
    pub models: Vec<Model>,
    pub model: Model,
    pub thinking: Option<ThinkingLevel>,
    pub source_label: String,
    pub git_branch: Option<&'a str>,
    pub cwd: String,
    pub cwd_path: PathBuf,
    pub session_name: Option<String>,
    pub initial_messages: &'a [SeedMessage],
    pub skills: &'a [(&'a str, &'a str)],
    pub enable_skill_commands: bool,
}

pub struct App {
    pub has_held_inputs: bool,
    held_generation: u64,
    pub models: Vec<Model>,
    pub model: Model,
    pub thinking: Option<ThinkingLevel>,
    source_label: String,
    pub items: Vec<Item>,
    /// A successful `/new` starts a fresh transcript but keeps native scrollback.
    pub(super) session_generation: u64,
    /// Changes when a successful `/clear` must erase already-displayed rows.
    pub(super) clear_generation: u64,
    /// Active streaming turn state (`None` when idle).
    pub active_turn: Option<ActiveTurn>,
    /// Manual compaction runs outside a turn.
    pub manual_compaction: Option<Instant>,
    /// Live, concurrent sub-agent views keyed by id (insertion-ordered).
    pub subagents: Vec<SubagentView>,
    /// Id of the focused sub-agent (Ctrl-A) targeted by Enter steering.
    pub focused_subagent: Option<String>,
    /// Plan stashed mid-turn by `present_plan` until `PromptDone` opens
    /// [`Mode::PlanGate`].
    pub staged_plan: Option<PendingPlan>,
    /// Shared `ask_user` rendezvous, attached by the shell after construction.
    pub ask_broker: Option<std::sync::Arc<AskBroker>>,
    /// Queued `ask_user` batches waiting behind an active modal or open question.
    pub pending_asks: std::collections::VecDeque<AskState>,
    pub editor: Editor,
    /// Current composer width, refreshed by the terminal shell after resize.
    pub composer_width: usize,
    pub mode: Mode,
    pub should_quit: bool,
    pub cwd: String,
    pub cwd_path: PathBuf,
    pub session_name: Option<String>,
    pub last_usage: Option<Usage>,
    /// Raw text of the last finalized assistant reply (for `/copy`).
    pub last_reply: Option<String>,
    /// Whether tool output and reasoning are expanded vs. collapsed (Ctrl-O).
    pub expand_tools: bool,
    /// Autonomy mode: `Plan` runs the loop read-only (Shift+Tab / `/plan`).
    pub agent_mode: AgentMode,
    /// Images pasted/attached and awaiting the next submit.
    pub pending_images: Vec<ImageContent>,
    /// Armed by a Ctrl-C on an empty buffer; a second Ctrl-C then quits.
    ctrl_c_armed: bool,
    /// When set via `SAWYER_NO_CTRL_C_EXIT`, Ctrl-C never quits.
    pub disable_ctrl_c_quit: bool,
    /// Model picker overlay state: bundled query and clamped selection cursor.
    pub model_pick: ListSelect,
    /// Command autocomplete popup state.
    pub cmd_selected: Selection,
    pub cmd_dismissed: bool,
    /// Whether `/<skill-name>` commands are active (`enableSkillCommands`).
    pub enable_skill_commands: bool,
    /// `(/<name>, short description)` for each non-colliding discovered skill.
    skill_commands: Vec<(String, String)>,
    /// Skill descriptions keyed by skill name for `open_skill` fallback display.
    skill_descriptions: HashMap<String, String>,
    /// `@file` autocomplete popup state.
    pub mention: Option<Mention>,
    mention_dismissed: bool,
    /// Lazily-loaded index of project paths for `@file` completion.
    file_index: FileIndex,
    /// Audit list shown by the `/ledger` overlay.
    pub ledger: Vec<LedgerEntry>,
    /// Highlight cursor for the ledger overlay.
    pub ledger_selected: Selection,
    /// Fail-only filter toggle for the ledger overlay (`f`).
    pub ledger_fail_only: bool,
    /// Highlight cursor for the `/tasks` running workbench modal.
    pub tasks_selected: Selection,
    /// Start-time tool metadata keyed by `tool_call_id`.
    pending_tools: HashMap<String, PendingToolMeta>,
    /// Descriptions of `bash` tool calls keyed by `tool_call_id` for background jobs.
    job_descriptions: HashMap<String, String>,
    /// Follow-up drafts banked mid-turn with Tab.
    pub queued: Vec<String>,
    /// Host-delivered realtime agent messages waiting for turn end or steer boundary.
    pub queued_messages: Vec<super::ingress::HostMessage>,
    /// Set when the user aborts the streaming turn (Esc or Ctrl-C).
    pub turn_aborted: bool,
    /// Currently running background shell jobs.
    pub running_jobs: Vec<JobView>,
    /// Set when an aborted turn left follow-up chips banked and held.
    pub queued_held: bool,
    /// When set, mirror sub-agent upserts and removals over OSC 5523.
    pub emit_fleet_osc: bool,
}

impl App {
    pub fn new(init: AppInit<'_>) -> Self {
        let AppInit {
            models,
            model,
            thinking,
            source_label,
            git_branch,
            cwd,
            cwd_path,
            session_name,
            initial_messages,
            skills,
            enable_skill_commands,
        } = init;
        // Turn discovered skills into `/<name>` commands, dropping any that
        // shadow a built-in (built-ins always win).
        let skill_commands = skills
            .iter()
            .filter(|(name, _)| !commands::is_builtin(name))
            .map(|(name, description)| (format!("/{name}"), short_desc(description)))
            .collect();
        let skill_descriptions = skills
            .iter()
            .filter(|(_, description)| !description.trim().is_empty())
            .map(|(name, description)| ((*name).to_string(), short_desc(description)))
            .collect();
        let mut app = Self {
            has_held_inputs: false,
            held_generation: 0,
            models,
            model,
            thinking,
            source_label,
            items: Vec::new(),
            session_generation: 0,
            clear_generation: 0,
            active_turn: None,
            manual_compaction: None,
            subagents: Vec::new(),
            focused_subagent: None,
            staged_plan: None,
            ask_broker: None,
            pending_asks: std::collections::VecDeque::new(),
            editor: Editor::default(),
            composer_width: 80,
            mode: Mode::Normal,
            should_quit: false,
            cwd,
            cwd_path,
            session_name,
            last_usage: None,
            last_reply: None,
            expand_tools: false,
            agent_mode: AgentMode::Normal,
            pending_images: Vec::new(),
            ctrl_c_armed: false,
            disable_ctrl_c_quit: false,
            model_pick: ListSelect::new(MatchMode::Substring),
            cmd_selected: Selection::default(),
            cmd_dismissed: false,
            enable_skill_commands,
            skill_commands,
            skill_descriptions,
            mention: None,
            mention_dismissed: false,
            file_index: FileIndex::Unloaded,
            ledger: Vec::new(),
            ledger_selected: Selection::default(),
            ledger_fail_only: false,
            tasks_selected: Selection::default(),
            pending_tools: HashMap::new(),
            job_descriptions: HashMap::new(),
            queued: Vec::new(),
            queued_messages: Vec::new(),
            turn_aborted: false,
            running_jobs: Vec::new(),
            queued_held: false,
            emit_fleet_osc: false,
        };
        app.push_header(git_branch);
        for (message, nested) in initial_messages {
            app.seed_message(message, nested);
        }
        app
    }

    /// Only the draft can cross the startup boundary. Recompute completions
    /// with the actual session, skill catalog, and file index.
    pub(super) fn adopt_draft(&mut self, mut draft: Self) -> Action {
        self.editor = draft.editor;
        self.pending_images = draft.pending_images;
        self.ctrl_c_armed = draft.ctrl_c_armed;
        self.items.append(&mut draft.items);
        self.refresh_mention()
    }

    fn push_header(&mut self, git_branch: Option<&str>) {
        let with_detail = |name: &str, detail: Option<&str>| match detail {
            Some(detail) => format!("{name} ({detail})"),
            None => name.to_owned(),
        };
        self.items.push(Item::Header(Header {
            source: self.source_label.clone(),
            model: with_detail(
                &self.model.id,
                self.thinking.map(|level| thinking_label(Some(level))),
            ),
            directory: with_detail(&self.cwd, git_branch),
            update_notice: None,
        }));
    }

    /// Set the muted update notice on the launch header when present.
    /// Returns false if the exact notice is already recorded on the header.
    pub fn set_update_notice(&mut self, notice: String) -> bool {
        for item in &mut self.items {
            if let Item::Header(header) = item {
                if header.update_notice.as_deref() == Some(notice.as_str()) {
                    return false;
                }
                header.update_notice = Some(notice);
                return true;
            }
        }
        true
    }

    /// Return true while a turn is actively streaming.
    pub fn is_streaming(&self) -> bool {
        self.active_turn.is_some()
    }

    /// Only manual compaction changes how the composer handles input.
    pub fn is_compacting(&self) -> bool {
        self.manual_compaction.is_some()
    }

    pub fn start_manual_compaction(&mut self) {
        self.manual_compaction = Some(Instant::now());
    }

    pub fn end_manual_compaction(&mut self) {
        self.manual_compaction = None;
    }

    fn refuse_during_compaction(&mut self) -> Action {
        self.items.push(Item::Error(
            "wait for compaction to finish or press Esc to cancel".into(),
        ));
        Action::None
    }

    /// Begin a new streaming turn with a live clock.
    pub fn start_turn(&mut self) {
        self.active_turn = Some(ActiveTurn::started_now());
    }

    /// End the active streaming turn and clear pending tool bookkeeping.
    /// A run can stop before the end of a call, for example at a cancel.
    /// The child rows of such a call go into the transcript.
    pub fn end_turn(&mut self) {
        self.active_turn = None;
        let mut pending: Vec<_> = std::mem::take(&mut self.pending_tools)
            .into_iter()
            .collect();
        pending.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, mut meta) in pending {
            let calls = std::mem::take(&mut meta.nested);
            self.push_nested_calls(&meta, calls);
        }
    }

    /// Open the held-inputs modal for `list`.
    /// Park any active ask at the front of the queue so it returns when the modal closes.
    pub(super) fn open_held(&mut self, list: &sawyer_agent::composition::HeldListing) {
        self.held_generation = self.held_generation.wrapping_add(1);
        let dialog = super::held::HeldDialog::new(list, self.held_generation);
        self.open_held_dialog(dialog);
    }

    pub(super) fn open_held_dialog(&mut self, dialog: super::held::HeldDialog) {
        self.has_held_inputs = true;
        let next = Mode::Held(dialog);
        if let Mode::Ask(active) = std::mem::replace(&mut self.mode, next) {
            self.pending_asks.push_front(*active);
        }
    }

    /// Clear held-inputs state and leave [`Mode::Held`] if it is open.
    pub(super) fn close_held(&mut self) {
        self.has_held_inputs = false;
        if self.mode.is_held() {
            self.mode = Mode::Normal;
            self.promote_pending_ask();
        }
    }

    /// Sync the held-inputs dialog's scroll bound with the latest drawn row count.
    pub(super) fn sync_held_row_count(&mut self, rows: usize) {
        if let Mode::Held(panel) = &mut self.mode {
            panel.sync_row_count(rows);
        }
    }

    /// Install the background-loaded `@file` index and refresh any active mention.
    pub fn set_file_index(&mut self, paths: Vec<String>) {
        self.file_index = FileIndex::Ready(paths);
        let _ = self.refresh_mention();
    }

    /// Rebuild transcript entries from a resumed message. Replays `Assistant`
    /// content **in stored order** (thinking / text / tool calls can interleave
    /// within one message) and pairs a `ToolResult` message with its call's
    /// stashed bookkeeping by `tool_call_id` — the same `stash_tool_call` /
    /// `classify_tool_call_item` / `tool_result_item` machinery the live
    /// `on_agent_event` handler uses, so a resumed transcript matches what was
    /// actually shown at the time.
    ///
    /// `present_plan`/`ask_user` are deliberately **not** replayed as their
    /// special widgets (plan card / Ask mode) — only as plain tool/result
    /// lines. Replaying `present_plan` specially would repopulate
    /// `pending_plan` and re-arm the approval gate, which [`PendingPlan`]'s
    /// doc comment says must never happen for a resumed session (the plan
    /// text already lives in history); `ask_user` has no live broker to
    /// answer it during a resume replay. A call of the removed `todo` tool in
    /// an old session has no widget. It shows as a plain tool line.
    fn seed_message(&mut self, message: &Message, nested: &[NestedToolCall]) {
        match message {
            Message::User(UserMessage {
                content: UserContent::Text(text),
                ..
            }) => self.items.push(Item::User(text.clone())),
            // An image-bearing prompt: at submit time only the text is shown
            // (images are invisible in the transcript live, too — see
            // `take_user_content`); mirror that exactly instead of dropping the
            // whole message.
            Message::User(UserMessage {
                content: UserContent::Blocks(blocks),
                ..
            }) => {
                let text = blocks
                    .iter()
                    .filter_map(|b| match b {
                        InputContent::Text(t) => Some(t.text.as_str()),
                        InputContent::Image(_) => None,
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                if !text.is_empty() {
                    self.items.push(Item::User(text));
                }
            }
            Message::Assistant(a) => {
                // last_usage/last_reply track the whole message's joined text
                // (matches `on_message_end`), independent
                // of how many `Item`s its content renders as below.
                let full_text = assistant_text(a);
                if !full_text.trim().is_empty() {
                    self.last_usage = Some(a.usage.clone());
                    self.last_reply = Some(full_text);
                }
                for content in &a.content {
                    match content {
                        AssistantContent::Thinking(t) => {
                            if !t.thinking.trim().is_empty() {
                                let item = self.make_thinking_item(&t.thinking);
                                self.items.push(item);
                            }
                        }
                        AssistantContent::Text(t) => {
                            if !t.text.trim().is_empty() {
                                self.push_assistant(markdown::render(&t.text));
                            }
                        }
                        AssistantContent::ToolCall(tc) => {
                            self.stash_tool_call(&tc.id, &tc.name, &tc.arguments);
                            if let Some(item) =
                                self.classify_tool_call_item(&tc.name, &tc.arguments)
                            {
                                self.items.push(item);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Message::ToolResult(trm) => {
                for call in nested {
                    self.on_nested_call(call);
                }
                let output = result_text(&trm.content);
                if trm.tool_name == "ask_user" && !trm.is_error {
                    let meta = self.take_pending_tool(&trm.tool_call_id, &trm.tool_name);
                    let pairs = parse_ask_result_pairs(&output);
                    if !pairs.is_empty() {
                        self.ledger.push(LedgerEntry {
                            tool_name: trm.tool_name.clone(),
                            label: meta.label,
                            is_error: false,
                            summary: Some(format!(
                                "{} {}",
                                pairs.len(),
                                if pairs.len() == 1 {
                                    "answer"
                                } else {
                                    "answers"
                                }
                            )),
                        });
                        if matches!(
                            self.items.last(),
                            Some(Item::Tool { label }) if label.starts_with("ask_user")
                        ) {
                            self.items.pop();
                        }
                        self.items.push(Item::AskReceipt { pairs });
                        return;
                    }
                }
                let mut summary = result_summary_with_details(
                    &trm.tool_name,
                    &output,
                    &trm.content,
                    trm.details.as_ref(),
                    trm.is_error,
                );
                let meta = self.take_pending_tool(&trm.tool_call_id, &trm.tool_name);
                if !trm.is_error {
                    if let Some(range) = meta.range {
                        if let Some(s) = summary.as_mut() {
                            s.push_str(" · ");
                            s.push_str(&range);
                        }
                    }
                }
                self.ledger.push(LedgerEntry {
                    tool_name: trm.tool_name.clone(),
                    label: meta.label.clone(),
                    is_error: trm.is_error,
                    summary: summary.clone(),
                });
                let fallback_desc = meta
                    .skill_name
                    .as_deref()
                    .and_then(|name| self.skill_descriptions.get(name))
                    .map(String::as_str);
                if let Some(item) = tool_result_item(
                    &trm.tool_name,
                    output,
                    trm.is_error,
                    summary,
                    &meta.label,
                    meta.bash_command,
                    meta.read_path,
                    meta.read_offset,
                    fallback_desc,
                    trm.details.as_ref(),
                ) {
                    self.items.push(item);
                }
            }
            _ => {}
        }
    }

    /// Autocomplete matches for `input`: built-in commands first, then any
    /// non-colliding skill `/<name>` commands (when enabled). Owned so it can mix
    /// the static built-in table with the App-owned skill list.
    pub fn command_matches(&self, input: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = commands::matching(input)
            .into_iter()
            .map(|(n, d)| (n.to_string(), d.to_string()))
            .collect();
        if self.enable_skill_commands {
            let needle = input.to_ascii_lowercase();
            for (name, desc) in &self.skill_commands {
                if name.starts_with(&needle) {
                    out.push((name.clone(), desc.clone()));
                }
            }
        }
        out
    }

    /// Whether the command-autocomplete popup is currently showing.
    pub fn popup_open(&self) -> bool {
        self.mode.is_normal()
            && !self.cmd_dismissed
            && commands::is_command_prefix(&self.editor.text())
            && !self.command_matches(&self.editor.text()).is_empty()
    }

    /// Whether the `@file` autocomplete popup is currently showing.
    pub fn mention_open(&self) -> bool {
        self.mode.is_normal()
            && !self.mention_dismissed
            && self.mention.as_ref().is_some_and(|m| !m.matches.is_empty())
    }

    /// Models matching the picker filter (all when the query is empty). Filtering
    /// runs through the shared [`ListSelect`] in [`MatchMode::Substring`] over each
    /// model's `"<id> <provider>"` — the same membership as the old
    /// `id || provider` substring test, keeping the models-list input order.
    pub fn picker_matches(&self) -> Vec<&Model> {
        self.model_pick
            .matches(
                &self.models,
                |m| format!("{} {}", m.id, m.provider).into(),
                self.models.len(),
            )
            .into_iter()
            .map(|(m, _)| m)
            .collect()
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        // Any key other than a bare Ctrl-C disarms the quit-confirmation.
        if !(key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c')) {
            self.ctrl_c_armed = false;
        } else if self.is_compacting() {
            self.mode = Mode::Normal;
            self.promote_pending_ask();
            return Action::CancelCompaction;
        }
        // Read-only overlays must never hide the active turn's interrupt.
        // Ask and PlanGate retain their explicit Ctrl-C dismissal contracts.
        if self.is_streaming()
            && matches!(
                self.mode,
                Mode::ModelPicker | Mode::ProtocolPicker(_) | Mode::Ledger | Mode::Tasks
            )
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == KeyCode::Char('c')
        {
            self.turn_aborted = true;
            self.mode = Mode::Normal;
            self.promote_pending_ask();
            return Action::Abort;
        }
        match self.mode {
            Mode::Normal => self.on_key_normal(key),
            Mode::ModelPicker => self.on_key_picker(key),
            Mode::ProtocolPicker(_) => self.on_protocol_key(key),
            Mode::Ledger => self.on_key_ledger(key),
            Mode::Tasks => self.on_key_tasks(key),
            Mode::PlanGate(_) => self.on_key_plan_gate(key),
            Mode::Ask(_) => self.on_key_ask(key),
            Mode::Held(_) => self.on_held_key(key),
        }
    }

    /// Insert bracketed-paste text atomically (embedded newlines do not submit).
    pub fn on_paste(&mut self, text: &str) -> Action {
        if !self.mode.is_normal() {
            return Action::None;
        }
        self.editor.insert_str(text);
        self.cmd_dismissed = false;
        self.cmd_selected.reset();
        self.refresh_mention()
    }

    fn on_key_normal(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let popup = self.popup_open();
        let mention = self.mention_open();
        match key.code {
            // Ctrl-D: quit only when the editor is empty; otherwise delete-forward.
            KeyCode::Char('d') if ctrl => {
                if self.editor.is_empty() {
                    Action::Quit
                } else {
                    self.editor.delete();
                    self.refresh_mention()
                }
            }
            // Ctrl-C: abort a turn, else clear the draft, else (empty) confirm-quit.
            KeyCode::Char('c') if ctrl => {
                if self.is_streaming() {
                    self.turn_aborted = true;
                    Action::Abort
                } else if !self.editor.is_empty() {
                    self.editor.clear();
                    self.cmd_dismissed = false;
                    self.mention = None;
                    Action::None
                } else if self.disable_ctrl_c_quit {
                    // Quit-on-Ctrl-C is disabled (embedder-set): never exit. Point
                    // the user at Ctrl-D once (reusing the arm latch so a repeated
                    // Ctrl-C doesn't spam the hint).
                    if !self.ctrl_c_armed {
                        self.ctrl_c_armed = true;
                        self.items.push(Item::System(
                            "Ctrl-C won't exit — press Ctrl-D to quit".to_string(),
                        ));
                    }
                    Action::None
                } else if self.ctrl_c_armed {
                    Action::Quit
                } else {
                    self.ctrl_c_armed = true;
                    self.items
                        .push(Item::System("press Ctrl-C again to exit".to_string()));
                    Action::None
                }
            }
            KeyCode::Char('p') if ctrl && self.is_compacting() => self.refuse_during_compaction(),
            KeyCode::Char('p') if ctrl => self.cycle_model(),
            KeyCode::Char('o') if ctrl => {
                self.expand_tools = !self.expand_tools;
                Action::None
            }
            KeyCode::BackTab if self.is_compacting() => self.refuse_during_compaction(),
            KeyCode::BackTab => self.toggle_agent_mode(),
            KeyCode::Char('v') if ctrl => Action::Paste,
            KeyCode::Esc => {
                if popup {
                    self.cmd_dismissed = true;
                    Action::None
                } else if mention {
                    self.mention_dismissed = true;
                    Action::None
                } else if self.focused_subagent.is_some() {
                    // Clear sub-agent focus (the footer steering target) back to
                    // the parent.
                    self.focused_subagent = None;
                    Action::None
                } else if self.is_compacting() {
                    Action::CancelCompaction
                } else if self.is_streaming() {
                    self.turn_aborted = true;
                    Action::Abort
                } else {
                    Action::None
                }
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                // Transcript history lives in the terminal's native primary-screen
                // scrollback now (the inline dock owns only the composer), so the
                // terminal/host handles paging; sawyer no longer scrolls itself.
                Action::None
            }
            KeyCode::Tab if mention => {
                self.complete_mention();
                Action::None
            }
            KeyCode::Tab if popup => {
                self.complete_command();
                Action::None
            }
            // File and command completion take priority over queueing.
            KeyCode::Tab if self.is_streaming() || self.is_compacting() => {
                if !self.editor.text().trim().is_empty() {
                    let text = self.take_draft();
                    self.queued.push(text);
                }
                Action::None
            }
            KeyCode::Enter if alt || shift => {
                self.editor.insert_newline();
                Action::None
            }
            KeyCode::Enter => self.submit(),
            KeyCode::Up if mention => {
                if let Some(m) = self.mention.as_mut() {
                    m.selected = m.selected.saturating_sub(1);
                }
                Action::None
            }
            KeyCode::Down if mention => {
                if let Some(m) = self.mention.as_mut() {
                    let max = m.matches.len().saturating_sub(1);
                    m.selected = (m.selected + 1).min(max);
                }
                Action::None
            }
            KeyCode::Up if popup => {
                self.cmd_selected.up();
                Action::None
            }
            KeyCode::Down if popup => {
                let n = self.command_matches(&self.editor.text()).len();
                self.cmd_selected.down(n);
                Action::None
            }
            KeyCode::Up => {
                if !self.editor.move_visual_up(self.composer_width) && self.editor.history_prev() {
                    // Browsing history suppresses the autocomplete popup so a
                    // recalled `/command` stays plain editable text and Up keeps
                    // walking back instead of getting stuck on the menu. Editing
                    // (insert/backspace) clears the flag and reopens the popup.
                    self.cmd_dismissed = true;
                }
                self.refresh_mention()
            }
            KeyCode::Down => {
                if !self.editor.move_visual_down(self.composer_width) && self.editor.history_next()
                {
                    self.cmd_dismissed = true;
                }
                self.refresh_mention()
            }
            // Word navigation: Alt/Ctrl-arrows + Alt-B/F.
            KeyCode::Left if alt || ctrl => {
                self.editor.move_word_left();
                Action::None
            }
            KeyCode::Right if alt || ctrl => {
                self.editor.move_word_right();
                Action::None
            }
            KeyCode::Char('b') if ctrl && self.is_streaming() => Action::Background,
            KeyCode::Char('b') if alt => {
                self.editor.move_word_left();
                Action::None
            }
            KeyCode::Char('f') if alt => {
                self.editor.move_word_right();
                Action::None
            }
            KeyCode::Char('d') if alt => {
                self.editor.delete_word_forward();
                self.refresh_mention()
            }
            KeyCode::Left => {
                self.editor.move_left();
                self.refresh_mention()
            }
            KeyCode::Right => {
                self.editor.move_right();
                self.refresh_mention()
            }
            KeyCode::Home => {
                self.editor.home();
                Action::None
            }
            KeyCode::End => {
                self.editor.end();
                Action::None
            }
            // Ctrl-A cycles drill-lane focus across the running fleet when one is live;
            // with no running sub-agent it falls through to emacs beginning-of-line below.
            KeyCode::Char('a') if ctrl && self.has_running_subagents() => {
                self.cycle_focus();
                Action::None
            }
            KeyCode::Char('a') if ctrl => {
                self.editor.home();
                Action::None
            }
            KeyCode::Char('e') if ctrl => {
                self.editor.end();
                Action::None
            }
            KeyCode::Char('k') if ctrl => {
                self.editor.kill_to_end();
                Action::None
            }
            KeyCode::Char('u') if ctrl => {
                self.editor.kill_to_start();
                self.refresh_mention()
            }
            KeyCode::Char('w') if ctrl => {
                self.editor.kill_word();
                self.cmd_selected.reset();
                self.refresh_mention()
            }
            KeyCode::Char('y') if ctrl => {
                self.editor.yank();
                self.refresh_mention()
            }
            KeyCode::Char('y') if alt => {
                self.editor.yank_pop();
                self.refresh_mention()
            }
            KeyCode::Char('z') if ctrl => {
                self.editor.undo();
                self.cmd_dismissed = false;
                self.refresh_mention()
            }
            KeyCode::Char('r') if ctrl => {
                self.editor.redo();
                self.refresh_mention()
            }
            // Backspace on an empty editor with chips queued pops the most-recent chip
            // back into the editor for editing (M9). A normal Backspace on an empty editor
            // is a no-op, so this shadows nothing; with any draft present it falls through
            // to the delete-left arm below.
            KeyCode::Backspace if self.editor.is_empty() && !self.queued.is_empty() => {
                if let Some(text) = self.queued.pop() {
                    self.editor.set_text(&text); // cursor lands at end (set_text)
                    return self.refresh_mention();
                }
                Action::None
            }
            // Option+Delete arrives as Backspace+ALT (legacy `\x1b\x7f` / kitty
            // `\x1b[127;3u`); mirror the Ctrl-W kill-word binding. Sits below the
            // chip-pop arm so an empty editor still pops a queued chip.
            KeyCode::Backspace if alt => {
                self.editor.kill_word();
                self.cmd_selected.reset();
                self.refresh_mention()
            }
            KeyCode::Backspace => {
                self.editor.backspace();
                self.cmd_dismissed = false;
                self.cmd_selected.reset();
                self.refresh_mention()
            }
            KeyCode::Delete => {
                self.editor.delete();
                self.refresh_mention()
            }
            KeyCode::Char(c) => {
                self.editor.insert_char(c);
                self.cmd_dismissed = false;
                self.cmd_selected.reset();
                self.mention_dismissed = false;
                self.refresh_mention()
            }
            _ => Action::None,
        }
    }

    fn on_key_picker(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.promote_pending_ask();
                Action::None
            }
            KeyCode::Up => {
                self.model_pick.up();
                Action::None
            }
            KeyCode::Down => {
                let n = self.picker_matches().len();
                self.model_pick.down(n);
                Action::None
            }
            KeyCode::Enter => {
                let matches = self.picker_matches();
                let chosen = matches
                    .get(self.model_pick.selected_index(matches.len()))
                    .map(|m| (*m).clone());
                self.mode = Mode::Normal;
                let action = match chosen {
                    Some(model) => self.apply_model(model),
                    None => Action::None,
                };
                self.promote_pending_ask();
                action
            }
            KeyCode::Backspace => {
                self.model_pick.backspace();
                Action::None
            }
            KeyCode::Char(c) => {
                self.model_pick.type_char(c);
                Action::None
            }
            _ => Action::None,
        }
    }

    /// Stash a tool call's label, ranged-read range, and bash command keyed by
    /// `tool_call_id` for later lookup when the tool result arrives.
    fn stash_tool_call(&mut self, tool_call_id: &str, tool_name: &str, args: &serde_json::Value) {
        let label = format_tool_call(tool_name, args, &self.cwd_path);
        let range = (tool_name == "read").then(|| read_range(args)).flatten();
        let read_path = (tool_name == "read")
            .then(|| {
                args.get("path")
                    .and_then(|v| v.as_str())
                    .map(|p| rel_path(&super::sanitize::for_display(p), &self.cwd_path))
            })
            .flatten();
        let read_offset = if tool_name == "read" {
            args.get("offset")
                .and_then(serde_json::Value::as_u64)
                .map(|o| o.max(1) as usize)
                .unwrap_or(1)
        } else {
            1
        };
        let skill_name = (tool_name == "open_skill")
            .then(|| {
                args.get("name")
                    .or_else(|| args.get("skill"))
                    .and_then(|v| v.as_str())
                    .map(|s| oneline(&super::sanitize::for_display(s)))
                    .filter(|s| !s.is_empty())
            })
            .flatten();
        let bash_command = (tool_name == "bash")
            .then(|| {
                args.get("command")
                    .and_then(|v| v.as_str())
                    .map(|cmd| oneline(&super::sanitize::for_display(cmd)))
            })
            .flatten();
        if tool_name == "bash" {
            let desc = super::tool_format::call_description(args).or_else(|| {
                args.get("description")
                    .and_then(|v| v.as_str())
                    .map(|d| oneline(&super::sanitize::for_display(d)))
                    .filter(|s| !s.is_empty())
            });
            if let Some(desc) = desc {
                self.job_descriptions.insert(tool_call_id.to_string(), desc);
            }
        }
        self.pending_tools.insert(
            tool_call_id.to_string(),
            PendingToolMeta {
                label,
                range,
                bash_command,
                read_path,
                read_offset,
                skill_name,
                nested: Vec::new(),
            },
        );
    }

    /// The generic (non-`present_plan`/`ask_user`) transcript item for a
    /// tool call: a diff for `edit`/`write`, a plain `⏺ <label>` line for most
    /// other tools, or nothing for a collapsible file-content tool (whose result
    /// folds into a single line at End). Shared by the live `ToolExecutionStart`
    /// handler and `seed_message`. `present_plan`/`ask_user` are
    /// deliberately **not** replayed as their special widgets when resuming —
    /// see `seed_message`'s doc comment.
    fn classify_tool_call_item(&self, tool_name: &str, args: &serde_json::Value) -> Option<Item> {
        if let Some((path, old, new)) = diff_from_args(tool_name, args, &self.cwd_path) {
            let label = super::tool_format::call_description(args)
                .map(|text| format!("{tool_name} {text}"));
            Some(Item::Diff {
                label,
                path,
                old,
                new,
            })
        } else if let Some(code) = args["code"]
            .as_str()
            .filter(|_| super::tool_format::is_script(tool_name))
        {
            Some(Item::Script {
                label: format_tool_call(tool_name, args, &self.cwd_path),
                code: code.to_owned(),
            })
        } else if !is_collapsible_tool(tool_name) {
            Some(Item::Tool {
                label: format_tool_call(tool_name, args, &self.cwd_path),
            })
        } else {
            None
        }
    }

    /// Record a state of a nested call under its parent call. The run gives
    /// it after the start of the parent call, and before its end.
    pub fn on_nested_call(&mut self, call: &NestedToolCall) {
        let row = NestedRow {
            id: call.tool_call_id.clone(),
            label: format_tool_call(&call.tool_name, &call.args, &self.cwd_path),
            status: call.status,
            state: call.state_text(),
        };
        let Some(parent) = self.pending_tools.get_mut(&call.parent_tool_call_id) else {
            return;
        };
        match parent.nested.iter_mut().find(|old| old.id == row.id) {
            Some(old) => *old = row,
            None => parent.nested.push(row),
        }
    }

    /// The child rows of the call `meta`, as one group. The group has the
    /// label of its call as its head, unless `under_row` is true and the
    /// last row of the transcript is the row of that call. Two calls can run
    /// at the same time, so the rows of a call are not always under its row.
    fn nested_group(&self, meta: &PendingToolMeta, calls: Vec<NestedRow>, under_row: bool) -> Item {
        let under_row = under_row
            && matches!(
                self.items.last(),
                Some(Item::Script { label, .. } | Item::Tool { label }) if *label == meta.label
            );
        Item::NestedCalls {
            parent: (!under_row).then(|| meta.label.clone()),
            calls,
        }
    }

    /// The child rows of a call that ended, above the row of its result.
    fn push_nested_calls(&mut self, meta: &PendingToolMeta, calls: Vec<NestedRow>) {
        if !calls.is_empty() {
            let group = self.nested_group(meta, calls, true);
            self.items.push(group);
        }
    }

    /// The child rows of each tool call that runs now: one group for each
    /// call, in the order of the ids of the calls. Two scripts can run at
    /// the same time. Then each group has the label of its call.
    pub fn live_nested_items(&self) -> Vec<Item> {
        if self.active_turn.is_none() {
            return Vec::new();
        }
        let mut parents: Vec<_> = self
            .pending_tools
            .iter()
            .filter(|(_, meta)| !meta.nested.is_empty())
            .collect();
        parents.sort_by(|a, b| a.0.cmp(b.0));
        let alone = parents.len() == 1;
        parents
            .into_iter()
            .map(|(_, meta)| self.nested_group(meta, meta.nested.clone(), alone))
            .collect()
    }

    /// Remove and return the stashed start-time metadata for `tool_call_id`.
    /// Fall back to `tool_name` when no matching start event was recorded.
    /// The call ended: its child rows go into the transcript, above the row
    /// of its result.
    fn take_pending_tool(&mut self, tool_call_id: &str, tool_name: &str) -> PendingToolMeta {
        let mut meta = self
            .pending_tools
            .remove(tool_call_id)
            .unwrap_or_else(|| PendingToolMeta {
                label: tool_name.to_string(),
                range: None,
                bash_command: None,
                read_path: None,
                read_offset: 1,
                skill_name: None,
                nested: Vec::new(),
            });
        let calls = std::mem::take(&mut meta.nested);
        self.push_nested_calls(&meta, calls);
        meta
    }

    /// The ledger entries visible under the current [`App::ledger_fail_only`]
    /// filter (all entries, or only failures). Shared by [`App::on_key_ledger`]
    /// (count + selected) and `view::draw_ledger`.
    pub fn ledger_matches(&self) -> Vec<&LedgerEntry> {
        self.ledger
            .iter()
            .filter(|e| !self.ledger_fail_only || e.is_error)
            .collect()
    }

    /// Key handling for the `/ledger` overlay ([`Mode::Ledger`]): navigate the
    /// audit list, toggle the fail-only filter (`f`), copy the highlighted entry's
    /// label into the editor (Enter), or close (Esc).
    fn on_key_ledger(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.promote_pending_ask();
                Action::None
            }
            KeyCode::Up => {
                self.ledger_selected.up();
                Action::None
            }
            KeyCode::Down => {
                let n = self.ledger_matches().len();
                self.ledger_selected.down(n);
                Action::None
            }
            KeyCode::Char('f') => {
                self.ledger_fail_only = !self.ledger_fail_only;
                self.ledger_selected.reset();
                Action::None
            }
            KeyCode::Enter => {
                let label = {
                    let e = self.ledger_matches();
                    e.get(self.ledger_selected.clamped(e.len()))
                        .map(|x| x.label.clone())
                };
                self.mode = Mode::Normal;
                self.promote_pending_ask();
                if let Some(l) = label {
                    self.editor.set_text(&l);
                }
                Action::None
            }
            _ => Action::None,
        }
    }

    /// Return all currently running background shell jobs and active sub-agents.
    pub fn active_tasks(&self) -> Vec<ActiveTask<'_>> {
        let mut tasks: Vec<ActiveTask<'_>> =
            self.running_jobs.iter().map(ActiveTask::Job).collect();
        tasks.extend(
            self.subagents
                .iter()
                .filter(|agent| !agent.status.is_terminal())
                .map(ActiveTask::Subagent),
        );
        tasks
    }

    /// Return the total count of running shell jobs and active sub-agents.
    pub fn active_task_count(&self) -> usize {
        self.running_jobs.len()
            + self
                .subagents
                .iter()
                .filter(|agent| !agent.status.is_terminal())
                .count()
    }

    /// Resolve a background job's description from its tool call, falling back to command text.
    pub fn job_description(&self, call_id: &str, fallback_command: &str) -> String {
        if let Some(desc) = self.job_descriptions.get(call_id) {
            if !desc.trim().is_empty() {
                return desc.clone();
            }
        }
        oneline(&super::sanitize::for_display(fallback_command))
    }

    /// Parse a short summary stat (such as test counts) for a completed shell job.
    pub fn job_result_summary(status: &str, output: &str) -> Option<String> {
        if status == "succeeded" {
            Some(bash_success_summary(output))
        } else {
            None
        }
    }

    /// Strip trailing bash exit status text already shown in the job card header and footer.
    pub fn clean_job_output(status: &str, output: &str) -> String {
        if matches!(status, "failed" | "timed_out" | "cancelled") {
            strip_bash_status(output)
        } else {
            output.to_string()
        }
    }

    /// Key handling for the running `/tasks` workbench ([`Mode::Tasks`]).
    fn on_key_tasks(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.mode = Mode::Normal;
                self.promote_pending_ask();
                Action::None
            }
            KeyCode::Char('c') if ctrl => {
                self.mode = Mode::Normal;
                self.promote_pending_ask();
                Action::None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.tasks_selected.up();
                Action::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let n = self.active_task_count();
                self.tasks_selected.down(n);
                Action::None
            }
            KeyCode::Char('x') | KeyCode::Delete | KeyCode::Backspace => {
                let tasks = self.active_tasks();
                let selected = tasks
                    .get(self.tasks_selected.clamped(tasks.len()))
                    .map(|task| match task {
                        ActiveTask::Job(job) => {
                            let handle = if job.short_id.is_empty() {
                                job.id.clone()
                            } else {
                                job.short_id.clone()
                            };
                            (handle, false)
                        }
                        ActiveTask::Subagent(agent) => (agent.id.clone(), true),
                    });
                match selected {
                    Some((id, is_subagent)) => Action::CancelTask { id, is_subagent },
                    None => Action::None,
                }
            }
            KeyCode::Enter => {
                let tasks = self.active_tasks();
                let selected = tasks
                    .get(self.tasks_selected.clamped(tasks.len()))
                    .map(|task| match task {
                        ActiveTask::Job(job) => {
                            let handle = if job.short_id.is_empty() {
                                job.id.clone()
                            } else {
                                job.short_id.clone()
                            };
                            (handle, false)
                        }
                        ActiveTask::Subagent(agent) => (agent.id.clone(), true),
                    });
                self.mode = Mode::Normal;
                self.promote_pending_ask();
                match selected {
                    Some((id, is_subagent)) => Action::InspectTask { id, is_subagent },
                    None => Action::None,
                }
            }
            _ => Action::None,
        }
    }

    /// Keys while the plan-gate chooser is up. Modal: `1` approves, `2`/Ctrl-G
    /// opens the plan in $EDITOR, `3`/Esc keeps planning; Ctrl-C dismisses too
    /// (it must never quit from the gate — a reflexive interrupt should land on
    /// "keep planning", not exit). All other keys are ignored.
    fn on_key_plan_gate(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('1') if !ctrl => self.approve_plan(),
            KeyCode::Char('2') if !ctrl => self.request_plan_edit(),
            KeyCode::Char('g') if ctrl => self.request_plan_edit(),
            KeyCode::Char('3') if !ctrl => self.dismiss_plan_gate(),
            KeyCode::Esc => self.dismiss_plan_gate(),
            KeyCode::Char('c') if ctrl => self.dismiss_plan_gate(),
            _ => Action::None,
        }
    }

    /// Request that the shell open the gated plan in `$EDITOR`.
    fn request_plan_edit(&mut self) -> Action {
        if self.mode.is_plan_gate() {
            Action::EditPlan
        } else {
            Action::None
        }
    }

    /// Fold a key press into the `ask_user` panel. On submit/dismiss the
    /// blocked tool is resolved through the broker (the turn then continues) and
    /// the panel closes; a short notice records what was answered.
    fn on_key_ask(&mut self, key: KeyEvent) -> Action {
        // Windows only: elsewhere the answer arrives as `Event::Paste`.
        if cfg!(windows) {
            if let Some(action) = self.capture_ask_answer_key(&key) {
                return action;
            }
        }
        let Mode::Ask(state) = &mut self.mode else {
            self.mode = Mode::Normal;
            return Action::None;
        };
        match state.handle_key(key) {
            super::ask::AskKey::Handled => Action::None,
            super::ask::AskKey::Submit => {
                let id = state.tool_call_id.clone();
                let outcome = state.outcome();
                let pairs = super::ask::outcome_pairs(&state.args, &outcome);
                self.resolve_ask(&id, outcome);
                self.items.push(Item::AskReceipt { pairs });
                Action::None
            }
            super::ask::AskKey::Dismiss => {
                let id = state.tool_call_id.clone();
                self.resolve_ask(&id, sawyer_tools::ask_user::AskOutcome::Dismissed);
                self.items
                    .push(Item::System("question dismissed".to_string()));
                Action::None
            }
        }
    }

    /// Capture an external ask answer when it arrives as keystrokes on Windows.
    /// Return `Some` if the key was consumed.
    fn capture_ask_answer_key(&mut self, key: &KeyEvent) -> Option<Action> {
        use super::ask::ANSWER_SENTINEL;
        const MAX_CAPTURE: usize = 64 * 1024;
        let Mode::Ask(state) = &mut self.mode else {
            return None;
        };
        let ch = match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => Some(c),
            KeyCode::Enter => Some('\n'),
            _ => None,
        };
        let Some(buf) = state.capture.as_mut() else {
            if ch == Some('\u{200b}') {
                state.capture = Some(String::from('\u{200b}'));
                return Some(Action::None);
            }
            return None;
        };
        let Some(c) = ch else {
            state.capture = None;
            return None;
        };
        buf.push(c);
        let diverged = if buf.len() <= ANSWER_SENTINEL.len() {
            !ANSWER_SENTINEL.starts_with(buf.as_str())
        } else {
            !buf.starts_with(ANSWER_SENTINEL)
        };
        if diverged || buf.len() > MAX_CAPTURE {
            state.capture = None;
            return None;
        }
        if let Some((tool_call_id, outcome)) = super::ask::parse_answer_paste(buf) {
            let matches = state.tool_call_id == tool_call_id;
            state.capture = None;
            if matches {
                self.answer_ask_external(outcome);
            }
        }
        Some(Action::None)
    }

    /// Deliver an outcome to the blocked `ask_user` tool and advance to the next
    /// queued question, if any.
    fn resolve_ask(&mut self, tool_call_id: &str, outcome: sawyer_tools::ask_user::AskOutcome) {
        if let Some(broker) = &self.ask_broker {
            broker.resolve(tool_call_id, outcome);
        }
        self.mode = Mode::Normal;
        self.promote_pending_ask();
    }

    /// Open `state` in [`Mode::Ask`] if idle, or queue it in [`App::pending_asks`].
    /// If an ask with the same `tool_call_id` is already tracked, update it in place.
    fn open_or_queue_ask(&mut self, state: AskState) {
        if let Mode::Ask(active) = &mut self.mode {
            if active.tool_call_id == state.tool_call_id {
                let capture = active.capture.take();
                let mut next = state;
                next.capture = capture;
                **active = next;
                return;
            }
        }
        if let Some(existing) = self
            .pending_asks
            .iter_mut()
            .find(|queued| queued.tool_call_id == state.tool_call_id)
        {
            let capture = existing.capture.take();
            let mut next = state;
            next.capture = capture;
            *existing = next;
            return;
        }
        if self.mode.is_normal() {
            self.mode = Mode::Ask(Box::new(state));
        } else {
            self.pending_asks.push_back(state);
        }
    }

    /// Handle a foreground or background `ask_user` opening through [`AskBroker`].
    pub fn on_ask_opened(
        &mut self,
        id: String,
        resolved: sawyer_tools::ask_user::ResolvedAskArgs,
        raw_args: serde_json::Value,
    ) {
        let state = AskState::from_resolved(id, resolved, raw_args);
        self.open_or_queue_ask(state);
    }

    /// Remove a cancelled `ask_user` batch from the open panel or pending queue.
    pub fn on_ask_cancelled(&mut self, id: &str) {
        if self
            .mode
            .ask()
            .is_some_and(|state| state.tool_call_id == id)
        {
            self.mode = Mode::Normal;
            self.promote_pending_ask();
            return;
        }
        self.pending_asks.retain(|state| state.tool_call_id != id);
    }

    /// Show the next queued `ask_user` panel if the UI is back in [`Mode::Normal`].
    pub fn promote_pending_ask(&mut self) {
        if self.mode.is_normal() {
            if let Some(next) = self.pending_asks.pop_front() {
                self.mode = Mode::Ask(Box::new(next));
            }
        }
    }

    /// Dismiss all open and queued `ask_user` panels (called on session reset).
    pub fn clear_asks(&mut self) {
        if let Some(broker) = &self.ask_broker {
            broker.dismiss_all();
        }
        self.pending_asks.clear();
        if self.mode.is_ask() {
            self.mode = Mode::Normal;
        }
    }

    /// Resolve the open ask from an external answer paste.
    /// Return `false` if no ask is open.
    pub fn answer_ask_external(&mut self, outcome: sawyer_tools::ask_user::AskOutcome) -> bool {
        let Mode::Ask(state) = &self.mode else {
            return false;
        };
        let id = state.tool_call_id.clone();
        let dismissed = matches!(outcome, sawyer_tools::ask_user::AskOutcome::Dismissed);
        let pairs = super::ask::outcome_pairs(&state.args, &outcome);
        self.resolve_ask(&id, outcome);
        if dismissed {
            self.items
                .push(Item::System("question dismissed".to_string()));
        } else {
            self.items.push(Item::AskReceipt { pairs });
        }
        true
    }

    /// `[1] approve & build`: leave plan mode and hand the shell the approval
    /// prompt for the build turn.
    fn approve_plan(&mut self) -> Action {
        if self.is_streaming() {
            return Action::None;
        }
        let Mode::PlanGate(plan) = std::mem::replace(&mut self.mode, Mode::Normal) else {
            return Action::None;
        };
        self.promote_pending_ask();
        self.agent_mode = AgentMode::Normal;
        self.queued_held = false;
        self.items.push(Item::Notice {
            text: "● plan approved — build mode, executing".to_string(),
            tone: NoticeTone::Calm,
        });
        Action::ApprovePlan(approval_prompt(&plan))
    }

    /// `[3] keep planning` / Esc / Ctrl-C: close the chooser and stay in plan mode.
    fn dismiss_plan_gate(&mut self) -> Action {
        self.mode = Mode::Normal;
        self.promote_pending_ask();
        self.items.push(Item::Notice {
            text: "◇ keep planning — type feedback, or shift+tab to build".to_string(),
            tone: NoticeTone::Calm,
        });
        Action::PlanGateDismissed
    }

    /// Open [`Mode::PlanGate`] at `PromptDone` if a staged plan is ready.
    /// Return `true` when the gate opens so the caller skips queued follow-ups.
    pub fn on_prompt_done_plan_gate(&mut self) -> bool {
        let Some(plan) = self.staged_plan.take() else {
            return false;
        };
        if self.turn_aborted || self.agent_mode != AgentMode::Plan {
            return false;
        }
        if !self.mode.is_normal() {
            self.items.push(Item::Notice {
                text: "plan ready — review it above; approve by switching to build mode \
                       (shift+tab)"
                    .to_string(),
                tone: NoticeTone::Calm,
            });
            return false;
        }
        if !self.queued.is_empty() {
            self.queued_held = true;
        }
        self.turn_aborted = false;
        self.mode = Mode::PlanGate(plan);
        true
    }

    /// Replace the input with the highlighted command name (+ trailing space).
    fn complete_command(&mut self) {
        let matches = self.command_matches(&self.editor.text());
        let idx = self.cmd_selected.clamped(matches.len());
        if let Some((name, _)) = matches.get(idx).or_else(|| matches.first()) {
            self.editor.set_text(&format!("{name} "));
        }
    }

    // --- `@file` autocomplete ---

    /// The active `@mention` on the cursor's line: `(at_col, query)`. A mention
    /// is the run from a `@` back-to a whitespace boundary, up to the cursor.
    fn active_mention(&self) -> Option<(usize, String)> {
        let (row, col) = self.editor.cursor();
        let line = self.editor.lines().get(row)?;
        let chars: Vec<char> = line.chars().collect();
        if col > chars.len() {
            return None;
        }
        // Walk back from the cursor to the nearest `@`, stopping at whitespace.
        let mut i = col;
        while i > 0 {
            let c = chars[i - 1];
            if c == '@' {
                let query: String = chars[i..col].iter().collect();
                return Some((i - 1, query));
            }
            if c.is_whitespace() {
                return None;
            }
            i -= 1;
        }
        None
    }

    /// Recompute the `@file` popup against the current editor state.
    /// Request a background directory walk the first time an `@` mention opens.
    fn refresh_mention(&mut self) -> Action {
        let Some((at_col, query)) = self.active_mention() else {
            self.mention = None;
            return Action::None;
        };
        let paths = match &self.file_index {
            FileIndex::Unloaded => {
                self.file_index = FileIndex::Loading;
                self.mention = None;
                return Action::LoadFileIndex;
            }
            FileIndex::Loading => {
                self.mention = None;
                return Action::None;
            }
            FileIndex::Ready(paths) => paths,
        };
        let matches: Vec<MentionMatch> = list_select::rank_indices(
            paths,
            &query,
            MatchMode::Subsequence,
            |p| p.as_str().into(),
            8,
        )
        .into_iter()
        .map(|(i, hit)| MentionMatch {
            path: paths[i].clone(),
            positions: hit.positions,
        })
        .collect();
        let selected = self
            .mention
            .as_ref()
            .map(|m| m.selected.min(matches.len().saturating_sub(1)))
            .unwrap_or(0);
        self.mention = Some(Mention {
            at_col,
            matches,
            selected,
        });
        Action::None
    }

    /// Replace the active `@mention` token with the highlighted path.
    fn complete_mention(&mut self) {
        let Some(m) = self.mention.as_ref() else {
            return;
        };
        let Some(entry) = m.matches.get(m.selected).or_else(|| m.matches.first()) else {
            return;
        };
        let path = entry.path.clone();
        let (row, col) = self.editor.cursor();
        let Some(line) = self.editor.lines().get(row) else {
            return;
        };
        let chars: Vec<char> = line.chars().collect();
        // Rebuild the line: keep everything except the `@token`, insert `@path`.
        let before: String = chars[..m.at_col].iter().collect();
        let after: String = chars[col.min(chars.len())..].iter().collect();
        // Directories keep the cursor adjacent (no trailing space) to keep typing.
        let trailing = if path.ends_with('/') { "" } else { " " };
        let mut rebuilt = self.editor.lines().to_vec();
        rebuilt[row] = format!("{before}@{path}{trailing}{after}");
        let joined = rebuilt.join("\n");
        self.editor.set_text(&joined);
        self.mention = None;
        self.mention_dismissed = false;
    }

    /// Collect `@file` mentions in `text` (whitespace-delimited `@…` tokens).
    fn extract_mentions(text: &str) -> Vec<String> {
        text.split_whitespace()
            .filter_map(|tok| tok.strip_prefix('@'))
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Record the draft and close both completion menus before dispatch.
    fn take_draft(&mut self) -> String {
        let text = self.editor.text().trim().to_string();
        if !text.is_empty() {
            self.editor.push_history(text.clone());
        }
        self.editor.clear();
        self.cmd_dismissed = false;
        self.cmd_selected.reset();
        self.mention = None;
        self.mention_dismissed = false;
        text
    }

    /// Move the first chip into the transcript after its admission receipt.
    pub fn chip_admitted(&mut self) {
        self.items.push(Item::User(self.queued.remove(0)));
    }

    /// Queue a host-delivered realtime message without touching editor or focus state.
    pub fn enqueue_host_message(
        &mut self,
        msg: super::ingress::HostMessage,
    ) -> Result<(), (String, &'static str)> {
        if msg.text.trim().is_empty() {
            return Err((msg.id, "empty message"));
        }
        if self.has_held_inputs || self.mode.is_held() {
            return Err((msg.id, "held inputs require user resolution"));
        }
        self.queued_messages.push(msg);
        Ok(())
    }

    /// Return true if any queued host message requests steering at the next tool boundary.
    pub fn has_steer_host_message(&self) -> bool {
        self.queued_messages.iter().any(|m| m.steer)
    }

    /// Drain all queued host messages in arrival order.
    pub fn take_queued_host_messages(&mut self) -> Vec<super::ingress::HostMessage> {
        std::mem::take(&mut self.queued_messages)
    }

    /// Append admitted host messages to the transcript.
    pub fn push_host_messages(&mut self, messages: Vec<super::ingress::HostMessage>) {
        self.items
            .extend(messages.into_iter().map(Item::AgentMessage));
    }

    /// Seed a first user turn programmatically from an embedder-supplied initial
    /// prompt (a host can launch `sawyer -i "<prompt>"` to kick off work in a fresh
    /// worktree). Mirrors a normal submit and
    /// returns [`Action::SendPrompt`] for the shell to run — but bypasses the
    /// editor and command parsing: the text is always a plain prompt. Empty/
    /// whitespace-only input is a no-op. `@file` mentions are still expanded by the
    /// `SendPrompt` handler, same as a typed prompt.
    pub fn seed_prompt(&mut self, text: String) -> Action {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Action::None;
        }
        Action::SendPrompt(text)
    }

    fn submit(&mut self) -> Action {
        let text = self.take_draft();
        if self.is_compacting() && text.is_empty() {
            return Action::None;
        }
        if text.is_empty() && self.pending_images.is_empty() {
            if self.has_held_inputs && !self.is_streaming() {
                return Action::ReviewHeld;
            }
            // Empty composer: if follow-up chips or host messages are banked and no
            // turn is running (for example after an aborted turn), Enter sends them.
            if !self.is_streaming()
                && (!self.queued.is_empty() || !self.queued_messages.is_empty() || self.queued_held)
            {
                return Action::FlushQueued;
            }
            return Action::None;
        }
        if let Some(cmd) = commands::parse(&text) {
            return self.run_command(cmd, &text);
        }
        if self.is_compacting() {
            self.queued.push(text);
            return Action::None;
        }
        // While "entered" into a running sub-agent (Ctrl-A focus), Enter steers
        // *that* child — not the parent. Esc exits back to the parent, where Enter
        // reverts to the prompt/parent-steer behavior below.
        if let Some((id, name)) = self
            .focused_subagent_view()
            .map(|v| (v.id.clone(), v.display_name.clone()))
        {
            self.items
                .push(Item::User(format!("\u{2937} {name}: {text}")));
            return Action::SteerSubagent { id, text };
        }
        if self.is_streaming() {
            Action::Steer(text)
        } else {
            Action::SendPrompt(text)
        }
    }

    /// Flip plan ↔ normal autonomy, push a confirmation notice, and emit the
    /// action for the shell. The shell gives the session the tool list of
    /// the new mode before the next draw. The change applies to a live run
    /// at once, so the notice is true for that run too.
    fn toggle_agent_mode(&mut self) -> Action {
        self.agent_mode = self.agent_mode.other();
        self.push_mode_notice();
        Action::ApplyAgentMode
    }

    /// The session took the tool list of the new mode.
    pub(super) fn agent_mode_applied(&mut self) {
        if self.agent_mode == AgentMode::Normal {
            // Leaving plan mode abandons any plan still awaiting the gate.
            self.staged_plan = None;
        }
    }

    fn push_mode_notice(&mut self) {
        let text = match self.agent_mode {
            AgentMode::Plan => "◇ plan mode — research only (read-only tools)".to_string(),
            AgentMode::Normal => "● build mode — full tools".to_string(),
        };
        self.items.push(Item::Notice {
            text,
            tone: NoticeTone::Calm,
        });
    }

    /// The session did not take the tool list of the new mode. The mode
    /// before the change stays, with its tools and with its staged plan.
    pub(super) fn agent_mode_refused(&mut self, reason: &str) {
        self.agent_mode = self.agent_mode.other();
        self.items
            .push(Item::Error(format!("the mode did not change: {reason}")));
        self.push_mode_notice();
    }

    /// Apply the visible reset only after the session accepted the clear.
    pub(super) fn context_cleared(&mut self, git_branch: Option<&str>) {
        self.clear_generation += 1;
        self.reset_conversation(git_branch);
        self.items.push(Item::System("context cleared".into()));
    }

    pub(super) fn new_session_opened(&mut self, git_branch: Option<&str>) {
        self.session_generation += 1;
        self.reset_conversation(git_branch);
        self.close_held();
        self.session_name = None;
        self.items.push(Item::System("new session".into()));
    }

    fn reset_conversation(&mut self, git_branch: Option<&str>) {
        self.subagents.clear();
        self.focused_subagent = None;
        self.items.clear();
        self.push_header(git_branch);
        self.last_usage = None;
        self.last_reply = None;
        self.queued.clear();
        self.queued_messages.clear();
        self.queued_held = false;
        self.staged_plan = None;
    }

    fn run_command(&mut self, cmd: Command, raw: &str) -> Action {
        match cmd {
            Command::Compact(_) if self.is_streaming() => {
                self.items.push(Item::Error(
                    "stop the current run before using /compact".into(),
                ));
                Action::None
            }
            // Session writes would invalidate the checkpoint used for the summary.
            Command::Clear
            | Command::New
            | Command::Compact(_)
            | Command::Resume
            | Command::Fork
            | Command::Name(_)
            | Command::Model(_)
            | Command::Thinking(_)
            | Command::Plan
                if self.is_compacting() =>
            {
                self.refuse_during_compaction()
            }
            Command::Plan => self.toggle_agent_mode(),
            Command::Model(None) => {
                self.mode = Mode::ModelPicker;
                self.model_pick.clear_query();
                // Highlight the active model. With an empty query the match list is
                // the models list in order, so its index == the models-list index.
                let pos = self
                    .models
                    .iter()
                    .position(|m| m.id == self.model.id)
                    .unwrap_or(0);
                self.model_pick.set_index(pos);
                // Open immediately with the current list, then refresh from the
                // daemon so a newly-added account's models appear in place.
                Action::RefreshModels
            }
            Command::Model(Some(query)) => Action::SwitchModel(query),
            Command::Thinking(arg) => match parse_thinking_arg(arg.as_deref()) {
                Ok(level) => {
                    self.thinking = level;
                    self.items
                        .push(Item::System(format!("thinking: {}", thinking_label(level))));
                    Action::SetThinking(level)
                }
                Err(e) => {
                    self.items.push(Item::Error(e));
                    Action::None
                }
            },
            Command::Clear if self.is_streaming() => {
                self.items.push(Item::Error(
                    "stop the current run before using /clear".into(),
                ));
                Action::None
            }
            Command::Clear => Action::ClearContext,
            Command::New if self.is_streaming() => {
                self.items
                    .push(Item::Error("stop the current run before using /new".into()));
                Action::None
            }
            Command::New => Action::NewSession,
            Command::Compact(instructions) => Action::Compact(instructions),
            Command::Copy => match self.last_reply.clone() {
                Some(text) => Action::CopyLast(text),
                None => {
                    self.items
                        .push(Item::System("nothing to copy yet".to_string()));
                    Action::None
                }
            },
            Command::Session => Action::SessionInfo,
            Command::Account(command) => Action::Account(command),
            Command::Context => {
                let used = self
                    .last_usage
                    .as_ref()
                    .map(|u| u.total_tokens.max(u.input + u.output))
                    .unwrap_or(0);
                let est = estimate_context(&self.items, self.model.context_window, used);
                self.items.push(Item::Context(est));
                Action::None
            }
            Command::Ledger => {
                self.mode = Mode::Ledger;
                self.ledger_selected.reset();
                Action::None
            }
            Command::Export(path) => Action::Export(path),
            Command::Name(Some(name)) => Action::SetName(name),
            Command::Name(None) => {
                self.items
                    .push(Item::Error("usage: /name <text>".to_string()));
                Action::None
            }
            Command::Resume => Action::Resume,
            Command::Fork => Action::Fork,
            Command::Tree => Action::Tree,
            // Read-only listing; composed by the shell, which holds the manager.
            Command::Agents => Action::Agents,
            Command::Tasks(args) => Action::Tasks(args),
            Command::Settings => {
                self.items
                    .push(Item::System(format!("model: {}", self.model.id)));
                self.items.push(Item::System(format!(
                    "thinking: {}",
                    thinking_label(self.thinking)
                )));
                self.items.push(Item::System(format!("cwd: {}", self.cwd)));
                self.items.push(Item::System(format!(
                    "context window: {} tokens",
                    self.model.context_window
                )));
                Action::None
            }
            Command::Help => {
                for (name, help) in commands::COMMANDS {
                    self.items.push(Item::System(format!("{name:<10} {help}")));
                }
                if self.enable_skill_commands && !self.skill_commands.is_empty() {
                    self.items.push(Item::System("skills:".to_string()));
                    for (name, help) in &self.skill_commands {
                        self.items.push(Item::System(format!("{name:<10} {help}")));
                    }
                }
                Action::None
            }
            Command::Quit => Action::Quit,
            Command::Unknown(word) => {
                // A `/<skill-name>` invocation (S3): when skill commands are on and
                // the word names a (non-colliding) skill, run it. Args are the rest
                // of the line after the command token.
                let cmd = format!("/{word}");
                if self.enable_skill_commands && self.skill_commands.iter().any(|(n, _)| *n == cmd)
                {
                    if self.is_compacting() {
                        return self.refuse_during_compaction();
                    }
                    let args = raw
                        .trim()
                        .strip_prefix('/')
                        .and_then(|r| r.split_once(char::is_whitespace))
                        .map(|(_, rest)| rest.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    Action::RunSkill { name: word, args }
                } else {
                    self.items
                        .push(Item::Error(format!("unknown command: /{word} (try /help)")));
                    Action::None
                }
            }
        }
    }

    /// Resolve a model query: exact id, then substring on id, then provider/id.
    pub fn resolve_model(&self, query: &str) -> Option<Model> {
        let q = query.to_ascii_lowercase();
        self.models
            .iter()
            .find(|m| m.id == query)
            .or_else(|| {
                self.models
                    .iter()
                    .find(|m| m.id.to_ascii_lowercase().contains(&q))
            })
            .or_else(|| {
                self.models.iter().find(|m| {
                    format!("{}/{}", m.provider, m.id)
                        .to_ascii_lowercase()
                        .contains(&q)
                })
            })
            .cloned()
    }

    fn cycle_model(&mut self) -> Action {
        if self.models.len() < 2 {
            return Action::None;
        }
        let cur = self
            .models
            .iter()
            .position(|m| m.id == self.model.id)
            .unwrap_or(0);
        let next = (cur + 1) % self.models.len();
        let model = self.models[next].clone();
        self.apply_model(model)
    }

    fn on_protocol_key(&mut self, key: KeyEvent) -> Action {
        let index = match key.code {
            KeyCode::Char(c @ '1'..='3') if key.modifiers.is_empty() => c as usize - '1' as usize,
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.promote_pending_ask();
                return Action::None;
            }
            _ => return Action::None,
        };
        let Mode::ProtocolPicker(mut model) = std::mem::replace(&mut self.mode, Mode::Normal)
        else {
            return Action::None;
        };
        model.api = super::protocol::OPTIONS[index].into();
        let action = self.apply_model(*model);
        self.promote_pending_ask();
        action
    }

    pub fn apply_model(&mut self, model: Model) -> Action {
        if model.api.is_empty() {
            self.mode = Mode::ProtocolPicker(Box::new(model));
            return Action::None;
        }
        self.model = model.clone();
        self.items
            .push(Item::System(format!("model: {}", model.id)));
        Action::SetModel(Box::new(model))
    }

    /// Keep the picker highlight on the active model (and within range) after the
    /// model list changes — e.g. a [`Action::RefreshModels`] while it's open.
    pub fn reselect_active_model(&mut self) {
        let pos = self
            .picker_matches()
            .iter()
            .position(|m| m.id == self.model.id);
        match pos {
            Some(p) => self.model_pick.set_index(p),
            None => {
                let clamped = self.model_pick.selected_index(self.picker_matches().len());
                self.model_pick.set_index(clamped);
            }
        }
    }

    /// Swap in a freshly-fetched model list from a background `/model` refresh,
    /// keeping the picker highlight on whatever the user currently has selected —
    /// or, if that model is gone, on the active model. Because the refresh now
    /// runs in the background, it can land after the user has begun navigating the
    /// open picker; pinning to the highlighted id (not blindly to the active
    /// model) avoids yanking their cursor. Callers never pass an empty list.
    pub fn replace_models_preserving_highlight(&mut self, fresh: Vec<Model>) {
        let matches = self.picker_matches();
        let highlighted = matches
            .get(self.model_pick.selected_index(matches.len()))
            .map(|m| m.id.clone());
        drop(matches);
        self.models = fresh;
        if let Some(id) = highlighted {
            if let Some(pos) = self.picker_matches().iter().position(|m| m.id == id) {
                self.model_pick.set_index(pos);
                return;
            }
        }
        self.reselect_active_model();
    }

    /// Insert or update a sub-agent's live view by id, preserving the original
    /// `started_at` (so a progress upsert doesn't reset the elapsed clock).
    ///
    /// The single place both progress paths converge — foreground
    /// (`SubagentView::from_details`, via the tool's own progress channel)
    /// and background (`SubagentView::from_record`, via the manager's
    /// `on_progress` sink) — so it's also the single place that mirrors the
    /// fleet OSC when `emit_fleet_osc` is set, covering both
    /// without either caller needing to know about the OSC channel.
    pub fn upsert_subagent(&mut self, mut view: SubagentView) {
        if self.emit_fleet_osc {
            super::fleet_osc::write_osc(&super::fleet_osc::osc_fleet_bytes_from_view(&view));
        }
        if let Some(existing) = self.subagents.iter_mut().find(|v| v.id == view.id) {
            view.started_at = existing.started_at;
            *existing = view;
        } else {
            self.subagents.push(view);
        }
    }

    /// Upsert a sub-agent view from a background [`SubagentRecord`].
    pub fn upsert_subagent_from_record(&mut self, record: &SubagentRecord) {
        self.upsert_subagent(SubagentView::from_record(record));
    }

    /// Drop a sub-agent's live view (called once the run reaches a terminal
    /// state) so the widget stops showing it.
    pub fn remove_subagent(&mut self, id: &str) {
        self.subagents.retain(|v| v.id != id);
        if self.focused_subagent.as_deref() == Some(id) {
            self.refocus_after_removal();
        }
    }

    /// Whether any sub-agent is still running or queued — drives the widget's
    /// visibility and the idle spinner-tick redraw cadence (§10).
    pub fn has_active_subagents(&self) -> bool {
        self.subagents
            .iter()
            .any(|v| matches!(v.status, SubagentStatus::Running | SubagentStatus::Queued))
    }

    /// Whether any sub-agent is currently `Running` (excludes `Queued`, unlike
    /// [`App::has_active_subagents`]). Gates the Ctrl-A focus-cycle binding so it
    /// only shadows the emacs Ctrl-A (beginning-of-line) while a fleet is live.
    fn has_running_subagents(&self) -> bool {
        self.subagents
            .iter()
            .any(|v| v.status == SubagentStatus::Running)
    }

    /// Cycle the "entered" sub-agent focus (Ctrl-A) across the `Running` fleet,
    /// then back to the parent: `None → first → … → last → None`. Queued and
    /// terminal sub-agents are skipped; a vanished focus restarts at the first
    /// running one. No-op-to-`None` when nothing is running.
    fn cycle_focus(&mut self) {
        let running: Vec<String> = self
            .subagents
            .iter()
            .filter(|v| v.status == SubagentStatus::Running)
            .map(|v| v.id.clone())
            .collect();
        self.focused_subagent = if running.is_empty() {
            None
        } else {
            match self.focused_subagent.as_deref() {
                None => Some(running[0].clone()),
                Some(cur) => match running.iter().position(|id| id == cur) {
                    Some(i) if i + 1 < running.len() => Some(running[i + 1].clone()),
                    // Was the last running agent — wrap back to the parent.
                    Some(_) => None,
                    // Focus pointed at a now-gone agent — restart at the first.
                    None => Some(running[0].clone()),
                },
            }
        };
    }

    /// Repoint focus after the focused sub-agent was removed: to the first
    /// remaining `Running` sub-agent, else clear it. Called only by
    /// [`App::remove_subagent`] when the removed id was the focused one.
    fn refocus_after_removal(&mut self) {
        self.focused_subagent = self
            .subagents
            .iter()
            .find(|v| v.status == SubagentStatus::Running)
            .map(|v| v.id.clone());
    }

    /// The focused sub-agent's live view, iff it still exists and is `Running` —
    /// the steer target (Ctrl-A), marked in the footer fleet glance. `None` when
    /// nothing is focused, or the focused agent finished/vanished (which also
    /// reverts Enter to the parent).
    pub fn focused_subagent_view(&self) -> Option<&SubagentView> {
        let id = self.focused_subagent.as_deref()?;
        self.subagents
            .iter()
            .find(|v| v.id == id && v.status == SubagentStatus::Running)
    }

    /// Fold a finished background sub-agent into the reducer: drop its live
    /// widget view and push the themed completion notification `Item`. The
    /// parent-turn trigger (`inject_and_run`) stays in the shell — it needs the
    /// live `Agent` — so this is pure and unit-testable.
    pub fn complete_subagent(&mut self, record: &SubagentRecord) {
        self.remove_subagent(&record.id);
        self.items.push(subagent_notification_item(record));
    }

    /// Build the mutable tool result using the completion renderer's model.
    /// Running output has no completion summary: exit status is not known yet.
    pub fn live_tool_item(&self) -> Option<Item> {
        let turn = self.active_turn.as_ref()?;
        let output = turn.tool_output.clone().unwrap_or_default();
        if let Some(tool) = &turn.live_tool {
            let fallback_desc = tool
                .skill_name
                .as_deref()
                .and_then(|name| self.skill_descriptions.get(name))
                .map(String::as_str);
            tool_result_item(
                &tool.name,
                output,
                false,
                None,
                &tool.label,
                tool.command.clone(),
                tool.read_path.clone(),
                tool.read_offset,
                fallback_desc,
                None,
            )
        } else if !output.is_empty() {
            Some(Item::ToolResult {
                output,
                is_error: false,
                summary: None,
                collapsed: None,
                command: None,
                detail: ToolDetail::Plain,
            })
        } else {
            None
        }
    }

    pub(super) fn push_compaction_notices(
        &mut self,
        before: usize,
        after: usize,
        omitted_messages: usize,
        truncated_items: usize,
    ) {
        self.items.push(compaction_notice(before, after));
        if omitted_messages > 0 || truncated_items > 0 {
            self.items.push(Item::Notice {
                text: format!(
                    "the summary input did not fit: {omitted_messages} messages left out, {truncated_items} items shortened"
                ),
                tone: NoticeTone::Warn,
            });
        }
    }

    pub(super) fn compaction_failed(&mut self, error: &str) {
        self.items.push(Item::Notice {
            text: format!("compaction failed, full context kept: {error}"),
            tone: NoticeTone::Warn,
        });
    }

    pub fn on_agent_event(&mut self, event: &AgentEvent) {
        // A run can resume output without an explicit compaction result.
        if matches!(
            event,
            AgentEvent::Compaction { .. }
                | AgentEvent::CompactionFailed { .. }
                | AgentEvent::MessageStart { .. }
                | AgentEvent::MessageUpdate { .. }
                | AgentEvent::ToolExecutionStart { .. }
                | AgentEvent::RunError { .. }
        ) {
            if let Some(turn) = &mut self.active_turn {
                turn.compaction = None;
            }
        }
        match event {
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => {
                // Stash the rich one-liner (+ ranged-read / bash-command bookkeeping)
                // keyed by call id — `ToolExecutionEnd` carries no `args`.
                self.stash_tool_call(tool_call_id, tool_name, args);
                let live_tool = self.pending_tools.get(tool_call_id).map(|meta| LiveTool {
                    call_id: tool_call_id.clone(),
                    name: tool_name.clone(),
                    label: meta.label.clone(),
                    command: meta.bash_command.clone(),
                    read_path: meta.read_path.clone(),
                    read_offset: meta.read_offset,
                    skill_name: meta.skill_name.clone(),
                });
                let turn = self.active_turn.get_or_insert_with(ActiveTurn::unclocked);
                turn.tool_output = None;
                turn.active_tool = Some(tool_phase_verb(tool_name, args));
                turn.live_tool = live_tool;
                // A `present_plan` call carries the plan in its args — stash it
                // for the gate (raised at PromptDone, once the run has actually
                // ended) and render the violet plan card in place of the generic
                // tool line.
                if tool_name == "present_plan" {
                    let mut payload = args.clone();
                    sawyer_ai::call_description::strip_call_description(&mut payload);
                    if let Ok(pa) = sawyer_tools::present_plan::parse_plan(&payload) {
                        let title = pa
                            .title
                            .map(|t| oneline(&super::sanitize::for_display(&t)))
                            .filter(|t| !t.is_empty());
                        self.staged_plan = Some(PendingPlan {
                            title: title.clone(),
                            plan: pa.plan.clone(),
                            edited: false,
                        });
                        self.items.push(Item::Plan {
                            title,
                            lines: markdown::render(&pa.plan),
                            edited: false,
                        });
                        return;
                    }
                }
                if tool_name == "ask_user" && self.ask_broker.is_some() {
                    let mut payload = args.clone();
                    sawyer_ai::call_description::strip_call_description(&mut payload);
                    if let Some(obj) = payload.as_object_mut() {
                        obj.remove(sawyer_agent::RUN_IN_BACKGROUND_PARAM);
                    }
                    if let Ok(parsed) = sawyer_tools::ask_user::parse_questions(&payload) {
                        self.open_or_queue_ask(AskState::from_args(
                            tool_call_id.clone(),
                            parsed,
                            payload,
                        ));
                        return;
                    }
                }
                if let Some(item) = self.classify_tool_call_item(tool_name, args) {
                    self.items.push(item);
                }
            }
            AgentEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                partial_result,
                ..
            } => {
                // A resolved `file` picker: the tool walked the workspace and
                // published the populated options. Swap them into the open panel.
                if tool_name == "ask_user" {
                    if let Some(resolved) = partial_result.details.get("ask_resolved") {
                        if let Mode::Ask(state) = &mut self.mode {
                            if &state.tool_call_id == tool_call_id {
                                if let Ok(parsed) =
                                    <sawyer_tools::ask_user::ResolvedAskArgs as serde::Deserialize>::deserialize(
                                        resolved,
                                    )
                                {
                                    let capture = state.capture.take();
                                    let mut next = AskState::from_resolved(
                                        tool_call_id.clone(),
                                        parsed,
                                        resolved.clone(),
                                    );
                                    next.capture = capture;
                                    **state = next;
                                }
                            }
                        }
                        return;
                    }
                }
                if let Some(view) = SubagentView::from_details(&partial_result.details) {
                    if view.status.is_terminal() {
                        if self.emit_fleet_osc {
                            super::fleet_osc::write_osc(
                                &super::fleet_osc::osc_fleet_bytes_from_view(&view),
                            );
                        }
                        self.remove_subagent(&view.id);
                    } else {
                        self.upsert_subagent(view);
                    }
                    return;
                }
                let text = result_text(&partial_result.content);
                if !text.trim().is_empty() {
                    let turn = self.active_turn.get_or_insert_with(ActiveTurn::unclocked);
                    if turn
                        .live_tool
                        .as_ref()
                        .is_none_or(|tool| tool.call_id == *tool_call_id)
                    {
                        turn.tool_output = Some(text);
                    }
                }
            }
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                is_error,
            } => {
                if let Some(turn) = self.active_turn.as_mut() {
                    if turn
                        .live_tool
                        .as_ref()
                        .is_none_or(|tool| tool.call_id == *tool_call_id)
                    {
                        turn.tool_output = None;
                        turn.live_tool = None;
                        turn.active_tool = None;
                    }
                }
                let output = result_text(&result.content);
                let mut summary = result_summary_with_details(
                    tool_name,
                    &output,
                    &result.content,
                    Some(&result.details),
                    *is_error,
                );
                let meta = self.take_pending_tool(tool_call_id, tool_name);
                if !*is_error {
                    if let Some(range) = meta.range {
                        if let Some(s) = summary.as_mut() {
                            s.push_str(" · ");
                            s.push_str(&range);
                        }
                    }
                }
                self.ledger.push(LedgerEntry {
                    tool_name: tool_name.clone(),
                    label: meta.label.clone(),
                    is_error: *is_error,
                    summary: summary.clone(),
                });
                let fallback_desc = meta
                    .skill_name
                    .as_deref()
                    .and_then(|name| self.skill_descriptions.get(name))
                    .map(String::as_str);
                if let Some(item) = tool_result_item(
                    tool_name,
                    output,
                    *is_error,
                    summary,
                    &meta.label,
                    meta.bash_command,
                    meta.read_path,
                    meta.read_offset,
                    fallback_desc,
                    Some(&result.details),
                ) {
                    self.items.push(item);
                }
            }
            AgentEvent::ToolExecutionSkipped {
                tool_call_id,
                tool_name,
                reason,
                is_error,
                ..
            } => {
                let summary = result_summary(tool_name, reason, *is_error);
                let meta = self.take_pending_tool(tool_call_id, tool_name);
                self.ledger.push(LedgerEntry {
                    tool_name: tool_name.clone(),
                    label: meta.label.clone(),
                    is_error: *is_error,
                    summary: summary.clone(),
                });
                let fallback_desc = meta
                    .skill_name
                    .as_deref()
                    .and_then(|name| self.skill_descriptions.get(name))
                    .map(String::as_str);
                if let Some(item) = tool_result_item(
                    tool_name,
                    reason.clone(),
                    *is_error,
                    summary,
                    &meta.label,
                    meta.bash_command,
                    meta.read_path,
                    meta.read_offset,
                    fallback_desc,
                    None,
                ) {
                    self.items.push(item);
                }
            }
            AgentEvent::MessageUpdate {
                assistant_message_event,
                ..
            } => match assistant_message_event.as_ref() {
                AssistantMessageEvent::TextDelta { delta, .. } => {
                    let turn = self.active_turn.get_or_insert_with(ActiveTurn::unclocked);
                    turn.text.get_or_insert_with(String::new).push_str(delta);
                    turn.observe_output(delta.chars().count());
                    self.flush_stable_stream_blocks();
                }
                AssistantMessageEvent::ThinkingDelta { delta, .. } => {
                    let turn = self.active_turn.get_or_insert_with(ActiveTurn::unclocked);
                    turn.thinking
                        .get_or_insert_with(String::new)
                        .push_str(delta);
                    turn.observe_output(delta.chars().count());
                }
                _ => {}
            },
            AgentEvent::RunBlocked { reason } => {
                self.items.push(Item::Error(reason.clone()));
            }
            AgentEvent::RunError { error } => {
                // Close the live view without inventing a persisted model
                // result. The checkpoint/session recovery path owns the facts.
                self.on_message_end(&Message::Assistant(sawyer_ai::AssistantMessage {
                    stop_reason: StopReason::Error,
                    error_message: Some(error.clone()),
                    ..Default::default()
                }));
                self.reset_streaming();
            }
            AgentEvent::ToolRecoveryRequired {
                tool_name, reason, ..
            } => {
                self.items.push(Item::Error(format!(
                    "{tool_name}: {} Reason: {reason}",
                    sawyer_agent::composition::UNKNOWN_RESULT
                )));
            }
            AgentEvent::MessageEnd { message } => self.on_message_end(message),
            AgentEvent::CompactionStart { overflow } => {
                let turn = self.active_turn.get_or_insert_with(ActiveTurn::unclocked);
                let started = turn
                    .compaction
                    .as_ref()
                    .map_or_else(Instant::now, |c| c.started);
                turn.compaction = Some(CompactionStatus {
                    started,
                    overflow: *overflow,
                });
            }
            AgentEvent::Compaction {
                tokens_before,
                tokens_after,
                omitted_messages,
                truncated_items,
            } => self.push_compaction_notices(
                *tokens_before,
                *tokens_after,
                *omitted_messages,
                *truncated_items,
            ),
            AgentEvent::CompactionFailed { error } => self.compaction_failed(error),
            // Surface the parent's own retry / turn-limit signals as brief status lines.
            AgentEvent::Retry {
                attempt,
                max_attempts,
                delay_ms,
                ..
            } => {
                self.items.push(Item::Notice {
                    text: format!("retrying (attempt {attempt}/{max_attempts}) in {delay_ms}ms…"),
                    tone: NoticeTone::Warn,
                });
            }
            AgentEvent::MaxTurns { max_turns } => {
                self.items.push(Item::System(format!(
                    "reached the turn limit ({max_turns})"
                )));
            }
            // Without this the reply just stops mid-sentence — or, when the
            // whole budget went to hidden reasoning, never appears at all.
            AgentEvent::Truncated {
                max_tokens,
                has_text,
            } => {
                let cap = match max_tokens {
                    Some(n) => format!(" ({n} tokens)"),
                    None => String::new(),
                };
                let text = if *has_text {
                    format!("cut off at the output limit{cap} — the answer is incomplete")
                } else {
                    format!(
                        "hit the output limit{cap} before writing an answer — \
                         raise it, or ask for a shorter reply"
                    )
                };
                self.items.push(Item::Notice {
                    text,
                    tone: NoticeTone::Warn,
                });
            }
            _ => {}
        }
    }

    /// Commit any completed top-level markdown blocks from the live stream into
    /// `self.items` so native scrollback receives them immediately.
    fn flush_stable_stream_blocks(&mut self) {
        let split = self
            .active_turn
            .as_ref()
            .and_then(|t| markdown::find_stable_markdown_split(t.text.as_deref()?, &t.definitions));
        let Some(split) = split else {
            return;
        };
        // Reasoning precedes the answer: flush any buffered thinking first.
        let pending_thinking = self.active_turn.as_mut().and_then(|t| t.thinking.take());
        if let Some(thinking) = pending_thinking {
            if !thinking.trim().is_empty() {
                let item = self.make_thinking_item(&thinking);
                self.items.push(item);
            }
        }
        let Some(turn) = self.active_turn.as_mut() else {
            return;
        };
        let Some(buf) = turn.text.as_mut() else {
            return;
        };
        let prefix = buf[..split].to_string();
        let tail = buf[split..].to_string();
        turn.committed_text.push_str(&prefix);
        *buf = tail;
        let lines = markdown::render(&markdown::with_definitions(&prefix, &turn.definitions));
        markdown::remember_definitions(&prefix, &mut turn.definitions);
        self.push_assistant(lines);
    }

    /// Push a finalized answer block, marking only the first block in a
    /// contiguous reply for visual separation from preceding tools/user turns.
    fn push_assistant(&mut self, lines: Vec<Line<'static>>) {
        // A definitions-only block has no visible content.
        if lines.is_empty() {
            return;
        }
        let marker = !matches!(self.items.last(), Some(Item::Assistant { .. }));
        self.items.push(Item::Assistant { lines, marker });
    }

    /// Build a finalized `Item::Thinking` from raw reasoning `text`: render the
    /// markdown, count non-empty source lines, and stamp the reasoning duration
    /// (elapsed since the stream started, if a clock is running) for the summary.
    fn make_thinking_item(&self, text: &str) -> Item {
        let started = self.active_turn.as_ref().and_then(|t| t.started);
        Item::Thinking {
            rendered: markdown::render(text),
            secs: started.map(|t| t.elapsed().as_secs()),
            count: text.lines().filter(|l| !l.trim().is_empty()).count(),
        }
    }

    /// Clear transient streaming buffers and pending tool bookkeeping.
    /// A call with child rows stays until the end of the turn: the run gives
    /// the last states of its nested calls after its last event, and
    /// [`App::end_turn`] puts the rows into the transcript.
    pub fn reset_streaming(&mut self) {
        if let Some(turn) = self.active_turn.as_mut() {
            turn.clear_buffers();
        }
        self.pending_tools.retain(|_, meta| !meta.nested.is_empty());
    }

    fn on_message_end(&mut self, message: &Message) {
        // User messages are shown immediately on submit; ignore the echo.
        let Message::Assistant(a) = message else {
            return;
        };
        let (partial_thinking, partial_text, committed_text, definitions) =
            match self.active_turn.as_mut() {
                Some(turn) => (
                    turn.thinking.take(),
                    turn.text.take(),
                    std::mem::take(&mut turn.committed_text),
                    std::mem::take(&mut turn.definitions),
                ),
                None => (None, None, String::new(), String::new()),
            };
        self.last_usage = Some(a.usage.clone());

        let failed = a.stop_reason == StopReason::Error;
        let streamed_any = !committed_text.is_empty();

        // Reasoning precedes the answer. Skip fallback if blocks already streamed
        // and flushed reasoning earlier in this message.
        let thinking = partial_thinking.unwrap_or_else(|| {
            if failed || streamed_any {
                String::new()
            } else {
                assistant_thinking(a)
            }
        });
        if !thinking.trim().is_empty() {
            let item = self.make_thinking_item(&thinking);
            self.items.push(item);
        }
        let tail = partial_text.unwrap_or_else(|| {
            if failed || streamed_any {
                String::new()
            } else {
                assistant_text(a)
            }
        });
        if !tail.trim().is_empty() {
            self.push_assistant(markdown::render(&markdown::with_definitions(
                &tail,
                &definitions,
            )));
        }
        let full_text = if streamed_any {
            format!("{committed_text}{tail}")
        } else {
            tail
        };
        if !full_text.trim().is_empty() {
            self.last_reply = Some(full_text);
        }

        // Keep the partial output the user watched even if the provider fails,
        // then show the failure after it. An error with no streamed content
        // remains an error-only transcript entry.
        if a.stop_reason == StopReason::Error {
            let msg = a
                .error_message
                .clone()
                .unwrap_or_else(|| "error".to_string());
            self.items.push(Item::Error(msg));
            return;
        }

        // Mark a user-initiated cancel with a calm status line instead of a red error.
        if a.stop_reason == StopReason::Aborted {
            self.items.push(Item::System("⊘ interrupted".to_string()));
        }
    }

    /// Build a user message from the submitted text and any pending images,
    /// draining the attachment queue. Used by the shell on `SendPrompt`.
    pub fn take_user_content(&mut self, text: String) -> UserContent {
        if self.pending_images.is_empty() {
            return UserContent::Text(text);
        }
        let mut blocks: Vec<InputContent> = Vec::new();
        if !text.is_empty() {
            blocks.push(InputContent::Text(sawyer_ai::TextContent {
                text,
                text_signature: None,
            }));
        }
        for img in self.pending_images.drain(..) {
            blocks.push(InputContent::Image(img));
        }
        UserContent::Blocks(blocks)
    }

    /// Restore only pasted attachments. Images expanded from file mentions will
    /// be read again if the person resubmits the restored text.
    pub fn restore_prompt(&mut self, text: &str, content: UserContent, attached: usize) {
        self.editor.set_text(text);
        if let UserContent::Blocks(blocks) = content {
            self.pending_images.extend(
                blocks
                    .into_iter()
                    .filter_map(|block| match block {
                        InputContent::Image(image) => Some(image),
                        InputContent::Text(_) => None,
                        _ => None,
                    })
                    .take(attached),
            );
        }
    }

    /// `@file` mention tokens in the most recently submitted prompt text.
    pub fn mentions_in(text: &str) -> Vec<String> {
        Self::extract_mentions(text)
    }
}

fn assistant_text(a: &sawyer_ai::AssistantMessage) -> String {
    a.content
        .iter()
        .filter_map(|c| match c {
            AssistantContent::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

fn assistant_thinking(a: &sawyer_ai::AssistantMessage) -> String {
    a.content
        .iter()
        .filter_map(|c| match c {
            AssistantContent::Thinking(t) => Some(t.thinking.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

/// Join the text blocks of a tool result's content into one string.
fn result_text(content: &[InputContent]) -> String {
    let raw = content
        .iter()
        .map(|c| match c {
            InputContent::Text(t) => t.text.as_str(),
            InputContent::Image(_) => "[image]",
            _ => "",
        })
        .collect::<Vec<_>>()
        .join("");
    // Tool output is the main vector for raw escape/control bytes reaching the
    // screen; strip them before this string becomes transcript content (live
    // preview + finished `ToolResult`). See `super::sanitize`. The model still
    // receives the unsanitized result through the agent message path.
    super::sanitize::for_display(&raw).into_owned()
}

/// Extract a `(path, old, new)` diff from an `edit`/`write` tool call. The text
/// is file content authored by the model; sanitize it (like all displayed
/// untrusted text) so a stray escape sequence in a patch can't corrupt the
/// rendered diff. See `super::sanitize`.
fn diff_from_args(
    name: &str,
    args: &serde_json::Value,
    base: &Path,
) -> Option<(String, String, String)> {
    let clean = |s: &str| super::sanitize::for_display(s).into_owned();
    let path = rel_path(
        &clean(args.get("path").and_then(|v| v.as_str()).unwrap_or("")),
        base,
    );
    match name {
        "edit" => {
            let edits = args.get("edits").and_then(|v| v.as_array())?;
            let mut old = String::new();
            let mut new = String::new();
            for e in edits {
                if let Some(o) = e.get("oldText").and_then(|v| v.as_str()) {
                    old.push_str(o);
                    old.push('\n');
                }
                if let Some(n) = e.get("newText").and_then(|v| v.as_str()) {
                    new.push_str(n);
                    new.push('\n');
                }
            }
            Some((path, clean(&old), clean(&new)))
        }
        "write" => {
            let content = clean(args.get("content").and_then(|v| v.as_str()).unwrap_or(""));
            Some((path, String::new(), content))
        }
        _ => None,
    }
}

/// The synthetic user prompt an approved plan starts the build turn with. An
/// unedited plan is NOT duplicated — it is already in history via the
/// `present_plan` tool call; an edited plan supersedes that one, so it is
/// embedded verbatim.
fn approval_prompt(plan: &PendingPlan) -> String {
    if plan.edited {
        format!(
            "The plan you presented has been approved WITH EDITS. This edited plan \
             supersedes the presented one — follow it verbatim:\n\n{}\n\nExecute it \
             now.",
            plan.plan
        )
    } else {
        "The plan you presented has been approved. Execute it now.".to_string()
    }
}

/// Return true for tools that fold into a single summary line at End
/// (suppressing the separate `• <tool>` call line at Start).
fn is_collapsible_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "read"
            | "ls"
            | "grep"
            | "find"
            | "bash"
            | "manage_job"
            | "open_skill"
            | "agent"
            | "Agent"
            | "get_subagent_result"
            | "steer_subagent"
            | "code_map"
            | "canvas_show"
            | "fetch_url"
            | "research"
            | "brief_update"
            | "messages_send"
            | "team_list"
            | "mcp_search"
            | "mcp_call"
    ) || tool_name.starts_with("mcp__")
}

/// Build the transcript's `Item::ToolResult` for a finished tool call, or
/// `None` when it should stay silent.
#[allow(clippy::too_many_arguments)]
fn tool_result_item(
    tool_name: &str,
    output: String,
    is_error: bool,
    mut summary: Option<String>,
    label: &str,
    command: Option<String>,
    read_path: Option<String>,
    read_offset: usize,
    fallback_skill_desc: Option<&str>,
    details: Option<&serde_json::Value>,
) -> Option<Item> {
    let collapsed = is_collapsible_tool(tool_name).then(|| label.to_string());
    let quiet_success = matches!(tool_name, "edit" | "write" | "present_plan" | "ask_user");
    if collapsed.is_none() && (output.trim().is_empty() || (quiet_success && !is_error)) {
        return None;
    }
    let bg_handle = (tool_name == "bash" && !is_error)
        .then(|| shell_job_handle(details))
        .flatten();
    let output = if let Some(handle) = &bg_handle {
        format!("running in background · /tasks {handle} · /tasks stop {handle}")
    } else if tool_name == "bash" && is_error {
        strip_bash_status(&output)
    } else {
        output
    };
    let detail = match tool_name {
        "read" => ToolDetail::Read {
            highlighted: OnceLock::new(),
            path: read_path,
            offset: read_offset.max(1),
        },
        "grep" => ToolDetail::Grep,
        "find" => ToolDetail::Find,
        "ls" => ToolDetail::Ls,
        "bash" if bg_handle.is_some() => ToolDetail::BashBackground,
        "bash" => ToolDetail::Bash,
        "open_skill" if !is_error => {
            let (description, body) = parse_skill_output(&output, fallback_skill_desc);
            let rendered = markdown::render(&body);
            if summary.is_none() && !body.trim().is_empty() {
                let n = rendered.len();
                summary = Some(format!("{n} {}", if n == 1 { "line" } else { "lines" }));
            }
            ToolDetail::Skill {
                description,
                rendered,
            }
        }
        "open_skill" => ToolDetail::Skill {
            description: None,
            rendered: Vec::new(),
        },
        "agent" | "Agent" | "get_subagent_result" | "steer_subagent" => ToolDetail::Subagent {
            rendered: OnceLock::new(),
        },
        "canvas_show" | "fetch_url" | "research" | "brief_update" | "messages_send"
        | "team_list" | "mcp_search" | "mcp_call" => ToolDetail::Remote,
        name if name.starts_with("mcp__") => ToolDetail::Remote,
        _ => ToolDetail::Plain,
    };
    Some(Item::ToolResult {
        output,
        is_error,
        summary,
        collapsed,
        command,
        detail,
    })
}

/// Strip optional YAML frontmatter from `open_skill` output.
///
/// Returns `(description, markdown_body)`. Falls back to `fallback_desc` when
/// frontmatter has no `description` key.
pub(super) fn parse_skill_output(
    output: &str,
    fallback_desc: Option<&str>,
) -> (Option<String>, String) {
    let fallback = fallback_desc
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let trimmed = output.trim_start_matches('\u{feff}');
    let rest = trimmed
        .strip_prefix("---\r\n")
        .or_else(|| trimmed.strip_prefix("---\n"));
    let Some(after_open) = rest else {
        return (fallback, trimmed.trim().to_string());
    };
    let mut front_lines: Vec<&str> = Vec::new();
    let mut close_byte = None;
    let mut offset = 0usize;
    for chunk in after_open.split_inclusive('\n') {
        let line = chunk.trim_end_matches(['\r', '\n']);
        if line.trim() == "---" {
            close_byte = Some(offset + chunk.len());
            break;
        }
        front_lines.push(line);
        offset += chunk.len();
    }
    let Some(body_start) = close_byte else {
        return (fallback, trimmed.trim().to_string());
    };
    let desc = extract_frontmatter_description(&front_lines).or(fallback);
    let body = after_open[body_start..].trim_start_matches(['\r', '\n']);
    (desc, body.to_string())
}

fn extract_frontmatter_description(lines: &[&str]) -> Option<String> {
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("description:") {
            let val = rest.trim();
            if val == ">" || val == "|" || val == ">-" || val == "|-" || val.is_empty() {
                let mut parts = Vec::new();
                i += 1;
                while i < lines.len() {
                    let next = lines[i];
                    if next.starts_with(' ') || next.starts_with('\t') {
                        let t = next.trim();
                        if !t.is_empty() {
                            parts.push(t);
                        }
                        i += 1;
                    } else {
                        break;
                    }
                }
                let joined = parts.join(" ");
                return (!joined.is_empty()).then_some(joined);
            }
            let unquoted = val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(val)
                .trim();
            return (!unquoted.is_empty()).then(|| unquoted.to_string());
        }
        i += 1;
    }
    None
}

/// Parse `- <header>: <answer>` pairs from a persisted `ask_user` tool result.
fn parse_ask_result_pairs(output: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("- ") {
            if let Some((header, answer)) = rest.split_once(": ") {
                let header = header.trim();
                let answer = answer.trim();
                if !header.is_empty() && !answer.is_empty() {
                    pairs.push((header.to_string(), answer.to_string()));
                }
            }
        }
    }
    pairs
}

/// Split a trailing `[Showing lines …]` or `[N more lines …]` notice off `read`
/// output. Returns `(body, notice_line, remaining_lines)`.
pub(super) fn split_read_notice(output: &str) -> (&str, Option<&str>, Option<usize>) {
    let trimmed = output.trim_end_matches(['\r', '\n']);
    let Some(last_nl) = trimmed.rfind('\n') else {
        return (trimmed, None, None);
    };
    let last_line = trimmed[last_nl + 1..].trim();
    if let Some(inner) = last_line
        .strip_prefix("[Showing lines ")
        .and_then(|s| s.strip_suffix(']'))
    {
        let remaining = parse_showing_remaining(inner);
        let body = trimmed[..last_nl].trim_end_matches(['\r', '\n']);
        return (body, Some(last_line), remaining);
    }
    if let Some(inner) = last_line
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
    {
        if let Some((count_str, _)) = inner.split_once(" more lines") {
            if let Ok(remaining) = count_str.trim().parse::<usize>() {
                let body = trimmed[..last_nl].trim_end_matches(['\r', '\n']);
                return (body, Some(last_line), Some(remaining));
            }
        }
    }
    (trimmed, None, None)
}

fn parse_showing_remaining(inner: &str) -> Option<usize> {
    // Format: `<start>-<end> of <total>...`
    let (range_part, after_of) = inner.split_once(" of ")?;
    let (_, end_str) = range_part.split_once('-')?;
    let end: usize = end_str.trim().parse().ok()?;
    let total_digits: String = after_of
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let total: usize = total_digits.parse().ok()?;
    Some(total.saturating_sub(end))
}

/// A git-style line range (GitHub anchor form, `L45-L119`) for a ranged `read`,
/// derived from its `offset` (1-indexed start) / `limit` args. `None` for a
/// whole-file read (neither given). `limit`-only starts at line 1; `offset`-only
/// runs to end-of-file (`L45-end`).
fn read_range(args: &serde_json::Value) -> Option<String> {
    let u = |k: &str| args.get(k).and_then(serde_json::Value::as_u64);
    match (u("offset"), u("limit")) {
        (None, None) => None,
        (Some(o), Some(l)) if l > 0 => Some(format!("L{o}-L{}", o + l - 1)),
        (Some(o), _) => Some(format!("L{o}-end")),
        (None, Some(l)) if l > 0 => Some(format!("L1-L{l}")),
        (None, Some(_)) => None,
    }
}

/// Terse stat for a finished tool's output without structured `content`/`details`.
fn result_summary(tool_name: &str, output: &str, is_error: bool) -> Option<String> {
    result_summary_with_details(tool_name, output, &[], None, is_error)
}

/// Terse stat for a finished tool's output, using `content` and `details` when
/// available.
fn result_summary_with_details(
    tool_name: &str,
    output: &str,
    content: &[InputContent],
    details: Option<&serde_json::Value>,
    is_error: bool,
) -> Option<String> {
    if is_error {
        return match tool_name {
            "bash" => Some(bash_status(output, true)),
            name if is_collapsible_tool(name)
                || matches!(name, "edit" | "write" | "present_plan" | "ask_user") =>
            {
                Some(error_summary(output))
            }
            _ => Some(error_summary(output)),
        };
    }
    match tool_name {
        "bash" => {
            if let Some(handle) = shell_job_handle(details) {
                Some(format!("running in background ({handle})"))
            } else {
                Some(bash_success_summary(output))
            }
        }
        "manage_job" => Some(manage_job_summary(output, details)),
        "grep" => Some(grep_summary(output)),
        "find" => Some(find_summary(output)),
        "read" => Some(read_summary(output, content)),
        "ls" => Some(ls_summary(output)),
        "open_skill" => Some(open_skill_summary(output)),
        "agent" | "Agent" => {
            if let Some(handle) = shell_job_handle(details) {
                Some(format!("running in background ({handle})"))
            } else {
                Some(agent_summary(output, details))
            }
        }
        "get_subagent_result"
        | "code_map"
        | "fetch_url"
        | "research"
        | "team_list"
        | "mcp_search"
        | "mcp_call" => Some(generic_tool_summary(output)),
        "messages_send" => Some("sent".to_string()),
        "steer_subagent" | "brief_update" | "canvas_show" => Some("done".to_string()),
        name if name.starts_with("mcp__") => Some(generic_tool_summary(output)),
        _ => None,
    }
}

/// Return the short handle (or ID) when a tool result handed off to a background job.
fn shell_job_handle(details: Option<&serde_json::Value>) -> Option<String> {
    let d = details?;
    if !matches!(
        d.get("kind").and_then(|v| v.as_str()),
        Some("background_job" | "shell_job")
    ) {
        return None;
    }
    d.get("short_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            d.get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
        })
        .map(str::to_owned)
}

fn manage_job_summary(output: &str, details: Option<&serde_json::Value>) -> String {
    if let Some(status) = details
        .and_then(|d| d.get("status"))
        .and_then(|v| v.as_str())
    {
        return status.to_string();
    }
    generic_tool_summary(output)
}

/// Classify a failed non-bash tool error into a short honest stat.
fn error_summary(output: &str) -> String {
    let lower = output.to_ascii_lowercase();
    if lower.contains("no such file")
        || lower.contains("not found")
        || lower.contains("enoent")
        || lower.contains("does not exist")
        || lower.contains("unknown skill")
        || lower.contains("no sub-agent")
    {
        "not found".to_string()
    } else if lower.contains("too large")
        || lower.contains("exceeds")
        || lower.contains("size limit")
    {
        "too large".to_string()
    } else if lower.contains("permission denied") || lower.contains("eacces") {
        "permission denied".to_string()
    } else if lower.contains("not a directory") {
        "not a directory".to_string()
    } else if lower.contains("is a directory") {
        "is a directory".to_string()
    } else if lower.contains("beyond end of file") {
        "out of range".to_string()
    } else if lower.contains("timed out") || lower.contains("timeout") {
        "timed out".to_string()
    } else if lower.contains("aborted") {
        "aborted".to_string()
    } else {
        "failed".to_string()
    }
}

fn generic_tool_summary(output: &str) -> String {
    if output.trim().is_empty() {
        "done".to_string()
    } else {
        count_summary(output, "line", "lines")
    }
}

fn read_summary(output: &str, content: &[InputContent]) -> String {
    for block in content {
        if let InputContent::Image(img) = block {
            if !img.mime_type.is_empty() {
                return img.mime_type.clone();
            }
            return "image".to_string();
        }
    }
    let trimmed = output.trim();
    if let Some(rest) = trimmed.strip_prefix("Read image file [") {
        if let Some((mime, _)) = rest.split_once(']') {
            if mime.starts_with("image/") {
                return mime.to_string();
            }
        }
    }
    if trimmed.starts_with("[Line ") && trimmed.contains("exceeds") {
        return "too large".to_string();
    }
    let (body, _, remaining) = split_read_notice(output);
    let n = if body.is_empty() {
        0
    } else {
        body.lines().count()
    };
    let base = format!("{n} {}", if n == 1 { "line" } else { "lines" });
    match remaining {
        Some(rem) if rem > 0 => format!("{base} (+{rem} more)"),
        _ => base,
    }
}

fn grep_summary(output: &str) -> String {
    let trimmed = output.trim();
    if trimmed.is_empty() || trimmed == "No matches found." {
        return "0 matches".to_string();
    }
    let mut matches = 0usize;
    let mut files = HashSet::new();
    for (_, row) in grep_lines(trimmed) {
        if let Some(GrepLine {
            file,
            is_match: true,
            ..
        }) = row
        {
            matches += 1;
            files.insert(file);
        }
    }
    if matches == 0 {
        return "0 matches".to_string();
    }
    let m_word = if matches == 1 { "match" } else { "matches" };
    let f_count = files.len();
    let f_word = if f_count == 1 { "file" } else { "files" };
    format!("{matches} {m_word} in {f_count} {f_word}")
}

pub(super) struct GrepLine<'a> {
    pub file: &'a str,
    pub num: &'a str,
    pub content: &'a str,
    pub is_match: bool,
}

fn grep_candidates(line: &str, sep: char) -> impl Iterator<Item = GrepLine<'_>> {
    line.match_indices(sep).filter_map(move |(i, _)| {
        let (num, content) = line[i + 1..].split_once(sep)?;
        (i > 0 && !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())).then_some(GrepLine {
            file: &line[..i],
            num,
            content,
            is_match: sep == ':',
        })
    })
}

/// Context can precede the first hit. Index potential hit paths first, then
/// recognize a known path followed by -N- before treating a timestamp in the
/// content as a :N: hit. A date inside the path alone is not a known prefix.
pub(super) fn grep_lines(output: &str) -> impl Iterator<Item = (&str, Option<GrepLine<'_>>)> {
    let paths: HashSet<_> = output
        .lines()
        .filter_map(|line| grep_candidates(line, ':').next().map(|hit| hit.file))
        .collect();
    output.lines().map(move |line| {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            return (line, None);
        }
        let hit = grep_candidates(line, ':').next();
        let context = grep_candidates(line, '-')
            .take_while(|ctx| hit.as_ref().is_none_or(|h| ctx.file.len() < h.file.len()))
            .find(|ctx| paths.contains(ctx.file));
        (
            line,
            context
                .or(hit)
                .or_else(|| grep_candidates(line, '-').next()),
        )
    })
}

fn find_summary(output: &str) -> String {
    let trimmed = output.trim();
    if trimmed.is_empty() || trimmed == "No matches found." {
        return "0 results".to_string();
    }
    let mut count = 0usize;
    let mut more: Option<usize> = None;
    for line in trimmed.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(rest) = t.strip_prefix("... (") {
            if let Some((num, _)) = rest.split_once(" more matches") {
                if let Ok(n) = num.trim().parse::<usize>() {
                    more = Some(n);
                    continue;
                }
            }
        }
        count += 1;
    }
    let base = format!("{count} {}", if count == 1 { "result" } else { "results" });
    match more {
        Some(m) if m > 0 => format!("{base} (+{m} more)"),
        _ => base,
    }
}

fn ls_summary(output: &str) -> String {
    let trimmed = output.trim();
    if trimmed.is_empty() || trimmed == "(empty directory)" {
        return "empty".to_string();
    }
    let count = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !(l.is_empty() || l.starts_with('[') && l.ends_with(']')))
        .count();
    if count == 0 {
        "empty".to_string()
    } else {
        format!("{count} {}", if count == 1 { "entry" } else { "entries" })
    }
}

fn open_skill_summary(output: &str) -> String {
    let (_, body) = parse_skill_output(output, None);
    let rendered = markdown::render(&body);
    let n = rendered.len();
    format!("{n} {}", if n == 1 { "line" } else { "lines" })
}

fn agent_summary(output: &str, details: Option<&serde_json::Value>) -> String {
    if let Some(d) = details.and_then(sawyer_subagents::SubagentProgressDetails::from_value) {
        let mut parts = Vec::new();
        let turn_word = if d.turns == 1 { "turn" } else { "turns" };
        parts.push(format!("{} {turn_word}", d.turns));
        if d.tool_uses > 0 {
            let tool_word = if d.tool_uses == 1 { "tool" } else { "tools" };
            parts.push(format!("{} {tool_word}", d.tool_uses));
        }
        if d.tokens > 0 {
            parts.push(format!("{} tok", format_compact_count(d.tokens)));
        }
        if d.duration_ms > 0 {
            parts.push(format!("{:.1}s", d.duration_ms as f64 / 1000.0));
        }
        return parts.join(" · ");
    }
    if output.trim_start().starts_with("Started") {
        return "started".to_string();
    }
    generic_tool_summary(output)
}

fn format_compact_count(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else if n < 1_000_000 {
        let k = n as f64 / 1000.0;
        if k < 10.0 {
            format!("{k:.1}k")
        } else {
            format!("{}k", k.round() as u64)
        }
    } else {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    }
}

/// Parse test counts or line counts for a successful `bash` command.
fn bash_success_summary(output: &str) -> String {
    if output.trim().is_empty() {
        return "done".to_string();
    }
    // A pipeline can exit successfully even when an earlier test suite failed.
    // Check all output before offering a pass count from any suite.
    if output.lines().any(|line| {
        line.trim_start().starts_with("test result: FAILED")
            || test_counts(line, "failed").any(|n| n > 0)
    }) {
        return count_summary(output, "line", "lines");
    }
    // Cargo test output: sum `test result: ok. N passed` lines.
    let mut cargo_passed = 0u64;
    let mut saw_cargo = false;
    for line in output.lines() {
        if let Some(rest) = line.trim().strip_prefix("test result: ok.") {
            if let Some(n) = leading_u64(rest.trim()) {
                cargo_passed = cargo_passed.saturating_add(n);
                saw_cargo = true;
            }
        }
    }
    if saw_cargo {
        return format!("{cargo_passed} passed");
    }
    // Pytest / Jest / Vitest summary line near the end: `<N> passed`.
    for line in output.lines().rev().take(8) {
        if let Some(n) = test_counts(line, "passed").next() {
            return format!("{n} passed");
        }
    }
    count_summary(output, "line", "lines")
}

fn test_counts<'a>(line: &'a str, status: &'static str) -> impl Iterator<Item = u64> + 'a {
    let words = line.split_whitespace();
    words
        .clone()
        .zip(words.skip(1))
        .filter_map(move |(num, word)| {
            if word.trim_matches(|c: char| !c.is_ascii_alphabetic()) != status {
                return None;
            }
            num.trim_matches(|c: char| !c.is_ascii_digit()).parse().ok()
        })
}

fn leading_u64(s: &str) -> Option<u64> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

/// `"<n> <unit>"` over the count of non-empty lines, singular/plural aware.
fn count_summary(output: &str, singular: &str, plural: &str) -> String {
    let n = output.lines().filter(|l| !l.trim().is_empty()).count();
    format!("{n} {}", if n == 1 { singular } else { plural })
}

/// Total char count across the spans of pre-rendered lines — the chars/4 source
/// for the `Item::Assistant` / `Item::Thinking` context buckets (those store
/// styled `Line`s, not raw text). Uses the already-imported `ratatui::text::Line`.
fn lines_chars(lines: &[Line<'static>]) -> usize {
    lines
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.chars().count())
        .sum()
}

/// Estimate context usage over `items`, bucketing chars/4 into user / assistant
/// / thinking / tool-output. `percent` = round(used / context_window * 100) and
/// `headroom` = context_window − used, both from the authoritative `used` (the
/// same figure the footer shows) — the per-category counts are transcript-only
/// approximations. Items outside the four buckets (system/diff/notices/etc.) are
/// not counted. Pure; no tokenizer/shell dep.
pub fn estimate_context(items: &[Item], context_window: u64, used: u64) -> ContextEstimate {
    let (mut user, mut assistant, mut thinking, mut tool) = (0u64, 0u64, 0u64, 0u64);
    for item in items {
        match item {
            Item::User(t) => user += t.chars().count() as u64 / 4,
            Item::AgentMessage(msg) => user += msg.format_wire_line().chars().count() as u64 / 4,
            Item::Assistant { lines, .. } => assistant += lines_chars(lines) as u64 / 4,
            Item::Thinking { rendered, .. } => thinking += lines_chars(rendered) as u64 / 4,
            Item::ToolResult { output, .. } => tool += output.chars().count() as u64 / 4,
            _ => {}
        }
    }
    let total = user + assistant + thinking + tool;
    let percent = if context_window > 0 {
        ((used as f64 / context_window as f64) * 100.0).round() as u64
    } else {
        0
    };
    let headroom = context_window.saturating_sub(used);
    ContextEstimate {
        user,
        assistant,
        thinking,
        tool,
        total,
        context_window,
        percent,
        headroom,
    }
}

/// Build the calm [`Item::Notice`] for a context compaction: `before → after`
/// tokens with the reclaimed (`before − after`) delta. Shared by the automatic
/// [`AgentEvent::Compaction`] fold and the manual `/compact` shell path.
pub fn compaction_notice(before: usize, after: usize) -> Item {
    let reclaimed = before.saturating_sub(after);
    // Only claim reclaimed tokens when the summary actually shrank the context;
    // a no-op / non-shrinking compaction shouldn't read "−0 reclaimed".
    let text = if reclaimed > 0 {
        format!("compacted context — {before} → {after} tokens (−{reclaimed} reclaimed)")
    } else {
        format!("compacted context — {before} → {after} tokens")
    };
    Item::Notice {
        text,
        tone: NoticeTone::Calm,
    }
}

/// The bash result stat: `done` on success, else a phrase parsed from the
/// single status line the bash tool appends to a failed command's captured
/// output (`tools/src/bash.rs` `append_status`): `Command exited with code N` →
/// `exited with code N`; timeout / abort / signal keep their own words. Scans
/// from the end since the status is always the final line. Panic-free.
fn bash_status(output: &str, is_error: bool) -> String {
    if !is_error {
        return "done".to_string();
    }
    for line in output.lines().rev() {
        let line = line.trim();
        if let Some(code) = line.strip_prefix("Command exited with code ") {
            return format!("exited with code {code}");
        }
        if let Some(rest) = line.strip_prefix("Command timed out after ") {
            let secs = rest.trim_end_matches(" seconds");
            return format!("timed out after {secs}s");
        }
        if line == "Command aborted" {
            return "aborted".to_string();
        }
        if line == "Command was terminated by a signal" {
            return "terminated by signal".to_string();
        }
    }
    "exited error".to_string()
}

/// Drop the trailing status line the bash tool appends to a *failed* command's
/// captured output (`tools/src/bash.rs` `append_status`). It is already shown as
/// the result stat, so repeating it in the body is noise. Only the trailing
/// status is removed — a `Command exited…` line the command itself printed
/// earlier stays. Caller gates this to bash errors.
fn strip_bash_status(output: &str) -> String {
    let body = output.trim_end_matches('\n');
    // Position of a status pattern only if it begins the final line.
    let at_line_start = |p: &str| {
        body.rfind(p)
            .filter(|&i| i == 0 || body[..i].ends_with('\n'))
    };
    if let Some(i) = at_line_start("Command exited with code ")
        .or_else(|| at_line_start("Command timed out after "))
        .or_else(|| at_line_start("Command aborted"))
        .or_else(|| at_line_start("Command was terminated by a signal"))
    {
        return body[..i].trim_end_matches('\n').to_string();
    }
    body.to_string()
}

/// Parse a `/thinking` argument. `off`/missing-keyword errors are surfaced to the
/// user; `off` maps to `None` (no reasoning).
fn parse_thinking_arg(arg: Option<&str>) -> Result<Option<ThinkingLevel>, String> {
    match arg.map(str::to_ascii_lowercase).as_deref() {
        Some("off") => Ok(None),
        Some("minimal") => Ok(Some(ThinkingLevel::Minimal)),
        Some("low") => Ok(Some(ThinkingLevel::Low)),
        Some("medium") => Ok(Some(ThinkingLevel::Medium)),
        Some("high") => Ok(Some(ThinkingLevel::High)),
        Some("xhigh") => Ok(Some(ThinkingLevel::Xhigh)),
        _ => Err("usage: /thinking <off|minimal|low|medium|high|xhigh>".to_string()),
    }
}

pub fn thinking_label(level: Option<ThinkingLevel>) -> &'static str {
    match level {
        None => "off",
        Some(ThinkingLevel::Minimal) => "minimal",
        Some(ThinkingLevel::Low) => "low",
        Some(ThinkingLevel::Medium) => "medium",
        Some(ThinkingLevel::High) => "high",
        Some(ThinkingLevel::Xhigh) => "xhigh",
        Some(_) => "off",
    }
}

/// A skill description trimmed to one tidy line for the command popup / `/help`
/// (skill descriptions can be up to 1024 chars; the full text still reaches the
/// model via `<available_skills>`). First line, truncated to ~72 chars.
fn short_desc(description: &str) -> String {
    let first = description.lines().next().unwrap_or("").trim();
    if first.chars().count() > 72 {
        let mut s: String = first.chars().take(71).collect();
        s.push('…');
        s
    } else {
        first.to_string()
    }
}

/// Build the themed completion-notification [`Item`] from a finished sub-agent
/// record. Child-provided text (description, result) is sanitized like all
/// displayed tool output (see `super::sanitize`); the result is previewed to a
/// few lines (the full result already reached the parent model via the
/// `<task-notification>` text).
fn subagent_notification_item(record: &SubagentRecord) -> Item {
    let clean = |s: &str| super::sanitize::for_display(s).into_owned();
    let result_preview = record.result.as_deref().and_then(|r| {
        let cleaned = clean(r);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.lines().take(10).collect::<Vec<_>>().join("\n"))
        }
    });
    let duration_ms = record
        .completed_at
        .map(|c| (c - record.started_at).max(0))
        .unwrap_or(0);
    Item::SubagentNotification {
        agent_type: clean(&record.agent_type),
        display_name: clean(&record.display_name),
        description: clean(&record.description),
        status: record.status,
        result_preview,
        tokens: record.activity.usage.total(),
        duration_ms,
        transcript_path: record.session_path.clone(),
    }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod platform_tests;
