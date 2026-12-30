//! Edit a local draft while the session opens. This worker owns the terminal
//! until it exits. It has no session, provider, broker, or host channel.
use std::{
    io::{self, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use ratatui::crossterm::{
    cursor::MoveTo,
    event::{self, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate},
};
use sawyer_ai::Model;
use tokio::sync::oneshot;

use super::{
    apply_clipboard, apply_paste, grab_clipboard_image_blocking, grab_clipboard_text_blocking,
    is_key_release, paste_images_blocking, setup_terminal, theme, view, Action, App, AppInit,
    GuardedTerminal, InteractiveTerminal, Item, ENV_NO_CTRL_C_EXIT,
};

const HINT_DELAY: Duration = Duration::from_millis(100);
const STARTING: &str = "Starting session… You can type now.";
const NOT_SENT: &str = "Not sent. Press Enter again when ready.";

type Handoff = io::Result<Option<(GuardedTerminal, App)>>;

pub(crate) struct Startup {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Handoff>>,
    quit: oneshot::Receiver<()>,
}

impl Startup {
    pub(crate) fn start(
        model: Model,
        cwd: PathBuf,
        key_env: Option<String>,
        theme_setting: Option<&str>,
    ) -> Option<Self> {
        #[cfg(unix)]
        if !super::input_is_foreground() {
            return None;
        }
        let env = std::env::var(theme::ENV_THEME).ok();
        theme::set_theme(theme::ThemeKind::resolve(theme_setting, env.as_deref()).0);
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let (tx, quit) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("startup-editor".into())
            .spawn(move || {
                let result = edit(model, cwd, key_env.as_deref(), &done);
                if matches!(result, Ok(None)) {
                    let _ = tx.send(());
                }
                result
            })
            .ok()?;
        Some(Self {
            stop,
            thread: Some(thread),
            quit,
        })
    }

    /// Let Ctrl-D interrupt remote discovery without cancelling a storage operation.
    pub(crate) async fn quit(draft: &mut Option<Self>) {
        if let Some(draft) = draft {
            if (&mut draft.quit).await.is_ok() {
                return;
            }
        }
        std::future::pending().await
    }

    fn join(&mut self) -> Handoff {
        self.stop.store(true, Ordering::Release);
        let Some(thread) = self.thread.take() else {
            return Ok(None);
        };
        thread
            .join()
            .map_err(|_| io::Error::other("startup editor stopped unexpectedly"))?
    }

    pub(super) fn finish(mut self) -> Handoff {
        self.join()
    }
}

impl Drop for Startup {
    fn drop(&mut self) {
        // A setup error took the early return path. Keep the draft visible for
        // copying, but never write it to a log, configuration file, or session.
        if let Ok(Some(((mut terminal, guard), app))) = self.join() {
            let unsent = !app.editor.is_empty() || !app.pending_images.is_empty();
            if unsent {
                let row = terminal.viewport_area().bottom().saturating_sub(1);
                let _ = execute!(io::stdout(), MoveTo(0, row), Clear(ClearType::CurrentLine));
            } else {
                let _ = terminal.clear();
            }
            drop(guard);
            if unsent {
                let _ = writeln!(
                    io::stderr(),
                    "sawyer: startup failed. Your draft was not sent or saved."
                );
            }
        }
    }
}

fn edit(model: Model, cwd: PathBuf, key_env: Option<&str>, stop: &AtomicBool) -> Handoff {
    // Use the normal key reducer, but never show its provisional header or
    // activate any commands. The full shell resolves the model independently.
    let mut app = App::new(AppInit {
        models: Vec::new(),
        model,
        thinking: None,
        source_label: String::new(),
        git_branch: None,
        cwd: String::new(),
        cwd_path: cwd.clone(),
        session_name: None,
        initial_messages: &[],
        skills: &[],
        enable_skill_commands: false,
    });
    app.items.clear();
    app.disable_ctrl_c_quit = std::env::var_os(ENV_NO_CTRL_C_EXIT).is_some_and(|v| !v.is_empty());
    let (mut terminal, guard) = setup_terminal(&app)?;
    let start = Instant::now();
    let mut hint = String::new();
    let mut dirty = !stop.load(Ordering::Acquire);
    let mut early_enter = false;
    loop {
        let finished = stop.load(Ordering::Acquire);
        if !finished && hint.is_empty() && start.elapsed() >= HINT_DELAY {
            hint = STARTING.into();
            dirty = true;
        }
        if dirty {
            draw(&mut terminal, &mut app, &hint)?;
            dirty = false;
        }
        #[cfg(unix)]
        if !super::input_is_foreground() {
            if finished {
                break;
            }
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        // Drain keys that arrived during startup before the live reader starts.
        // In particular, do not replay a buffered Enter as a submission.
        let wait = if finished {
            Duration::ZERO
        } else {
            Duration::from_millis(2)
        };
        if !event::poll(wait)? {
            if finished {
                break;
            }
            continue;
        }
        let notices = app.items.len();
        match event::read()? {
            Event::Key(key) if !is_key_release(key.kind) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Enter
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
                    {
                        early_enter = true;
                        hint = NOT_SENT.into();
                    }
                    KeyCode::Tab | KeyCode::BackTab => hint = STARTING.into(),
                    KeyCode::Char('o' | 'p') if ctrl => hint = STARTING.into(),
                    _ => match app.on_key(key) {
                        Action::Quit => {
                            terminal.clear()?;
                            return Ok(None);
                        }
                        Action::Paste => {
                            let image = grab_clipboard_image_blocking(key_env);
                            let text = if matches!(image, Ok(None)) {
                                grab_clipboard_text_blocking(key_env)
                            } else {
                                Ok(None)
                            };
                            apply_clipboard(&mut app, image, text);
                        }
                        _ => {}
                    },
                }
            }
            Event::Paste(text) => {
                let images = paste_images_blocking(&cwd, &text, key_env);
                apply_paste(&mut app, &text, images);
            }
            Event::Resize(_, _) => terminal.autoresize()?,
            _ => continue,
        }
        app.cmd_dismissed = true;
        if app.items.len() > notices {
            if let Some(Item::System(text) | Item::Error(text)) = app.items.last() {
                hint.clone_from(text);
            }
        }
        dirty = true;
    }
    if early_enter && !app.editor.is_empty() {
        app.items.push(Item::System(
            "Ready. Press Enter to send your draft.".into(),
        ));
    }
    Ok(Some(((terminal, guard), app)))
}

fn draw(terminal: &mut InteractiveTerminal, app: &mut App, hint: &str) -> io::Result<()> {
    let size = terminal.size()?;
    app.composer_width = view::composer_text_width(size.width);
    execute!(io::stdout(), BeginSynchronizedUpdate)?;
    terminal.resize_height(view::dock_height(app, size.height, size.width))?;
    terminal.draw(|frame| view::draw_startup(frame, app, hint))?;
    execute!(io::stdout(), EndSynchronizedUpdate)
}
