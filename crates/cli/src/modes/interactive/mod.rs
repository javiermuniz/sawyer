//! Interactive terminal over the shared Sawyer session.
//!
//! Split into a pure reducer ([`app::App`]) + leaf modules (markdown, editor,
//! commands, view) and this IO shell. The shell sets up the terminal, reads
//! input on a background thread, polls the parent stream alongside input and
//! child notifications, applies the reducer's [`Action`]s against
//! the session and redraws the committed transcript and live output.
//!
//! Keys: Enter submits (steers a running turn), Alt-Enter / Shift-Enter newline,
//! Ctrl-D quits
//! when empty (else delete-forward), Ctrl-C clears the draft / aborts a turn /
//! confirm-quits, Esc closes the popup / aborts, PgUp/PgDn scroll, Ctrl-P cycles
//! model, Ctrl-O expands tool output and reasoning, Ctrl-V pastes from the
//! clipboard (an image if present, else text). An ordinary paste (Cmd-V) is
//! also image-aware: pasted image file paths or clipboard image bytes attach
//! as images. The editor has a kill
//! ring (Ctrl-K/U/W, Ctrl-Y yank, Alt-Y
//! yank-pop), undo/redo (Ctrl-Z/Ctrl-R), and word navigation (Alt/Ctrl-arrows,
//! Alt-B/F/D). `@file` fuzzy-completes on Tab; `/help` lists slash commands.

mod app;
mod ask;
#[cfg(test)]
mod ask_trace;
mod commands;
mod editor;
mod file_complete;
mod fleet_osc;
mod header;
mod held;
mod ingress;
mod kill_ring;
mod markdown;
pub(crate) mod protocol;
mod sanitize;
mod spans;
mod startup;
mod state_osc;
mod tasks;
mod terminal;
mod theme;
pub(crate) mod tool_format;
mod tool_frame;
mod tree;
mod view;
mod word_diff;
mod word_nav;

use std::collections::HashSet;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures::FutureExt;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEvent, KeyEventKind,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    supports_keyboard_enhancement, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate,
};
use terminal::InlineTerminal;

use tokio::sync::{mpsc, oneshot};

mod parent;
use crate::tools::{ModeLists, RunTools};
use parent::{admission_error, Parent, ParentTurn, PromptAdmission};
use sawyer_agent::composition::HeldAction;
use sawyer_agent::{
    composition::{DisplayEvents, RunEvent, RunStream},
    native_admission::RunControl,
    native_session::{self, OpenedSession, SessionMode},
    AgentEvent,
};
use sawyer_ai::{
    AbortSignal, AssistantContent, ImageContent, InputContent, Message, Model, UserContent,
    UserMessage,
};
use sawyer_tools::ExecutionEnv;

use app::{Action, AgentMode, App, AppInit, Item, NoticeTone};
pub(crate) use startup::Startup;

type InteractiveTerminal = InlineTerminal<CrosstermBackend<std::io::Stdout>>;

/// Everything the interactive shell needs from `main`.
pub struct InteractiveOptions {
    pub draft: Option<Startup>,
    pub startup_warnings: Vec<String>,
    pub jobs: sawyer_agent::JobSupervisor,
    pub job_timeout: Duration,
    pub session: OpenedSession,
    pub limits: sawyer_agent::native_configuration::NativeRunSettings,
    pub request: sawyer_agent::native_configuration::NativeModelSettings,
    pub system: Arc<str>,
    pub compaction_settings: sawyer_agent::CompactionSettings,
    pub runtime_skills: Option<sawyer_runtime_host::controller::SkillConfiguration>,
    pub remote: Option<crate::headless_mcp::Discovery>,
    pub surfaces: Option<futures::channel::mpsc::UnboundedReceiver<serde_json::Value>>,
    pub models: Vec<Model>,
    pub cwd: PathBuf,
    pub sessions_root: PathBuf,
    pub env: Arc<dyn ExecutionEnv>,
    /// The tools of the process. The session takes the tool list of its
    /// mode from them: the full list, or the read-only view in plan mode.
    pub full_tools: RunTools,
    /// The daemon client, used to re-fetch the model catalog on demand (so
    /// `/model` shows models from a newly-added account without a restart).
    pub model_catalog: Arc<crate::model_catalog::ModelSource>,
    /// A one-time notice to show in the transcript on startup (e.g. when the
    /// requested model was unavailable and we fell back to another one).
    pub notice: Option<String>,
    /// Owns sub-agent spawn assembly + records; shared with the `Agent` tool in
    /// the parent's tool list. The shell updates its parent-model / parent-session
    /// as the user changes them.
    pub subagent_manager: Arc<sawyer_subagents::SubagentManager>,
    /// Discovered skills (incl. `disable-model-invocation` ones) for the
    /// interactive `/<skill-name>` command surface (S3).
    pub skills: Arc<sawyer_skills::Catalog>,
    /// Optional first user turn to submit automatically on startup. A host sets
    /// this when kicking off work in a fresh worktree from chat (`sawyer -i
    /// "<prompt>"`): the TUI opens, the prompt is recorded as the first user
    /// message, and the agent starts on it — then stays interactive. `None` (or
    /// whitespace-only) opens an idle TUI as before.
    pub initial_prompt: Option<String>,
    /// Whether `/<skill-name>` commands are active (`enableSkillCommands`).
    pub enable_skill_commands: bool,
    /// Whether interactive mode runs a daily passive update check (`checkForUpdates`).
    pub check_for_updates: Option<bool>,
    /// Color theme preset (`dark`, `light`, or `ansi`) from settings.
    pub theme: Option<String>,
    /// How background sub-agent completions are delivered to the parent
    /// (`subagentJoinMode`): `Smart` group-join (default) or `Async`.
    pub join_mode: sawyer_subagents::JoinMode,
    /// Group-join straggler window (`subagentGroupTimeoutSecs`): how long a smart
    /// group waits for its remaining members after the first completes.
    pub group_timeout: std::time::Duration,
    /// The shared `ask_user` rendezvous. The shell `attach`es it (marking a live
    /// user present) and hands it to the reducer so the `ask_user` panel can
    /// resolve the blocked tool.
    pub ask_broker: Arc<sawyer_tools::AskBroker>,
}

/// Internal UI events multiplexed onto one channel.
enum UiEvent {
    Key(KeyEvent),
    /// A bracketed-paste payload — inserted into the editor atomically.
    Paste(String),
    Agent(Box<AgentEvent>),
    /// A new state of a nested call of the run.
    Nested(Box<sawyer_agent::composition::NestedToolCall>),
    PromptDone,
    CompactionDone(ManualCompactionOutcome),
    JobsChanged,
    /// A foreground or background `ask_user` call opened or was cancelled.
    Ask(sawyer_tools::ask_user::AskEvent),
    /// A background model-catalog refresh finished.
    ModelsRefreshed(Vec<Model>),
    /// A background `@file` workspace walk finished.
    FileIndexLoaded(Vec<String>),
    /// A passive 24-hour check found a newer standalone release.
    UpdateAvailable(String),
    /// Terminal was resized — redraw at the new size (ratatui autoresizes in `draw`).
    Redraw,
    /// A background sub-agent emitted a progress snapshot.
    SubagentProgress(Box<sawyer_subagents::SubagentRecord>),
    /// One or more background sub-agents reached a terminal state.
    SubagentCompleted(Vec<sawyer_subagents::SubagentRecord>),
    /// A realtime peer agent message pushed by the embedding host.
    HostMessage(Box<ingress::HostMessage>),
}

struct ManualCompactionTask {
    signal: AbortSignal,
    handle: tokio::task::JoinHandle<()>,
    // Keep each group intact until the summary no longer depends on the checkpoint.
    deferred_children: Vec<Vec<sawyer_subagents::SubagentRecord>>,
}

enum ManualCompactionOutcome {
    Compacted {
        before: usize,
        after: usize,
        omission: sawyer_agent::compaction::InputOmission,
    },
    Nothing,
    Cancelled,
    Failed(String),
    RebuildFailed(String),
}

impl ManualCompactionOutcome {
    fn apply(self, app: &mut App) {
        app.end_manual_compaction();
        match self {
            Self::Compacted {
                before,
                after,
                omission,
            } => app.push_compaction_notices(
                before,
                after,
                omission.omitted_messages,
                omission.truncated_items,
            ),
            Self::Nothing => app
                .items
                .push(Item::System("nothing to compact yet".into())),
            Self::Cancelled => {
                app.items.push(Item::Notice {
                    text: "compaction cancelled — full context kept".into(),
                    tone: NoticeTone::Calm,
                });
                app.queued_held = !app.queued.is_empty();
            }
            Self::Failed(error) => app.compaction_failed(&error),
            Self::RebuildFailed(error) => app
                .items
                .push(Item::Error(format!("compact rebuild failed: {error}"))),
        }
    }
}

/// Lifecycle phase for the background stdin reader thread.
enum GatePhase {
    Starting,
    Running,
    Pausing(Option<oneshot::Sender<()>>),
    Paused,
    Shutdown,
}

/// Synchronizes startup, `$EDITOR` pause/resume handoffs, and shutdown with the
/// background stdin thread without spin-sleeping.
struct InputGate {
    phase: Mutex<GatePhase>,
    cv: Condvar,
}

impl InputGate {
    fn new() -> Self {
        Self {
            phase: Mutex::new(GatePhase::Starting),
            cv: Condvar::new(),
        }
    }

    fn lock_phase(&self) -> MutexGuard<'_, GatePhase> {
        self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Release the reader thread after startup terminal queries complete.
    fn start(&self) {
        let mut phase = self.lock_phase();
        if matches!(*phase, GatePhase::Starting) {
            *phase = GatePhase::Running;
            self.cv.notify_all();
        }
    }

    /// Request a pause and wait for the reader thread to acknowledge that it
    /// parked. Return `true` when the thread is parked.
    async fn pause(&self, timeout: Duration) -> bool {
        let ack_rx = {
            let mut phase = self.lock_phase();
            match &*phase {
                GatePhase::Running => {
                    let (ack_tx, ack_rx) = oneshot::channel();
                    *phase = GatePhase::Pausing(Some(ack_tx));
                    self.cv.notify_all();
                    ack_rx
                }
                GatePhase::Paused => return true,
                GatePhase::Starting | GatePhase::Pausing(_) | GatePhase::Shutdown => return false,
            }
        };
        if matches!(tokio::time::timeout(timeout, ack_rx).await, Ok(Ok(()))) {
            return true;
        }
        // Timed out or dropped: revert so the reader thread cannot stay stuck.
        let mut phase = self.lock_phase();
        if matches!(*phase, GatePhase::Pausing(_) | GatePhase::Paused) {
            *phase = GatePhase::Running;
            self.cv.notify_all();
        }
        false
    }

    /// Resume the reader thread after an external editor returns.
    fn resume(&self) {
        let mut phase = self.lock_phase();
        if matches!(*phase, GatePhase::Paused | GatePhase::Pausing(_)) {
            *phase = GatePhase::Running;
            self.cv.notify_all();
        }
    }

    /// Stop the reader thread and wake it from any wait state.
    fn shutdown(&self) {
        let mut phase = self.lock_phase();
        *phase = GatePhase::Shutdown;
        self.cv.notify_all();
    }

    /// Block the reader thread until it is allowed to poll stdin, or return
    /// `false` if shutdown was requested.
    fn wait_until_running(&self) -> bool {
        let mut phase = self.lock_phase();
        loop {
            match &mut *phase {
                GatePhase::Starting | GatePhase::Paused => {
                    phase = self.cv.wait(phase).unwrap_or_else(|e| e.into_inner());
                }
                GatePhase::Pausing(ack) => {
                    let tx = ack.take();
                    *phase = GatePhase::Paused;
                    if let Some(tx) = tx {
                        let _ = tx.send(());
                    }
                    phase = self.cv.wait(phase).unwrap_or_else(|e| e.into_inner());
                }
                GatePhase::Running => return true,
                GatePhase::Shutdown => return false,
            }
        }
    }

    /// Park while the process is backgrounded off the controlling tty, waking
    /// early if pause or shutdown is requested.
    #[cfg(unix)]
    fn wait_backgrounded(&self, delay: Duration) {
        let phase = self.lock_phase();
        if matches!(*phase, GatePhase::Running) {
            let _ = self.cv.wait_timeout(phase, delay);
        }
    }
}

/// Whether our controlling terminal's foreground process group is ours — i.e. a
/// blocking read of it will actually block rather than erroring. Returns `false`
/// only when we've been backgrounded off a real tty (its foreground group differs
/// from ours), the case where reading would spin. When stdin isn't a job-control
/// terminal (`tcgetpgrp` fails) there's nothing to respect, so we report
/// foreground and let the normal poll path run.
#[cfg(unix)]
fn input_is_foreground() -> bool {
    // SAFETY: both calls take no pointers and only read kernel job-control state.
    unsafe {
        let fg = libc::tcgetpgrp(libc::STDIN_FILENO);
        fg == -1 || fg == libc::getpgrp()
    }
}

/// Windows' console backend reports a genuine key-release event for every
/// keystroke — derived unconditionally from the raw Win32 `KEY_EVENT_RECORD`,
/// independent of any Kitty enhancement-flag negotiation (see crossterm's
/// `event/sys/windows/parse.rs`). Unix only ever reports `Press` here, since
/// this app never requests `KeyboardEnhancementFlags::REPORT_EVENT_TYPES` (only
/// `DISAMBIGUATE_ESCAPE_CODES`, which doesn't affect event-kind reporting).
/// Forwarding `Release` double-processes every keystroke on Windows; `Press`
/// and `Repeat` are unaffected, so held-key autorepeat still works.
fn is_key_release(kind: KeyEventKind) -> bool {
    kind == KeyEventKind::Release
}

/// Env var the embedder sets to disable Ctrl-C-to-quit (so a user can't
/// inadvertently exit by mashing Ctrl-C). Any non-empty value enables it.
/// Ctrl-C then aborts a turn or clears the draft. Ctrl-D exits Sawyer.
const ENV_NO_CTRL_C_EXIT: &str = "SAWYER_NO_CTRL_C_EXIT";

/// Whether we pushed the keyboard-enhancement (kitty) stack this run. A static
/// so the panic hook — which can't capture per-run locals — can pop it exactly
/// once. `swap`ped to `false` on the first restore so a later restore (guard
/// drop after a panic-hook restore) can't underflow the terminal's stack.
static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

/// Undo every terminal mode the interactive shell turns on, in reverse order,
/// then hand the terminal back (cooked mode, primary screen).
///
/// Idempotent and panic-safe: called from both [`TerminalGuard::drop`] on the
/// normal/early-return path and [`install_panic_hook`] on a panic. Without this,
/// an abnormal exit leaves bracketed paste on while ratatui's own restore has
/// already dropped raw mode — so the cooked tty echoes control reports as literal
/// text and the terminal is wedged. See the bracketed-paste setup in [`run`].
fn restore_terminal() {
    // Close any open synchronized update (DECSET 2026) so a panic mid-frame can't
    // leave the terminal buffering updates (frozen); harmless if none is open.
    let _ = execute!(std::io::stdout(), EndSynchronizedUpdate);
    // Pop the kitty stack exactly once, and only if we pushed it.
    if KEYBOARD_ENHANCED.swap(false, Ordering::AcqRel) {
        let _ = execute!(std::io::stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    // Disables raw mode (and leaves the alternate screen, a no-op since the inline
    // dock never entered it).
    ratatui::restore();
}

/// Wrap the current panic hook so the terminal is restored *before* the panic
/// message prints. ratatui's `init()` hook restores raw mode + the alternate
/// screen, but not the mouse capture / bracketed paste we enable separately;
/// this closes that gap, then chains to the original hook so the backtrace still
/// prints to a now-cooked terminal.
fn install_panic_hook() {
    let original = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        original(info);
    }));
}

/// RAII restore for the normal and early-return paths: dropping it (at the end
/// of [`run`], or while unwinding a panic) restores the terminal via
/// [`restore_terminal`]. Pairs with [`install_panic_hook`] to cover both
/// `panic = "unwind"` (drop runs) and `panic = "abort"` (only the hook runs).
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

pub async fn run(opts: InteractiveOptions) -> ExitCode {
    if !std::io::stdout().is_terminal() {
        eprintln!("sawyer: interactive mode requires a terminal (stdout is not a TTY).");
        eprintln!("Use a prompt argument, --print, --json, or sawyer acp instead.");
        return ExitCode::from(2);
    }

    let InteractiveOptions {
        draft,
        startup_warnings,
        jobs,
        job_timeout,
        session,
        limits,
        request,
        system,
        compaction_settings,
        runtime_skills,
        remote,
        surfaces,
        models,
        cwd,
        sessions_root,
        env,
        full_tools,
        model_catalog,
        notice,
        subagent_manager,
        skills,
        enable_skill_commands,
        check_for_updates,
        theme: theme_setting,
        join_mode,
        group_timeout,
        ask_broker,
        initial_prompt,
    } = opts;

    let theme_env = std::env::var(theme::ENV_THEME).ok();
    let (preset, theme_warning) =
        theme::ThemeKind::resolve(theme_setting.as_deref(), theme_env.as_deref());
    theme::set_theme(preset);

    let commands = skills
        .entries()
        .iter()
        .map(|s| (s.metadata.name.as_str(), s.metadata.description.as_str()))
        .collect::<Vec<_>>();
    let mut parent = Parent {
        session,
        limits,
        model: request,
        system,
        job_timeout,
        jobs: jobs.clone(),
        compaction: compaction_settings,
        skills: runtime_skills,
        remote,
        surfaces,
        lists: ModeLists::new(full_tools, env),
        end: None,
        reported: Default::default(),
    };
    let mut app = match (
        parent.session.composition.session_metadata(),
        parent.session.composition.idle_history(),
    ) {
        (Ok((header, _)), Ok(history)) => match history
            .messages_with_nested()
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(messages) => {
                let mut app = App::new(AppInit {
                    models,
                    model: parent.model.model.clone(),
                    thinking: parent.model.reasoning,
                    source_label: model_catalog.display_label(),
                    git_branch: current_branch(&cwd).as_deref(),
                    cwd: display_cwd(&cwd),
                    cwd_path: cwd.clone(),
                    session_name: header.name,
                    initial_messages: &messages,
                    skills: &commands,
                    enable_skill_commands,
                });
                for text in history.pending_child_reports() {
                    app.items.push(Item::System(format!(
                        "[pending subagent result] {}",
                        crate::held_output::TerminalText(text)
                    )));
                }
                app
            }
            Err(error) => {
                drop(draft);
                eprintln!("sawyer: session: {error}");
                return ExitCode::from(2);
            }
        },
        (Err(error), _) | (_, Err(error)) => {
            drop(draft);
            eprintln!("sawyer: session: {error}");
            return ExitCode::from(2);
        }
    };
    app.items
        .extend(startup_warnings.into_iter().map(Item::Warning));
    if let Some(warning) = theme_warning {
        app.items.push(Item::Warning(warning));
    }
    for error in parent.session.observations.drain(..) {
        app.items.push(Item::Warning(format!(
            "session: {}: {}",
            error.path.display(),
            error.problem
        )));
    }
    for diagnostic in parent.session.cleanup_diagnostics.drain(..) {
        app.items.push(Item::Warning(diagnostic));
    }
    for event in std::mem::take(&mut parent.session.recovery).into_recovery_events() {
        app.on_agent_event(&event);
    }

    // Let the embedder disable Ctrl-C-to-quit so users cannot exit by mistake.
    app.disable_ctrl_c_quit = std::env::var_os(ENV_NO_CTRL_C_EXIT).is_some_and(|v| !v.is_empty());

    // No ingress, broker, or input reader can act on a partial session.
    let mut draft_action = Action::None;
    let terminal = match draft {
        Some(draft) => match draft.finish() {
            Ok(Some((terminal, editor))) => {
                draft_action = app.adopt_draft(editor);
                Ok(terminal)
            }
            Ok(None) => return ExitCode::SUCCESS,
            Err(error) => Err(error),
        },
        None => setup_terminal(&app),
    };
    let (terminal, _terminal_guard) = match terminal {
        Ok(terminal) => terminal,
        Err(error) => {
            eprintln!("sawyer: could not initialize terminal: {error}");
            return ExitCode::FAILURE;
        }
    };

    // A live user is present: `ask_user` blocks for a real answer and resolves
    // through this broker.
    ask_broker.attach();
    app.ask_broker = Some(ask_broker.clone());

    let emit_ask_osc = std::env::var_os("SAWYER_ASK_OSC").is_some();
    let emit_fleet_osc = std::env::var_os("SAWYER_FLEET_OSC").is_some();
    let emit_state_osc = std::env::var("SAWYER_STATE_OSC").as_deref() != Ok("0");
    app.emit_fleet_osc = emit_fleet_osc;

    if let Some(notice) = notice {
        app.items.push(Item::System(notice));
    }
    if let Some(update_notice) = crate::update::startup_cached_notice(check_for_updates) {
        app.set_update_notice(update_notice);
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<UiEvent>();

    {
        let (update_tx, update_rx) = tokio::sync::oneshot::channel();
        crate::update::spawn_startup_check(check_for_updates, update_tx);
        let ui_tx = tx.clone();
        tokio::spawn(async move {
            if let Ok(notice) = update_rx.await {
                let _ = ui_tx.send(UiEvent::UpdateAvailable(notice));
            }
        });
    }

    {
        let mut ask_rx = ask_broker.subscribe();
        let ui_tx = tx.clone();
        tokio::spawn(async move {
            while let Some(event) = ask_rx.recv().await {
                if ui_tx.send(UiEvent::Ask(event)).is_err() {
                    break;
                }
            }
        });
    }

    let ingress = ingress::IngressConfig::from_env().map(|config| {
        let (ingress_tx, mut ingress_rx) = mpsc::unbounded_channel();
        let ui_tx = tx.clone();
        tokio::spawn(async move {
            while let Some(msg) = ingress_rx.recv().await {
                if ui_tx.send(UiEvent::HostMessage(Box::new(msg))).is_err() {
                    break;
                }
            }
        });
        ingress::IngressHandle::start(config, ingress_tx)
    });

    {
        let sink_tx = tx.clone();
        subagent_manager.set_on_complete(
            join_mode,
            group_timeout,
            Box::new(move |batch| {
                let _ = sink_tx.send(UiEvent::SubagentCompleted(batch));
            }),
        );
    }

    {
        let sink_tx = tx.clone();
        subagent_manager.set_on_progress(Box::new(move |record| {
            let _ = sink_tx.send(UiEvent::SubagentProgress(Box::new(record)));
        }));
    }

    subagent_manager.bind_parent_session(&parent.session);

    // Background thread: read terminal input and forward key and paste events.
    // The gate blocks reads until startup terminal queries finish, pauses cleanly
    // for `$EDITOR` detours, and wakes immediately on shutdown.
    let input_gate = Arc::new(InputGate::new());
    let input_tx = tx.clone();
    let thread_gate = Arc::clone(&input_gate);
    let input_thread = std::thread::spawn(move || {
        while thread_gate.wait_until_running() {
            #[cfg(unix)]
            if !input_is_foreground() {
                thread_gate.wait_backgrounded(Duration::from_millis(200));
                continue;
            }
            match event::poll(Duration::from_millis(150)) {
                Ok(true) => match event::read() {
                    Ok(Event::Key(key)) if is_key_release(key.kind) => {}
                    Ok(Event::Key(key)) => {
                        if input_tx.send(UiEvent::Key(key)).is_err() {
                            break;
                        }
                    }
                    Ok(Event::Paste(text)) => {
                        if input_tx.send(UiEvent::Paste(text)).is_err() {
                            break;
                        }
                    }
                    Ok(Event::Resize(_, _)) => {
                        if input_tx.send(UiEvent::Redraw).is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                },
                Ok(false) => {}
                Err(_) => break,
            }
        }
    });

    parent.refresh_held(&mut app);
    let initial_prompt = if app.mode.is_held() {
        if let Some(prompt) = initial_prompt {
            app.editor.set_text(&prompt);
        }
        None
    } else {
        initial_prompt
    };

    let mut shell = InteractiveShell {
        jobs,
        app,
        parent,
        active: None,
        manual_compaction: None,
        terminal,
        view_cache: view::ViewCache::default(),
        input_gate: Arc::clone(&input_gate),
        cwd,
        sessions_root,
        tx,
        model_catalog,
        subagent_manager: Arc::clone(&subagent_manager),
        skills,
        emit_ask_osc,
        ask_osc_emitted: None,
        emit_fleet_osc,
        emit_state_osc,
        state_osc: state_osc::StateOscTracker::default(),
        ingress,
        host_steer_boundary: false,
        seen_subagents: HashSet::new(),
        terminal_error: None,
    };
    if matches!(draft_action, Action::LoadFileIndex) {
        shell.load_file_index();
    }
    shell.redraw();

    if let Some(prompt) = initial_prompt {
        let action = shell.app.seed_prompt(prompt);
        if !matches!(action, Action::None) {
            shell.apply_action(action).await;
            shell.redraw();
        }
    }

    // Coalesce streaming bursts and cap redraws to ~30fps.
    // Discrete events (keys, resize, tool start, message end) draw at once.
    const FRAME: Duration = Duration::from_millis(33);
    const MAX_EVENT_BATCH: usize = 128;
    const SPINNER_TICK: Duration = Duration::from_millis(100);
    let mut last_draw = Instant::now();
    let mut dirty = false;

    // Startup terminal queries are done; release the input reader thread.
    input_gate.start();
    shell.sync_state_osc();

    while !shell.app.should_quit {
        let next = if dirty {
            match tokio::time::timeout(
                FRAME,
                tasks::next_with_jobs(&mut rx, &mut shell.active, &shell.jobs),
            )
            .await
            {
                Ok(Some(ev)) => Some(ev),
                Ok(None) => break,
                Err(_) => None,
            }
        } else if shell.app.is_streaming()
            || shell.app.is_compacting()
            || shell.app.has_active_subagents()
            || !shell.app.running_jobs.is_empty()
            || matches!(shell.app.mode, app::Mode::Tasks)
        {
            match tokio::time::timeout(
                SPINNER_TICK,
                tasks::next_with_jobs(&mut rx, &mut shell.active, &shell.jobs),
            )
            .await
            {
                Ok(Some(ev)) => Some(ev),
                Ok(None) => break,
                Err(_) => None,
            }
        } else {
            match tasks::next_with_jobs(&mut rx, &mut shell.active, &shell.jobs).await {
                Some(ev) => Some(ev),
                None => break,
            }
        };

        let Some(ev) = next else {
            if !shell.app.running_jobs.is_empty() || matches!(shell.app.mode, app::Mode::Tasks) {
                shell.sync_running_jobs();
            }
            shell.redraw();
            last_draw = Instant::now();
            dirty = false;
            continue;
        };

        let mut force = shell.process_event(ev).await;
        for _ in 1..MAX_EVENT_BATCH {
            if shell.app.should_quit {
                break;
            }
            let Some(Some(ev)) = next_event(&mut rx, &mut shell.active).now_or_never() else {
                break;
            };
            force |= shell.process_event(ev).await;
        }

        force |= shell.flush_host_messages();

        if shell.emit_ask_osc {
            sync_ask_osc(&shell.app, &mut shell.ask_osc_emitted);
        }
        shell.sync_state_osc();

        if shell.terminal_error.is_some() {
            break;
        }

        dirty = true;
        if force || last_draw.elapsed() >= FRAME {
            shell.redraw();
            last_draw = Instant::now();
            dirty = false;
        }
    }

    if let Some(task) = shell.manual_compaction.take() {
        task.signal.abort();
        task.handle.abort();
        let _ = task.handle.await;
    }
    if shell.terminal_error.is_none() {
        shell.finish_inline();
    }

    // Report failure for any host messages that arrived or remained queued before exit.
    while let Ok(ev) = rx.try_recv() {
        if let UiEvent::HostMessage(msg) = ev {
            shell.fail_host_message(msg.id, "session exited");
        }
    }
    shell.fail_queued_host_messages("session exited");

    let InteractiveShell {
        jobs,
        active,
        parent,
        ingress,
        terminal_error,
        ..
    } = shell;

    drop(active);
    ask_broker.dismiss_all();
    crate::jobs::shutdown(&jobs).await;
    if let Some(ingress) = ingress {
        ingress.finish(Duration::from_millis(500)).await;
    }
    input_gate.shutdown();
    subagent_manager.abort_all();
    subagent_manager.dispose().await;
    if let Some(remote) = parent.remote {
        remote.close().await;
    }
    let _ = input_thread.join();
    if let Some(error) = terminal_error {
        restore_terminal();
        eprintln!("sawyer: {error}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Owns the live TUI session, terminal adapter, and IO dependencies for the
/// interactive event loop.
struct InteractiveShell {
    jobs: sawyer_agent::JobSupervisor,
    app: App,
    parent: Parent,
    active: Option<RunStream>,
    manual_compaction: Option<ManualCompactionTask>,
    terminal: InteractiveTerminal,
    view_cache: view::ViewCache,
    input_gate: Arc<InputGate>,
    cwd: PathBuf,
    sessions_root: PathBuf,
    tx: mpsc::UnboundedSender<UiEvent>,
    model_catalog: Arc<crate::model_catalog::ModelSource>,
    subagent_manager: Arc<sawyer_subagents::SubagentManager>,
    skills: Arc<sawyer_skills::Catalog>,
    emit_ask_osc: bool,
    ask_osc_emitted: Option<String>,
    emit_fleet_osc: bool,
    emit_state_osc: bool,
    state_osc: state_osc::StateOscTracker,
    ingress: Option<ingress::IngressHandle>,
    host_steer_boundary: bool,
    seen_subagents: HashSet<String>,
    terminal_error: Option<String>,
}

type GuardedTerminal = (InteractiveTerminal, TerminalGuard);

fn setup_terminal(app: &App) -> std::io::Result<GuardedTerminal> {
    // Arm restoration before enabling raw mode or issuing terminal queries.
    install_panic_hook();
    let guard = TerminalGuard;
    let terminal = init_inline(app)?;
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    if supports_keyboard_enhancement().unwrap_or(false) {
        let _ = execute!(
            std::io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
        KEYBOARD_ENHANCED.store(true, Ordering::Release);
    }
    Ok((terminal, guard))
}

/// Cursor queries must never compete with the event reader.
/// Later viewport changes use cached positions.
fn init_inline(app: &App) -> std::io::Result<InteractiveTerminal> {
    ratatui::crossterm::terminal::enable_raw_mode()?;
    let (width, rows) = ratatui::crossterm::terminal::size()?;
    InlineTerminal::new(
        CrosstermBackend::new(std::io::stdout()),
        view::dock_height(app, rows, width),
    )
}

impl InteractiveShell {
    /// Emit an OSC 5524 update if interactive readiness state changed.
    fn sync_state_osc(&mut self) {
        if self.emit_state_osc {
            self.state_osc.sync(&self.app);
        }
    }

    fn ack_host_message(&self, id: String) {
        if let Some(ingress) = &self.ingress {
            ingress.ack(id);
        }
    }

    fn fail_host_message(&self, id: String, reason: impl Into<String>) {
        if let Some(ingress) = &self.ingress {
            ingress.fail(id, reason);
        }
    }

    fn fail_queued_host_messages(&mut self, reason: &str) {
        for msg in self.app.take_queued_host_messages() {
            self.fail_host_message(msg.id, reason);
        }
    }

    /// Admit queued host messages when idle or at a mid-turn steer boundary.
    ///
    /// Return `true` when transcript or turn state changed and needs a redraw.
    fn flush_host_messages(&mut self) -> bool {
        if self.manual_compaction.is_some() || self.app.queued_messages.is_empty() {
            self.host_steer_boundary = false;
            return false;
        }

        if self.active.is_none() {
            self.host_steer_boundary = false;
            if !self.app.mode.is_normal() || self.app.has_held_inputs || self.app.queued_held {
                return false;
            }
            let batch = self.app.take_queued_host_messages();
            let combined = ingress::coalesce_messages(&batch);
            let msg = user_message(combined);
            let prev_items = self.app.items.len();
            match self.parent.start(
                &mut self.app,
                &mut self.active,
                ParentTurn::Prompt(&msg, None, HeldAction::Refuse),
            ) {
                PromptAdmission::Saved => {
                    self.app.queued_held = false;
                    self.app.turn_aborted = false;
                    for m in &batch {
                        self.ack_host_message(m.id.clone());
                    }
                    self.app.push_host_messages(batch);
                }
                PromptAdmission::Refused | PromptAdmission::Unknown => {
                    let reason = self.app.items[prev_items..]
                        .iter()
                        .rev()
                        .find_map(|item| match item {
                            Item::Error(text) => Some(text.clone()),
                            _ => None,
                        })
                        .unwrap_or_else(|| "session refused message".to_string());
                    for m in batch {
                        self.fail_host_message(m.id, reason.clone());
                    }
                }
            }
            return true;
        }

        if self.host_steer_boundary && self.app.has_steer_host_message() {
            self.host_steer_boundary = false;
            let batch = self.app.take_queued_host_messages();
            let combined = ingress::coalesce_messages(&batch);
            match self
                .parent
                .control(&mut self.active, RunControl::Steer(user_message(combined)))
            {
                Ok(()) => {
                    for m in &batch {
                        self.ack_host_message(m.id.clone());
                    }
                    self.app.push_host_messages(batch);
                }
                Err(error) => {
                    let reason = admission_error(&error);
                    self.app.items.push(Item::Error(reason.clone()));
                    for m in batch {
                        self.fail_host_message(m.id, reason.clone());
                    }
                }
            }
            return true;
        }

        self.host_steer_boundary = false;
        false
    }

    /// Commit history and its post-commit live height in one terminal operation,
    /// then paint the remaining dock within the same synchronized update.
    fn redraw(&mut self) {
        let _ = execute!(std::io::stdout(), BeginSynchronizedUpdate);
        let _ = self.terminal.autoresize();
        if let Ok(size) = self.terminal.size() {
            self.app.composer_width = view::composer_text_width(size.width);
        }
        self.flush_scrollback();
        let app = &self.app;
        let cache = &mut self.view_cache;
        let _ = self
            .terminal
            .draw(|frame| view::draw_dock(frame, app, cache));
        self.app
            .sync_held_row_count(self.view_cache.held_row_count());
        let _ = execute!(std::io::stdout(), EndSynchronizedUpdate);
    }

    /// Fold newly finalized transcript items and push them into native scrollback.
    fn flush_scrollback(&mut self) {
        let Ok(size) = self.terminal.size() else {
            return;
        };
        if size.width == 0 || size.height == 0 {
            return;
        }
        let width = size.width;
        let live_height = view::dock_height(&self.app, size.height, width);
        let (lines, reset) =
            view::drain_to_scrollback(&self.app, &mut self.view_cache.transcript, width);
        if reset {
            let _ = execute!(
                std::io::stdout(),
                Clear(ClearType::All),
                Clear(ClearType::Purge)
            );
            let _ = self.terminal.reset_viewport(live_height);
        }
        let _ = self.terminal.insert_history(lines, width, live_height);
    }

    /// Flush the tail of the transcript to scrollback and blank the dock on exit.
    fn finish_inline(&mut self) {
        self.flush_scrollback();
        let _ = self.terminal.clear();
    }

    /// Suspend the TUI, open the gated plan in `$EDITOR`, reload the file, and
    /// restore the inline viewport.
    async fn edit_plan_in_editor(&mut self) -> Result<(), String> {
        let Some(editor_cmd) = ["EDITOR", "VISUAL"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        else {
            self.app.items.push(Item::Warning(
                "no $EDITOR or $VISUAL set — cannot edit the plan".to_string(),
            ));
            return Ok(());
        };
        let Some(original) = self.app.mode.plan_gate().map(|p| p.plan.clone()) else {
            return Ok(());
        };
        let path = std::env::temp_dir().join(format!("sawyer-plan-{}.md", now_ms()));
        let Some(mut cmd) = build_editor_command(&editor_cmd, &path, self.model_catalog.key_env())
        else {
            self.app.items.push(Item::Warning(
                "invalid $EDITOR command — cannot edit the plan".to_string(),
            ));
            return Ok(());
        };
        if let Err(e) = tokio::fs::write(&path, &original).await {
            self.app
                .items
                .push(Item::Warning(format!("could not write the plan file: {e}")));
            return Ok(());
        }

        // 1. Park the input thread before handing the tty to the editor.
        if !self.input_gate.pause(Duration::from_millis(500)).await {
            self.app.items.push(Item::Warning(
                "could not pause input — plan unchanged".to_string(),
            ));
            let _ = tokio::fs::remove_file(&path).await;
            return Ok(());
        }

        // 2. Commit history and remove live chrome before handing over the cursor.
        self.finish_inline();
        restore_terminal();

        // 3. Run the editor with inherited stdio off the async runtime.
        let status = tokio::task::spawn_blocking(move || cmd.status()).await;

        // 4. Re-init the TUI, then resume the input thread.
        match init_inline(&self.app) {
            Ok(fresh) => self.terminal = fresh,
            Err(error) => {
                restore_terminal();
                return Err(format!(
                    "could not restore terminal: {error}; plan saved at {}",
                    path.display()
                ));
            }
        }
        let _ = execute!(std::io::stdout(), EnableBracketedPaste);
        if supports_keyboard_enhancement().unwrap_or(false) {
            let _ = execute!(
                std::io::stdout(),
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            );
            KEYBOARD_ENHANCED.store(true, Ordering::Release);
        }
        let _ = self.terminal.clear();
        self.input_gate.resume();

        let edited = tokio::fs::read_to_string(&path).await;
        let _ = tokio::fs::remove_file(&path).await;
        let status = match status {
            Ok(io_result) => io_result,
            Err(_) => {
                self.app.items.push(Item::Warning(
                    "editor task failed — plan unchanged".to_string(),
                ));
                return Ok(());
            }
        };
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => {
                self.app.items.push(Item::Warning(format!(
                    "editor exited with {s} — plan unchanged"
                )));
                return Ok(());
            }
            Err(e) => {
                self.app.items.push(Item::Warning(format!(
                    "could not run the editor: {e} — plan unchanged"
                )));
                return Ok(());
            }
        }
        let edited = match edited {
            Ok(text) => text,
            Err(e) => {
                self.app.items.push(Item::Warning(format!(
                    "could not read the edited plan: {e} — plan unchanged"
                )));
                return Ok(());
            }
        };
        if edited.trim().is_empty() {
            self.app.items.push(Item::Warning(
                "edited plan is empty — keeping the original".to_string(),
            ));
            return Ok(());
        }
        if edited == original {
            self.app.items.push(Item::Notice {
                text: "plan unchanged".to_string(),
                tone: app::NoticeTone::Calm,
            });
            return Ok(());
        }
        if let Some(plan) = self.app.mode.plan_gate_mut() {
            plan.plan = edited.clone();
            plan.edited = true;
            let title = plan.title.clone();
            self.app.items.push(Item::Plan {
                title,
                lines: markdown::render(&edited),
                edited: true,
            });
        }
        Ok(())
    }

    /// Handle one UI event against the live agent and session.
    /// Return `true` when the event requires an immediate redraw.
    async fn process_event(&mut self, ev: UiEvent) -> bool {
        match ev {
            UiEvent::Key(key) => {
                let action = self.app.on_key(key);
                self.apply_action(action).await;
                true
            }
            UiEvent::Paste(text) => {
                if self.app.mode.is_ask() {
                    if let Some((tool_call_id, outcome)) = ask::parse_answer_paste(&text) {
                        if self
                            .app
                            .mode
                            .ask()
                            .is_some_and(|s| s.tool_call_id == tool_call_id)
                        {
                            self.app.answer_ask_external(outcome);
                        }
                    }
                    return true;
                }
                if !self.app.mode.is_normal() {
                    return true;
                }
                let images = paste_images(
                    self.cwd.clone(),
                    text.clone(),
                    self.model_catalog.key_env().map(str::to_owned),
                )
                .await;
                let action = apply_paste(&mut self.app, &text, images);
                self.apply_action(action).await;
                true
            }
            UiEvent::Agent(event) => {
                self.parent.emit_surfaces();
                self.parent.reported.observe(&event, true);
                if matches!(event.as_ref(), AgentEvent::ToolExecutionEnd { .. }) {
                    self.host_steer_boundary = true;
                }
                let throttle = matches!(event.as_ref(), AgentEvent::MessageUpdate { .. });
                self.app.on_agent_event(&event);
                !throttle
            }
            UiEvent::Nested(call) => {
                self.app.on_nested_call(&call);
                true
            }
            UiEvent::PromptDone => {
                let completed = self.parent.finished(&mut self.app);
                self.app.end_turn();
                if self.app.on_prompt_done_plan_gate() {
                    return true;
                }
                if self.app.turn_aborted || !completed {
                    self.app.queued_held = !self.app.queued.is_empty()
                        || !self.app.queued_messages.is_empty()
                        || self
                            .parent
                            .session
                            .composition
                            .pending_message_count()
                            .unwrap_or(0)
                            > 0;
                }
                self.app.turn_aborted = false;
                if !self.app.queued_held {
                    if completed && self.parent.flush_chips(&mut self.app, &mut self.active) {
                        self.parent
                            .start(&mut self.app, &mut self.active, ParentTurn::Queued);
                    } else if !completed {
                        self.parent
                            .start(&mut self.app, &mut self.active, ParentTurn::Child);
                    }
                }
                true
            }
            UiEvent::ModelsRefreshed(fresh) => {
                self.app.replace_models_preserving_highlight(fresh);
                true
            }
            UiEvent::FileIndexLoaded(paths) => {
                self.app.set_file_index(paths);
                true
            }
            UiEvent::Redraw => true,
            UiEvent::CompactionDone(outcome) => {
                let Some(task) = self.manual_compaction.take() else {
                    return false;
                };
                outcome.apply(&mut self.app);
                if !self.app.queued_held
                    && !self.app.has_held_inputs
                    && !self.app.queued.is_empty()
                    && self.parent.flush_chips(&mut self.app, &mut self.active)
                {
                    self.parent
                        .start(&mut self.app, &mut self.active, ParentTurn::Queued);
                }
                self.update_jobs();
                for batch in task.deferred_children {
                    self.complete_subagents(batch);
                }
                // The event loop flushes host messages after the batch.
                true
            }
            UiEvent::JobsChanged => {
                // Jobs retain their events until update_jobs drains them.
                if self.manual_compaction.is_none() {
                    self.update_jobs();
                }
                true
            }
            UiEvent::Ask(event) => {
                match event {
                    sawyer_tools::ask_user::AskEvent::Opened {
                        id,
                        resolved,
                        raw_args,
                        ..
                    } => self.app.on_ask_opened(id, resolved, raw_args),
                    sawyer_tools::ask_user::AskEvent::Cancelled { id } => {
                        self.app.on_ask_cancelled(&id)
                    }
                }
                true
            }
            UiEvent::SubagentProgress(record) => {
                let is_runtime_job = self.jobs.job_output(&record.id).is_ok();
                if is_runtime_job {
                    if record.status.is_terminal() {
                        if self.app.subagents.iter().any(|v| v.id == record.id) {
                            self.app.upsert_subagent_from_record(&record);
                        }
                        return false;
                    }
                    let first = self.seen_subagents.insert(record.id.clone());
                    self.app.upsert_subagent_from_record(&record);
                    self.sync_running_jobs();
                    return first;
                }
                if self.parent.expects_child(&mut self.app, &record) {
                    let first = self.seen_subagents.insert(record.id.clone());
                    self.app.upsert_subagent_from_record(&record);
                    return first;
                }
                false
            }
            UiEvent::SubagentCompleted(batch) => {
                if let Some(task) = &mut self.manual_compaction {
                    task.deferred_children.push(batch);
                } else {
                    self.complete_subagents(batch);
                }
                true
            }
            UiEvent::HostMessage(msg) => {
                if let Err((id, reason)) = self.app.enqueue_host_message(*msg) {
                    self.fail_host_message(id, reason);
                }
                true
            }
            UiEvent::UpdateAvailable(notice) => {
                if self.app.set_update_notice(notice.clone()) {
                    self.app.items.push(Item::System(notice));
                }
                true
            }
        }
    }

    fn complete_subagents(&mut self, batch: Vec<sawyer_subagents::SubagentRecord>) {
        let mut to_notify = Vec::new();
        for record in &batch {
            self.seen_subagents.remove(&record.id);
            let consumed = record.result_consumed
                || self
                    .subagent_manager
                    .get_record_snapshot(&record.id)
                    .is_some_and(|r| r.result_consumed);
            if consumed {
                if self.parent.expects_child(&mut self.app, record) {
                    if self.emit_fleet_osc {
                        fleet_osc::write_osc(&fleet_osc::osc_fleet_bytes(record));
                    }
                    self.app.remove_subagent(&record.id);
                }
            } else {
                to_notify.push(record);
            }
        }
        if !to_notify.is_empty() {
            self.parent
                .deliver_children(&mut self.app, &mut self.active, &to_notify);
        }
        if matches!(self.app.mode, app::Mode::Tasks) && self.app.active_task_count() == 0 {
            self.app.mode = app::Mode::Normal;
            self.app.promote_pending_ask();
        }
    }

    /// Persist a model choice as the global default and record it in the session.
    async fn persist_model_choice(&mut self, model: Model) {
        let settings_path = crate::config::paths::global_settings_path();
        let result = match self.model_catalog.as_ref() {
            crate::model_catalog::ModelSource::Account(account) => {
                account.remember(&model.id).await
            }
            _ => crate::config::settings::persist_default_model(&settings_path, &model.id)
                .map_err(|e| e.to_string()),
        };
        if let Err(e) = result {
            self.app
                .items
                .push(Item::Error(format!("could not save default model: {e}")));
        }
        if self.parent.session.location.is_some() {
            if let Err(error) = self
                .parent
                .session
                .composition
                .write_model_change(&model.provider, &model.id)
            {
                self.app
                    .items
                    .push(Item::Error(format!("session record failed: {error}")));
            }
        }
        self.subagent_manager.set_parent_model(model);
    }

    /// Re-fetch the configured model catalog and replace the in-memory list.
    async fn refresh_models(&mut self) {
        match self.model_catalog.fetch_models().await {
            Ok(fresh) if !fresh.is_empty() => self.app.models = fresh,
            Ok(_) => {}
            Err(e) => self
                .app
                .items
                .push(Item::System(format!("could not refresh models: {e}"))),
        }
    }

    /// Give the session the tool list of the mode of the app. `false`: the
    /// session did not take it, and the app has the mode before the change.
    fn apply_agent_mode(&mut self) -> bool {
        match self.parent.apply_mode(&self.app) {
            Ok(_) => {
                self.app.agent_mode_applied();
                true
            }
            Err(reason) => {
                self.app.agent_mode_refused(&reason);
                false
            }
        }
    }

    async fn apply_action(&mut self, action: Action) {
        match action {
            Action::None => {}
            Action::Quit => self.app.should_quit = true,
            Action::Tasks(args) => self.show_tasks(args),
            Action::CancelTask { id, is_subagent } => self.cancel_task(&id, is_subagent),
            Action::InspectTask { id, is_subagent } => self.inspect_task(&id, is_subagent),
            Action::Background => {
                if let Err(error) = self.jobs.background_latest() {
                    self.app.items.push(Item::System(error.to_string()));
                }
            }
            Action::Abort => {
                self.jobs.suppress_wakes();
                if let Err(e) = self.parent.control(&mut self.active, RunControl::Abort) {
                    self.app.items.push(Item::Error(admission_error(&e)));
                }
            }
            Action::SetModel(model) => {
                self.persist_model_choice(*model).await;
            }
            Action::ApplyAgentMode => {
                // One commit gives the session the list of the new mode. A
                // live run gets it at once: see `ModeLists::set`.
                self.apply_agent_mode();
            }
            Action::ApprovePlan(prompt_text) => {
                // The approval starts build mode. The run starts only if the
                // session took the list of build mode.
                if self.apply_agent_mode() {
                    self.parent.start(
                        &mut self.app,
                        &mut self.active,
                        ParentTurn::Prompt(&user_message(prompt_text), None, HeldAction::Refuse),
                    );
                }
            }
            Action::PlanGateDismissed => {
                if !self.app.queued_held {
                    self.parent
                        .start(&mut self.app, &mut self.active, ParentTurn::Queued);
                }
            }
            Action::EditPlan => {
                if let Err(error) = self.edit_plan_in_editor().await {
                    self.terminal_error = Some(error);
                    self.app.should_quit = true;
                }
            }
            Action::LoadFileIndex => self.load_file_index(),
            Action::RefreshModels => {
                let catalog = Arc::clone(&self.model_catalog);
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    if let Ok(fresh) = catalog.fetch_models().await {
                        if !fresh.is_empty() {
                            let _ = tx.send(UiEvent::ModelsRefreshed(fresh));
                        }
                    }
                });
            }
            Action::SwitchModel(query) => {
                self.refresh_models().await;
                match self.app.resolve_model(&query) {
                    Some(model) => {
                        if let Action::SetModel(chosen) = self.app.apply_model(model) {
                            self.persist_model_choice(*chosen).await;
                        }
                    }
                    None => self
                        .app
                        .items
                        .push(Item::Error(format!("no model matching '{query}'"))),
                }
            }
            Action::SetThinking(level) => {
                let label = app::thinking_label(level);
                let settings_path = crate::config::paths::global_settings_path();
                if let Err(e) =
                    crate::config::settings::persist_default_thinking_level(&settings_path, label)
                {
                    self.app
                        .items
                        .push(Item::Error(format!("could not save thinking level: {e}")));
                }
                if self.parent.session.location.is_some() {
                    if let Err(e) = self
                        .parent
                        .session
                        .composition
                        .write_thinking_level_change(label)
                    {
                        self.app
                            .items
                            .push(Item::Error(format!("session record failed: {e}")));
                    }
                }
            }
            Action::Steer(text) => {
                match self.parent.control(
                    &mut self.active,
                    RunControl::Steer(user_message(text.clone())),
                ) {
                    Ok(()) => self.app.items.push(Item::User(format!("⤷ {text}"))),
                    Err(error) => {
                        if !error.is_storage_failure() {
                            self.app.editor.set_text(&text);
                        }
                        self.app.items.push(Item::Error(admission_error(&error)));
                    }
                }
            }
            Action::SteerSubagent { id, text } => {
                if let Err(e) = self.subagent_manager.steer(&id, &text) {
                    self.app
                        .items
                        .push(Item::Warning(format!("could not steer sub-agent: {e}")));
                }
            }
            Action::FlushQueued => {
                self.app.turn_aborted = false;
                self.app.queued_held = false;
                if self.parent.flush_chips(&mut self.app, &mut self.active) {
                    self.parent
                        .start(&mut self.app, &mut self.active, ParentTurn::Queued);
                }
                self.flush_host_messages();
            }
            Action::ReviewHeld => self.parent.refresh_held(&mut self.app),
            Action::DropHeld => match self.parent.session.composition.drop_held() {
                Ok(()) => self.app.close_held(),
                Err(error) => self.app.held_error(held::error_text(&error)),
            },
            Action::SendPrompt(_) | Action::SendHeld => {
                let (text, choice) = match action {
                    Action::SendPrompt(text) if self.app.has_held_inputs => {
                        self.app.editor.set_text(&text);
                        self.parent.refresh_held(&mut self.app);
                        return;
                    }
                    Action::SendPrompt(text) => (text, HeldAction::Refuse),
                    Action::SendHeld => {
                        if let Err(error) = self.parent.check_held_send() {
                            self.app.held_error(error);
                            return;
                        }
                        let text = self.app.editor.text();
                        if text.trim().is_empty() && self.app.pending_images.is_empty() {
                            self.parent
                                .start(&mut self.app, &mut self.active, ParentTurn::Held);
                            if self.active.is_some() {
                                self.app.close_held();
                            }
                            return;
                        }
                        self.app.editor.clear();
                        (text, HeldAction::Send)
                    }
                    _ => unreachable!(),
                };
                let attached_images = self.app.pending_images.len();
                let mut send_text = text.clone();
                let existing: Vec<String> = App::mentions_in(&text)
                    .into_iter()
                    .filter(|m| resolve_mention_path(&self.cwd, m).is_some_and(|p| p.is_file()))
                    .collect();
                if !existing.is_empty() {
                    match crate::input::process_file_mentions(&self.cwd, &existing) {
                        Ok(processed) => {
                            if !processed.text.is_empty() {
                                send_text = format!("{text}\n\n{}", processed.text);
                            }
                            self.app.pending_images.extend(processed.images);
                        }
                        Err(e) => self.app.items.push(Item::Error(format!("@file: {e}"))),
                    }
                }
                let content = self.app.take_user_content(send_text);
                let message = UserMessage {
                    content,
                    timestamp: now_ms(),
                };
                match self.parent.start(
                    &mut self.app,
                    &mut self.active,
                    ParentTurn::Prompt(&message, Some(&text), choice),
                ) {
                    PromptAdmission::Saved => {
                        self.app.close_held();
                        self.app.queued_held = false;
                        self.app.turn_aborted = false;
                    }
                    PromptAdmission::Refused => {
                        self.app
                            .restore_prompt(&text, message.content, attached_images)
                    }
                    PromptAdmission::Unknown => {}
                }
            }
            Action::ClearContext => match self.parent.session.composition.clear_history() {
                Ok(()) => {
                    self.fail_queued_host_messages("session reset");
                    self.app.clear_asks();
                    crate::jobs::shutdown(&self.jobs).await;
                    self.app.running_jobs.clear();
                    if matches!(self.app.mode, app::Mode::Tasks) {
                        self.app.mode = app::Mode::Normal;
                    }
                    self.subagent_manager.abort_all();
                    self.seen_subagents.clear();
                    self.app
                        .context_cleared(current_branch(&self.cwd).as_deref());
                    self.parent.refresh_held(&mut self.app);
                }
                Err(e) => self
                    .app
                    .items
                    .push(Item::Error(format!("clear failed: {e}"))),
            },
            Action::NewSession => {
                match native_session::open(
                    &self.sessions_root,
                    &self.cwd,
                    SessionMode::New,
                    &self.parent.limits,
                )
                .await
                {
                    Ok(new) => {
                        self.fail_queued_host_messages("session reset");
                        self.app.clear_asks();
                        self.subagent_manager.abort_all();
                        self.seen_subagents.clear();
                        crate::jobs::shutdown(&self.jobs).await;
                        self.app.running_jobs.clear();
                        if matches!(self.app.mode, app::Mode::Tasks) {
                            self.app.mode = app::Mode::Normal;
                        }
                        new.composition.bind_job_supervisor(&self.jobs);
                        self.subagent_manager.bind_parent_session(&new);
                        self.parent.session = new;
                        self.parent.lists.new_session();
                        self.app
                            .new_session_opened(current_branch(&self.cwd).as_deref());
                    }
                    Err(e) => self
                        .app
                        .items
                        .push(Item::Error(format!("new session failed: {e}"))),
                }
            }
            Action::Compact(instructions) => {
                if self.parent.session.location.is_none() {
                    self.app
                        .items
                        .push(Item::System("no session to compact".into()));
                    return;
                }
                let composition = self.parent.session.composition.clone();
                let model = self.app.model.clone();
                let settings = self.parent.compaction;
                let tx = self.tx.clone();
                let signal = AbortSignal::new();
                let cancel = signal.clone();
                self.app.start_manual_compaction();
                let handle = tokio::spawn(async move {
                    let result = composition
                        .compact_idle_with_signal(
                            &model,
                            &settings,
                            instructions.as_deref(),
                            Some(signal.clone()),
                        )
                        .await;
                    // A late Esc cannot undo a committed summary.
                    let outcome = match result {
                        Ok(Some(result)) => match parent::messages(&composition) {
                            Ok(messages) => ManualCompactionOutcome::Compacted {
                                before: result.tokens_before,
                                after: sawyer_agent::estimate_context_tokens(&messages),
                                omission: result.omission,
                            },
                            Err(error) => ManualCompactionOutcome::RebuildFailed(error),
                        },
                        _ if signal.aborted() => ManualCompactionOutcome::Cancelled,
                        Ok(None) => ManualCompactionOutcome::Nothing,
                        Err(error) => ManualCompactionOutcome::Failed(error.to_string()),
                    };
                    let _ = tx.send(UiEvent::CompactionDone(outcome));
                });
                self.manual_compaction = Some(ManualCompactionTask {
                    signal: cancel,
                    handle,
                    deferred_children: Vec::new(),
                });
            }
            Action::CancelCompaction => {
                if let Some(task) = &self.manual_compaction {
                    task.signal.abort();
                }
            }
            Action::CopyLast(text) => {
                match copy_to_clipboard(text, self.model_catalog.key_env().map(str::to_owned)).await
                {
                    Ok(()) => self
                        .app
                        .items
                        .push(Item::System("copied last reply to clipboard".to_string())),
                    Err(e) => self
                        .app
                        .items
                        .push(Item::Error(format!("copy failed: {e}"))),
                }
            }
            Action::Account(action) => {
                let crate::model_catalog::ModelSource::Account(account) =
                    self.model_catalog.as_ref()
                else {
                    self.app.items.push(Item::System(
                        "Using a catalog or providerProfile. Manage this source outside Sawyer."
                            .into(),
                    ));
                    return;
                };
                let account = account.clone();
                let result = match action {
                    "status" => Ok(format!(
                        "Account: {} · {} · {}. Use `sawyer auth use NAME` before a new session.",
                        account.name(),
                        self.app.model.provider,
                        self.app.model.id
                    )),
                    "doctor" => account.models().await.map(|m| {
                        format!(
                            "{}: {} model(s) available. No inference request sent.",
                            account.name(),
                            m.len()
                        )
                    }),
                    _ if self.active.is_some() => {
                        Err("Finish the current turn before changing accounts.".into())
                    }
                    "logout" => crate::accounts::command(&["logout", account.name()])
                        .await
                        .map(|_| "Signed out. Restart Sawyer to use another account.".into()),
                    _ => {
                        if !self.input_gate.pause(Duration::from_millis(500)).await {
                            self.app.items.push(Item::Warning(
                                "Cannot pause terminal input. Run `sawyer login` separately."
                                    .into(),
                            ));
                            return;
                        }
                        self.finish_inline();
                        restore_terminal();
                        let result = crate::accounts::command(&["login"]).await;
                        match init_inline(&self.app) {
                            Ok(fresh) => self.terminal = fresh,
                            Err(_) => {
                                restore_terminal();
                                self.input_gate.resume();
                                self.app.should_quit = true;
                                return;
                            }
                        }
                        let _ = execute!(std::io::stdout(), EnableBracketedPaste);
                        if supports_keyboard_enhancement().unwrap_or(false) {
                            let _ = execute!(
                                std::io::stdout(),
                                PushKeyboardEnhancementFlags(
                                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                                )
                            );
                            KEYBOARD_ENHANCED.store(true, Ordering::Release);
                        }
                        self.input_gate.resume();
                        result.map(|_| "Account saved. Restart Sawyer to use it.".into())
                    }
                };
                self.app.items.push(match result {
                    Ok(s) => Item::System(s),
                    Err(s) => Item::Error(s),
                });
            }
            Action::SessionInfo => {
                if self.parent.session.location.is_some() {
                    match self.parent.session.composition.session_metadata() {
                        Ok((header, _)) => {
                            self.app
                                .items
                                .push(Item::System(format!("session: {}", header.id)));
                            if let Some(name) = header.name {
                                self.app.items.push(Item::System(format!("name: {name}")));
                            }
                            self.app
                                .items
                                .push(Item::System(format!("created: {}", header.created_at)));
                        }
                        Err(e) => self.app.items.push(Item::Error(format!("session: {e}"))),
                    }
                }
                match self.parent.session.composition.committed_history() {
                    Ok(history) => self.app.items.push(Item::System(format!(
                        "messages: {}",
                        history.message_count()
                    ))),
                    Err(e) => self.app.items.push(Item::Error(format!("session: {e}"))),
                }
                if let Some(u) = &self.app.last_usage {
                    self.app.items.push(Item::System(format!(
                        "tokens: ↑{} ↓{} · cache r{}/w{} · total {}",
                        u.input, u.output, u.cache_read, u.cache_write, u.total_tokens
                    )));
                    self.app
                        .items
                        .push(Item::System(format!("cost: ${:.4}", u.cost.total)));
                }
            }
            Action::Export(path) => {
                let markdown = match parent::messages(&self.parent.session.composition) {
                    Ok(messages) => transcript_markdown(&messages),
                    Err(e) => {
                        self.app
                            .items
                            .push(Item::Error(format!("export failed: {e}")));
                        return;
                    }
                };
                let target = match path {
                    Some(p) => {
                        resolve_mention_path(&self.cwd, &p).unwrap_or_else(|| self.cwd.join(&p))
                    }
                    None => self.cwd.join(format!("sawyer-export-{}.md", now_ms())),
                };
                match tokio::fs::write(&target, markdown).await {
                    Ok(()) => self.app.items.push(Item::System(format!(
                        "exported transcript to {}",
                        target.display()
                    ))),
                    Err(e) => self
                        .app
                        .items
                        .push(Item::Error(format!("export failed: {e}"))),
                }
            }
            Action::SetName(name) => {
                if let Err(e) = self.parent.session.apply_name(Some(&name)) {
                    self.app
                        .items
                        .push(Item::Error(format!("set name failed: {e}")));
                } else {
                    self.app.session_name = Some(name.clone());
                    self.app
                        .items
                        .push(Item::System(format!("session name: {name}")));
                }
            }
            Action::Resume => self.app.items.push(Item::System(
                "resume: relaunch sawyer with --resume to choose another session".to_string(),
            )),
            Action::Fork => self.app.items.push(Item::System(
                "fork: not yet available in the TUI — use --resume to branch from a saved session"
                    .to_string(),
            )),
            Action::Tree if self.parent.session.location.is_none() => {
                self.app.items.push(Item::System("no session tree".into()))
            }
            Action::Tree => match self.parent.session.composition.session_tree() {
                Ok(sections) => {
                    let lines = tree::section_lines(&sections);
                    if lines.is_empty() {
                        self.app
                            .items
                            .push(Item::System("session tree is empty".into()));
                    } else {
                        self.app.items.push(Item::Tree(lines));
                    }
                }
                Err(e) => self
                    .app
                    .items
                    .push(Item::Error(format!("session tree: {e}"))),
            },
            Action::Agents => {
                let types = self.subagent_manager.type_listing();
                if types.is_empty() {
                    self.app
                        .items
                        .push(Item::System("no agent types available".to_string()));
                } else {
                    self.app
                        .items
                        .push(Item::System("agent types:".to_string()));
                    for (name, desc) in types {
                        self.app
                            .items
                            .push(Item::System(format!("  {name} — {desc}")));
                    }
                }
                let active: Vec<_> = self
                    .subagent_manager
                    .records()
                    .into_iter()
                    .filter(|r| !r.status.is_terminal())
                    .collect();
                if active.is_empty() {
                    self.app
                        .items
                        .push(Item::System("no running sub-agents".to_string()));
                } else {
                    self.app.items.push(Item::System(format!(
                        "running sub-agents ({}):",
                        active.len()
                    )));
                    for r in active {
                        let status = match r.status {
                            sawyer_subagents::SubagentStatus::Queued => "queued",
                            _ => "running",
                        };
                        self.app.items.push(Item::System(format!(
                            "  [{status}] {} — {} (↻{}, {} tools)",
                            r.display_name,
                            r.description,
                            r.activity.turn_count,
                            r.activity.tool_uses
                        )));
                    }
                }
            }
            Action::RunSkill { name, args } => {
                if self.app.is_streaming() {
                    self.app.items.push(Item::System(
                        "finish the current turn before running a skill".to_string(),
                    ));
                } else {
                    match self
                        .skills
                        .entries()
                        .iter()
                        .find(|s| s.metadata.name.eq_ignore_ascii_case(&name))
                    {
                        Some(skill) => {
                            match sawyer_skills::open_command_skill(&self.skills, &skill.key).await
                            {
                                Ok(text) => {
                                    let content = text.trim();
                                    let message = match &args {
                                        Some(a) => format!("{content}\n\nUser: {a}"),
                                        None => content.to_owned(),
                                    };
                                    self.app
                                        .items
                                        .push(Item::System(format!("running skill /{name}")));
                                    self.parent.start(
                                        &mut self.app,
                                        &mut self.active,
                                        ParentTurn::Prompt(
                                            &user_message(message),
                                            None,
                                            HeldAction::Refuse,
                                        ),
                                    );
                                }
                                Err(_) => self.app.items.push(Item::Error(format!(
                                    "skill /{name}: could not read {}",
                                    skill.display_location.as_deref().unwrap_or(&name)
                                ))),
                            }
                        }
                        None => self
                            .app
                            .items
                            .push(Item::Error(format!("unknown skill: /{name}"))),
                    }
                }
            }
            Action::Paste => {
                let key_env = self.model_catalog.key_env().map(str::to_owned);
                let image_result = grab_clipboard_image(key_env.clone()).await;
                let text_result = match &image_result {
                    Ok(None) => grab_clipboard_text(key_env).await,
                    _ => Ok(None),
                };
                if matches!(
                    apply_clipboard(&mut self.app, image_result, text_result),
                    Action::LoadFileIndex
                ) {
                    self.load_file_index();
                }
            }
        }
    }

    fn load_file_index(&self) {
        let root = self.cwd.clone();
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let paths = file_complete::collect_paths(&root);
            let _ = tx.send(UiEvent::FileIndexLoaded(paths));
        });
    }
}

fn apply_paste(app: &mut App, text: &str, images: Option<Vec<ImageContent>>) -> Action {
    if let Some(images) = images.filter(|images| !images.is_empty()) {
        let n = images.len();
        app.pending_images.extend(images);
        app.items.push(Item::System(format!(
            "attached {n} image{} (sent with your next message)",
            if n == 1 { "" } else { "s" }
        )));
        Action::None
    } else {
        app.on_paste(text)
    }
}

fn apply_clipboard(
    app: &mut App,
    image: Result<Option<ImageContent>, String>,
    text: Result<Option<String>, String>,
) -> Action {
    match (image, text) {
        (Err(e), _) => app.items.push(Item::Error(format!("paste image: {e}"))),
        (Ok(_), Err(e)) => app.items.push(Item::Error(format!("paste text: {e}"))),
        (Ok(image), Ok(text)) => match resolve_clipboard_paste(image, text) {
            ClipboardPaste::Image(image) => {
                app.pending_images.push(image);
                app.items.push(Item::System(
                    "attached clipboard image (sent with your next message)".to_string(),
                ));
            }
            ClipboardPaste::Text(text) => return app.on_paste(&text),
            ClipboardPaste::Empty => app
                .items
                .push(Item::System("clipboard is empty".to_string())),
        },
    }
    Action::None
}

/// Build the `$EDITOR` command for `path` without interpolating `path` into a
/// shell command string.
fn build_editor_command(
    editor_cmd: &str,
    path: &Path,
    key_env: Option<&str>,
) -> Option<std::process::Command> {
    let trimmed = editor_cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    #[cfg(unix)]
    if trimmed.chars().any(|c| {
        matches!(
            c,
            ';' | '&' | '|' | '<' | '>' | '$' | '`' | '\n' | '=' | '(' | ')'
        )
    }) {
        // Pass `path` as positional argument `$1` so quotes, spaces, and shell
        // metacharacters in `path` are never interpreted by the shell.
        let mut cmd = sawyer_tools::native_env::subprocess_command("sh", key_env);
        cmd.arg("-c")
            .arg(format!("{trimmed} \"$1\""))
            .arg("sawyer-editor")
            .arg(path);
        return Some(cmd);
    }
    let tokens = path_tokens(trimmed)?;
    let (program, args) = tokens.split_first()?;
    let mut cmd = sawyer_tools::native_env::subprocess_command(program, key_env);
    cmd.args(args).arg(path);
    Some(cmd)
}

/// Mirror ask-panel state to the GUI over the OSC 5522 side-channel.
fn sync_ask_osc(app: &App, emitted: &mut Option<String>) {
    use std::io::Write;
    let bytes = match app.mode.ask() {
        Some(state) if !state.ready => return,
        Some(state) if emitted.as_deref() != Some(state.tool_call_id.as_str()) => {
            *emitted = Some(state.tool_call_id.clone());
            ask::osc_ask_bytes(&state.tool_call_id, &state.source)
        }
        Some(_) => return,
        None => match emitted.take() {
            Some(prev) => ask::osc_done_bytes(&prev),
            None => return,
        },
    };
    let mut out = std::io::stdout();
    let _ = out.write_all(&bytes);
    let _ = out.flush();
}

fn user_message(text: String) -> UserMessage {
    UserMessage {
        content: UserContent::Text(text),
        timestamp: now_ms(),
    }
}

/// Poll the parent in the UI task. Once EOF is observed its owner is dropped
/// before the reducer can start a successor on `PromptDone`.
async fn next_event<S: DisplayEvents>(
    rx: &mut mpsc::UnboundedReceiver<UiEvent>,
    active: &mut Option<S>,
) -> Option<UiEvent> {
    let Some(stream) = active.as_mut() else {
        return rx.recv().await;
    };
    tokio::select! {
        input = rx.recv() => input,
        next = stream.next_display() => Some(match next {
            Some(RunEvent::Agent(event)) => UiEvent::Agent(Box::new(event)),
            Some(RunEvent::Nested(call)) => UiEvent::Nested(Box::new(call)),
            None => {
                *active = None;
                UiEvent::PromptDone
            }
        }),
    }
}

#[cfg(test)]
mod platform_parent_stream_tests {
    use super::*;

    #[tokio::test]
    async fn pending_parent_allows_input_and_ends_once_before_the_next_input() {
        let (input, mut rx) = mpsc::unbounded_channel();
        let (events, parent) = futures::channel::mpsc::unbounded();
        let mut active = Some(parent);
        input.send(UiEvent::Redraw).unwrap();
        assert!(matches!(
            next_event(&mut rx, &mut active).await,
            Some(UiEvent::Redraw)
        ));
        events.unbounded_send(AgentEvent::AgentStart).unwrap();
        assert!(
            matches!(next_event(&mut rx, &mut active).await, Some(UiEvent::Agent(event)) if matches!(*event, AgentEvent::AgentStart))
        );
        drop(events);
        assert!(matches!(
            next_event(&mut rx, &mut active).await,
            Some(UiEvent::PromptDone)
        ));
        assert!(active.is_none());
        input.send(UiEvent::Redraw).unwrap();
        assert!(matches!(
            next_event(&mut rx, &mut active).await,
            Some(UiEvent::Redraw)
        ));
    }
}

/// The structured `<task-notification>` user message injected into the parent
/// conversation when one or more background sub-agents finish (§6). Under smart
/// (group-join) mode a parallel spawn's completions arrive together and are
/// consolidated into **one** notification listing each agent; under async mode
/// this is always a single-agent batch. A concise text block per agent — type,
/// description, status, result, and the persisted transcript path — so the
/// orchestrator can act on the results. The model only ever sees this text (the
/// themed transcript boxes + live widget are the visual layer).
fn group_notification_text(records: &[&sawyer_subagents::SubagentRecord]) -> String {
    sawyer_agent::child_report::group(records.len(), |index, out| {
        let record = records[index];
        sawyer_agent::child_report::ChildReport {
            id: &record.id,
            display: &record.display_name,
            kind: &record.agent_type,
            description: &record.description,
            status: subagent_status_label(record.status),
            result: record.result.as_deref(),
            error: record.error.as_deref(),
            transcript: record.session_path.as_deref(),
        }
        .write(out);
    })
}

/// Short human label for a sub-agent's terminal status.
fn subagent_status_label(status: sawyer_subagents::SubagentStatus) -> &'static str {
    use sawyer_subagents::SubagentStatus::*;
    match status {
        Queued => "queued",
        Running => "running",
        Completed => "completed",
        Steered => "wrapped up",
        Aborted => "aborted (turn limit)",
        Stopped => "stopped",
        Error => "error",
    }
}

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Resolve a `@file` mention to an absolute path (handles `~`, `file://`, and
/// cwd-relative paths). Returns `None` only for a home-dir lookup failure.
fn resolve_mention_path(cwd: &Path, arg: &str) -> Option<PathBuf> {
    let arg = arg.strip_prefix("file://").unwrap_or(arg);
    let expanded: PathBuf = if let Some(rest) = arg.strip_prefix("~/") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest))?
    } else {
        PathBuf::from(arg)
    };
    Some(if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    })
}

/// Copy `text` to the system clipboard on a blocking worker thread.
async fn copy_to_clipboard(text: String, key_env: Option<String>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || copy_to_clipboard_blocking(&text, key_env.as_deref()))
        .await
        .map_err(|e| format!("clipboard task failed: {e}"))?
}

fn copy_to_clipboard_blocking(text: &str, key_env: Option<&str>) -> Result<(), String> {
    use std::io::Write;
    let (cmd, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("pbcopy", &[])
    } else if cfg!(target_os = "windows") {
        ("clip", &[])
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        ("wl-copy", &[])
    } else {
        ("xclip", &["-selection", "clipboard"])
    };
    let mut child = sawyer_tools::native_env::subprocess_command(cmd, key_env)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("{cmd} not available: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("write to {cmd}: {e}"))?;
    }
    let status = child.wait().map_err(|e| format!("{cmd}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{cmd} exited with {status}"))
    }
}

/// Render the conversation as a simple markdown transcript for `/export`.
fn transcript_markdown(messages: &[Message]) -> String {
    let mut out = String::from("# Sawyer session transcript\n\n");
    for message in messages {
        match message {
            Message::User(u) => {
                let text = match &u.content {
                    UserContent::Text(t) => t.clone(),
                    UserContent::Blocks(blocks) => blocks
                        .iter()
                        .map(|b| match b {
                            InputContent::Text(t) => t.text.as_str(),
                            InputContent::Image(_) => "[image]",
                            _ => "",
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                };
                out.push_str(&format!("## User\n\n{text}\n\n"));
            }
            Message::Assistant(a) => {
                let text: String = a
                    .content
                    .iter()
                    .filter_map(|c| match c {
                        AssistantContent::Text(t) => Some(t.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                if !text.trim().is_empty() {
                    out.push_str(&format!("## Assistant\n\n{text}\n\n"));
                }
            }
            Message::ToolResult(r) => {
                let text: String = r
                    .content
                    .iter()
                    .filter_map(|c| match c {
                        InputContent::Text(t) => Some(t.text.as_str()),
                        InputContent::Image(_) => None,
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                if !text.trim().is_empty() {
                    out.push_str(&format!(
                        "### Tool `{}`\n\n```\n{text}\n```\n\n",
                        r.tool_name
                    ));
                }
            }
            _ => {}
        }
    }
    out
}

/// Resolve a paste into image attachments on a blocking worker thread, or
/// return `None` to fall back to a normal text paste.
async fn paste_images(
    cwd: PathBuf,
    pasted: String,
    key_env: Option<String>,
) -> Option<Vec<ImageContent>> {
    tokio::task::spawn_blocking(move || paste_images_blocking(&cwd, &pasted, key_env.as_deref()))
        .await
        .ok()
        .flatten()
}

fn paste_images_blocking(
    cwd: &Path,
    pasted: &str,
    key_env: Option<&str>,
) -> Option<Vec<ImageContent>> {
    use base64::Engine;

    let trimmed = pasted.trim();
    if trimmed.is_empty() {
        return match grab_clipboard_image_blocking(key_env) {
            Ok(Some(img)) => Some(vec![img]),
            _ => None,
        };
    }

    let tokens = path_tokens(trimmed)?;
    let mut images = Vec::new();
    for token in &tokens {
        let abs = resolve_mention_path(cwd, token)?;
        let bytes = match std::fs::read(&abs) {
            Ok(b) if !b.is_empty() => b,
            _ => return None,
        };
        let mime = sawyer_tools::mime::detect_supported_image_mime_type(&bytes)?;
        images.push(ImageContent {
            data: base64::engine::general_purpose::STANDARD.encode(&bytes),
            mime_type: mime.to_string(),
        });
    }
    (!images.is_empty()).then_some(images)
}

/// Split a pasted string into shell-style tokens, honouring backslash escapes
/// and single/double quotes (how terminals encode drag-dropped paths with
/// spaces). Returns `None` when there are no tokens.
fn path_tokens(s: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // A backslash escapes the next character (for example `\ ` from
            // drag-and-drop), except on Windows where it is a path separator.
            // `C:\Users\dev\shot.png` must stay intact because Windows sources
            // quote spaces instead of backslash-escaping them.
            '\\' if !in_single && !cfg!(windows) => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                    started = true;
                }
            }
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_ascii_whitespace() && !in_single && !in_double => {
                if started {
                    tokens.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        tokens.push(cur);
    }
    (!tokens.is_empty()).then_some(tokens)
}

/// Grab a PNG image from the macOS clipboard on a blocking worker thread.
async fn grab_clipboard_image(key_env: Option<String>) -> Result<Option<ImageContent>, String> {
    tokio::task::spawn_blocking(move || grab_clipboard_image_blocking(key_env.as_deref()))
        .await
        .map_err(|e| format!("clipboard task failed: {e}"))?
}

fn grab_clipboard_image_blocking(key_env: Option<&str>) -> Result<Option<ImageContent>, String> {
    use base64::Engine;
    if !cfg!(target_os = "macos") {
        return Ok(None);
    }
    let tmp = std::env::temp_dir().join(format!("sawyer-clip-{}.png", now_ms()));
    const SCRIPT: &str = "on run argv\n\
        try\n\
        set png to (the clipboard as «class PNGf»)\n\
        set f to open for access POSIX file (item 1 of argv) with write permission\n\
        write png to f\n\
        close access f\n\
        end try\n\
        end run";
    let status = sawyer_tools::native_env::subprocess_command("osascript", key_env)
        .arg("-e")
        .arg(SCRIPT)
        .arg("--")
        .arg(&tmp)
        .status()
        .map_err(|e| format!("osascript not available: {e}"))?;
    if !status.success() {
        return Ok(None);
    }
    let bytes = match std::fs::read(&tmp) {
        Ok(b) if !b.is_empty() => b,
        _ => return Ok(None),
    };
    let _ = std::fs::remove_file(&tmp);
    let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(Some(ImageContent {
        data,
        mime_type: "image/png".to_string(),
    }))
}

/// Grab UTF-8 text from the clipboard on a blocking worker thread.
async fn grab_clipboard_text(key_env: Option<String>) -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(move || grab_clipboard_text_blocking(key_env.as_deref()))
        .await
        .map_err(|e| format!("clipboard task failed: {e}"))?
}

fn grab_clipboard_text_blocking(key_env: Option<&str>) -> Result<Option<String>, String> {
    #[cfg(not(unix))]
    let _ = key_env;
    #[cfg(target_os = "windows")]
    {
        // Any failure (no text format on the clipboard, empty clipboard, a
        // transient access-denied while another app holds it open, etc.) is
        // indistinguishable from "nothing to paste" without deeper inspection
        // of the `ErrorCode` — degrade to `Ok(None)`, matching
        // `grab_clipboard_image`'s own "ambiguous failure -> Ok(None)" choice.
        match clipboard_win::get_clipboard_string() {
            Ok(text) => Ok((!text.is_empty()).then_some(text)),
            Err(_) => Ok(None),
        }
    }
    #[cfg(target_os = "macos")]
    {
        let out = sawyer_tools::native_env::subprocess_command("pbpaste", key_env)
            .output()
            .map_err(|e| format!("pbpaste not available: {e}"))?;
        if !out.status.success() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        Ok((!text.is_empty()).then_some(text))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let candidates: &[(&str, &[&str])] = if wayland {
            &[
                ("wl-paste", &["--no-newline"]),
                ("xclip", &["-selection", "clipboard", "-o"]),
                ("xsel", &["--clipboard", "--output"]),
            ]
        } else {
            &[
                ("xclip", &["-selection", "clipboard", "-o"]),
                ("xsel", &["--clipboard", "--output"]),
            ]
        };
        for (cmd, args) in candidates {
            if let Ok(out) = sawyer_tools::native_env::subprocess_command(cmd, key_env)
                .args(*args)
                .output()
            {
                if out.status.success() {
                    let text = String::from_utf8_lossy(&out.stdout).into_owned();
                    return Ok((!text.is_empty()).then_some(text));
                }
            }
        }
        Ok(None)
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    Ok(None)
}

/// What a Ctrl-V paste should do, given the two clipboard probes already
/// resolved to success values. Pure (no I/O) so the fallback order — image
/// wins, then text, then "empty" — is unit-testable without a real
/// clipboard.
enum ClipboardPaste {
    Image(ImageContent),
    Text(String),
    Empty,
}

fn resolve_clipboard_paste(image: Option<ImageContent>, text: Option<String>) -> ClipboardPaste {
    match (image, text) {
        (Some(img), _) => ClipboardPaste::Image(img),
        (None, Some(text)) => ClipboardPaste::Text(text),
        (None, None) => ClipboardPaste::Empty,
    }
}

fn current_branch(cwd: &Path) -> Option<String> {
    cwd.ancestors().find_map(sawyer_gitdir::head_label)
}

/// `$HOME`-relative display path (`~/…`) for the TUI.
fn display_cwd(cwd: &Path) -> String {
    match crate::config::paths::home_dir().and_then(|home| cwd.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => Path::new("~").join(rest).to_string_lossy().into_owned(),
        None => cwd.to_string_lossy().into_owned(),
    }
}

#[cfg(test)]
mod platform_paste_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_backslash_paths_are_literal() {
        // Windows paths arrive double-quoted. Backslashes are separators, not
        // escapes, so they must reach the token untouched.
        let tokens = path_tokens(r#""C:\Users\dev\Pictures\shot 1.png" C:\tmp\two.png"#).unwrap();
        assert_eq!(
            tokens,
            vec![r"C:\Users\dev\Pictures\shot 1.png", r"C:\tmp\two.png"]
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn tokenizes_backslash_escaped_path() {
        // Drag-drop of a macOS screenshot: spaces are backslash-escaped and the
        // name embeds a narrow no-break space (U+202F) before "PM".
        let pasted = "/Users/dev/Desktop/Screenshot\\ 2026-06-20\\ at\\ 3.02.09\u{202f}PM.png";
        let tokens = path_tokens(pasted).unwrap();
        assert_eq!(tokens.len(), 1);
        assert_eq!(
            tokens[0],
            "/Users/dev/Desktop/Screenshot 2026-06-20 at 3.02.09\u{202f}PM.png"
        );
    }

    #[test]
    fn tokenizes_multiple_and_quoted_paths() {
        let tokens = path_tokens("/a/one.png '/b/two three.png' /c/four.png").unwrap();
        assert_eq!(
            tokens,
            vec!["/a/one.png", "/b/two three.png", "/c/four.png"]
        );
    }

    #[test]
    fn plain_prose_tokenizes_into_words() {
        // A normal multi-word paste still tokenizes; it only becomes an image
        // paste if every token resolves to a readable image file (checked by
        // `paste_images`), so prose like this falls back to a text paste.
        let tokens = path_tokens("look at this thing").unwrap();
        assert_eq!(tokens.len(), 4);
    }

    #[test]
    fn empty_paste_has_no_tokens() {
        assert!(path_tokens("   ").is_none());
        assert!(path_tokens("").is_none());
    }
}

#[cfg(test)]
mod platform_clipboard_paste_tests {
    use super::*;

    fn img() -> ImageContent {
        ImageContent {
            data: String::new(),
            mime_type: "image/png".to_string(),
        }
    }

    #[test]
    fn image_wins_even_if_text_also_present() {
        assert!(matches!(
            resolve_clipboard_paste(Some(img()), Some("x".to_string())),
            ClipboardPaste::Image(_)
        ));
    }

    #[test]
    fn falls_back_to_text_when_no_image() {
        match resolve_clipboard_paste(None, Some("x".to_string())) {
            ClipboardPaste::Text(t) => assert_eq!(t, "x"),
            _ => panic!("expected ClipboardPaste::Text"),
        }
    }

    #[test]
    fn empty_when_both_absent() {
        assert!(matches!(
            resolve_clipboard_paste(None, None),
            ClipboardPaste::Empty
        ));
    }
}

#[cfg(test)]
mod platform_group_notification_tests {
    use super::*;
    use sawyer_subagents::{AgentInvocation, SubagentRecord, SubagentStatus};

    fn rec(id: &str, result: &str) -> SubagentRecord {
        let mut r = SubagentRecord::new(
            id.to_string(),
            "general-purpose".to_string(),
            "general-purpose".to_string(),
            format!("task {id}"),
            SubagentStatus::Completed,
            AgentInvocation::default(),
            0,
        );
        r.result = Some(result.to_string());
        r
    }

    #[test]
    fn single_agent_reads_as_one() {
        let text = group_notification_text(&[&rec("a", "done a")]);
        assert!(text.starts_with("<task-notification>"));
        assert!(text.ends_with("</task-notification>"));
        assert!(text.contains("A background sub-agent has finished."));
        assert!(text.contains("done a"));
        // No per-agent divider for a batch of one.
        assert!(!text.contains("--- agent"));
    }

    #[test]
    fn batch_lists_every_agent_in_one_notification() {
        let text = group_notification_text(&[&rec("a", "done a"), &rec("b", "done b")]);
        // Exactly one wrapper for the whole batch.
        assert_eq!(text.matches("<task-notification>").count(), 1);
        assert_eq!(text.matches("</task-notification>").count(), 1);
        assert!(text.contains("2 background sub-agents have finished."));
        assert!(text.contains("--- agent 1 of 2 ---"));
        assert!(text.contains("--- agent 2 of 2 ---"));
        assert!(text.contains("done a"));
        assert!(text.contains("done b"));
    }
}

#[cfg(test)]
mod platform_plan_mode_tests {
    /// Guards the prompt/tool coupling: the preamble is the ONLY carrier of
    /// `present_plan` guidance (the tool is never in the startup tool-name
    /// list), so it must name the tool and its call-alone contract.
    #[test]
    fn plan_preamble_instructs_present_plan() {
        use crate::tools::PLAN_MODE_PREAMBLE;
        assert!(PLAN_MODE_PREAMBLE.contains("present_plan"));
        assert!(PLAN_MODE_PREAMBLE.contains("ONLY tool call"));
    }
}

#[cfg(test)]
mod platform_key_release_filter_tests {
    use super::*;

    // Regression test for the Windows double-typing bug: every keystroke
    // arrived as both a Press and a Release crossterm event, and both were
    // forwarded as input, doubling every character typed.
    #[test]
    fn release_is_filtered() {
        assert!(is_key_release(KeyEventKind::Release));
    }

    #[test]
    fn press_is_not_filtered() {
        assert!(!is_key_release(KeyEventKind::Press));
    }

    #[test]
    fn repeat_is_not_filtered() {
        // Held-key autorepeat must keep working.
        assert!(!is_key_release(KeyEventKind::Repeat));
    }
}

#[cfg(test)]
mod platform_input_gate_tests {
    use super::*;

    #[tokio::test]
    async fn start_pause_resume_and_shutdown_synchronize_without_spinning() {
        let gate = Arc::new(InputGate::new());
        let worker_gate = Arc::clone(&gate);
        let (entered_tx, mut entered_rx) = mpsc::unbounded_channel();
        let handle = std::thread::spawn(move || {
            while worker_gate.wait_until_running() {
                let _ = entered_tx.send(());
                // Short yield so the worker checks the gate again after pause.
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        gate.start();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), entered_rx.recv())
                .await
                .is_ok(),
            "worker starts after gate.start()"
        );
        assert!(
            gate.pause(Duration::from_millis(500)).await,
            "pause acknowledges when worker parks"
        );
        // Drain any events sent before parking, then confirm none arrive while paused.
        while entered_rx.try_recv().is_ok() {}
        assert!(
            tokio::time::timeout(Duration::from_millis(30), entered_rx.recv())
                .await
                .is_err(),
            "worker remains parked while paused"
        );
        gate.resume();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), entered_rx.recv())
                .await
                .is_ok(),
            "worker resumes after gate.resume()"
        );
        gate.shutdown();
        handle.join().unwrap();
    }

    #[test]
    fn shutdown_wakes_starting_worker() {
        let gate = Arc::new(InputGate::new());
        let worker_gate = Arc::clone(&gate);
        let handle = std::thread::spawn(move || {
            assert!(!worker_gate.wait_until_running());
        });
        gate.shutdown();
        handle.join().unwrap();
    }
}

#[cfg(test)]
mod platform_editor_command_tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn simple_and_multiword_editor_pass_path_literally_without_shell() {
        let tricky = Path::new("/tmp/o'brien $(id) plan.md");
        let cmd = build_editor_command("code --wait", tricky, None).unwrap();
        assert_eq!(cmd.get_program(), OsStr::new("code"));
        let args: Vec<&OsStr> = cmd.get_args().collect();
        assert_eq!(args, vec![OsStr::new("--wait"), tricky.as_os_str()]);
    }

    #[cfg(unix)]
    #[test]
    fn shell_syntax_editor_passes_path_as_positional_arg() {
        let tricky = Path::new("/tmp/o'brien $(id) plan.md");
        let cmd = build_editor_command("FOO=1 vim -u NONE", tricky, None).unwrap();
        assert_eq!(cmd.get_program(), OsStr::new("sh"));
        let args: Vec<&OsStr> = cmd.get_args().collect();
        assert_eq!(args[0], OsStr::new("-c"));
        assert_eq!(args[1], OsStr::new("FOO=1 vim -u NONE \"$1\""));
        assert_eq!(args[2], OsStr::new("sawyer-editor"));
        assert_eq!(args[3], tricky.as_os_str());
    }
}
