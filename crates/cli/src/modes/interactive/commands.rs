//! Slash-command parsing for the interactive TUI.
//!
//! [`parse`] turns input into a [`Command`], and the [`App`](super::app::App)
//! reducer runs it.

/// A parsed slash command. Argument resolution (model lookup, thinking level)
/// happens in the reducer so this stays a pure, table-testable parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// `/model` (picker) or `/model <query>` (direct switch).
    Model(Option<String>),
    Account(&'static str),
    /// `/thinking <off|minimal|low|medium|high|xhigh>`.
    Thinking(Option<String>),
    /// `/plan` — toggle plan mode (read-only research; Shift+Tab is the keybind).
    Plan,
    /// `/clear` — reset the conversation context (same session).
    Clear,
    /// `/new` — start a fresh session (new id).
    New,
    Tasks(Option<String>),
    /// `/compact [instructions]` — manually compact the session context.
    Compact(Option<String>),
    /// `/copy` — copy the last assistant reply to the clipboard.
    Copy,
    /// `/session` — show session info and stats.
    Session,
    /// `/context` — show the context-window breakdown (estimated).
    Context,
    /// `/ledger` — audit trail of this session's tool calls.
    Ledger,
    /// `/export [path]` — write the transcript as markdown.
    Export(Option<String>),
    /// `/name <text>` — set the session display name.
    Name(Option<String>),
    /// `/resume` — open the resume picker for a different session.
    Resume,
    /// `/fork` — fork the session at the current position.
    Fork,
    /// `/tree` — show the session branch tree.
    Tree,
    /// `/settings` — show current settings.
    Settings,
    /// `/agents` — list available agent types + any running/queued sub-agents
    /// (read-only; eject/disable/create is v2).
    Agents,
    /// `/help` — list commands.
    Help,
    /// `/quit` — exit.
    Quit,
    /// An unrecognized `/word`.
    Unknown(String),
}

/// Name + one-line help for every command (drives `/help` and autocomplete).
pub const COMMANDS: &[(&str, &str)] = &[
    ("/model", "switch model — opens a picker, or /model <query>"),
    ("/account", "show the current model and account"),
    ("/login", "set up an account for the next standalone run"),
    ("/logout", "sign out of this standalone account"),
    (
        "/doctor",
        "check this standalone account and its model list",
    ),
    (
        "/thinking",
        "set reasoning: off | minimal | low | medium | high | xhigh",
    ),
    ("/plan", "toggle plan mode — read-only research (Shift+Tab)"),
    (
        "/compact",
        "compact the session context (/compact [instructions])",
    ),
    (
        "/tasks",
        "open running tasks workbench, /tasks <id> for output, /tasks stop <id> to cancel",
    ),
    ("/copy", "copy the last reply to the clipboard"),
    ("/session", "show session info and stats"),
    ("/context", "show the context-window breakdown (estimated)"),
    ("/ledger", "audit trail of this session's tool calls"),
    (
        "/export",
        "export the transcript as markdown (/export [path])",
    ),
    ("/name", "set the session display name"),
    ("/resume", "resume a different session"),
    ("/fork", "fork the session at the current position"),
    ("/tree", "show the session branch tree"),
    ("/settings", "show current settings"),
    ("/agents", "list agent types and running sub-agents"),
    ("/clear", "reset the conversation (clears context)"),
    ("/new", "start a new session"),
    ("/help", "show available commands"),
    ("/quit", "exit sawyer"),
];

/// Parse a submitted line. Returns `None` when it is not a slash command (i.e.
/// it should be sent to the agent as a prompt).
pub fn parse(input: &str) -> Option<Command> {
    let rest = input.trim().strip_prefix('/')?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or("");
    let arg = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some(match name {
        "model" | "m" => Command::Model(arg),
        "account" => Command::Account("status"),
        "login" if arg.is_none() => Command::Account("login"),
        "logout" if arg.is_none() => Command::Account("logout"),
        "doctor" => Command::Account("doctor"),
        "thinking" | "think" => Command::Thinking(arg),
        "plan" => Command::Plan,
        "compact" => Command::Compact(arg),
        "tasks" => Command::Tasks(arg),
        "copy" => Command::Copy,
        "session" => Command::Session,
        "context" => Command::Context,
        "ledger" => Command::Ledger,
        "export" => Command::Export(arg),
        "name" => Command::Name(arg),
        "resume" => Command::Resume,
        "fork" => Command::Fork,
        "tree" => Command::Tree,
        "settings" => Command::Settings,
        "agents" => Command::Agents,
        "clear" => Command::Clear,
        "new" => Command::New,
        "help" | "?" => Command::Help,
        "quit" | "exit" | "q" => Command::Quit,
        other => Command::Unknown(other.to_string()),
    })
}

/// Whether `name` (without the leading `/`) is a built-in command or alias.
/// Used to stop a skill from shadowing a built-in `/<name>` command (S3): the
/// built-in always wins, so a colliding skill is dropped from the command set.
pub fn is_builtin(name: &str) -> bool {
    !matches!(
        parse(&format!("/{}", name.trim())),
        Some(Command::Unknown(_)) | None
    )
}

/// Whether `input` is an in-progress command name (a leading `/` with no space
/// yet) — the trigger for the autocomplete popup.
pub fn is_command_prefix(input: &str) -> bool {
    input.starts_with('/') && !input.contains(char::is_whitespace)
}

/// Commands whose name starts with `input` (case-insensitive), for autocomplete.
pub fn matching(input: &str) -> Vec<(&'static str, &'static str)> {
    let needle = input.to_ascii_lowercase();
    COMMANDS
        .iter()
        .filter(|(name, _)| name.starts_with(&needle))
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_model_with_and_without_arg() {
        assert_eq!(parse("/model"), Some(Command::Model(None)));
        assert_eq!(
            parse("/model opus"),
            Some(Command::Model(Some("opus".into())))
        );
        assert_eq!(
            parse("  /model  opus  "),
            Some(Command::Model(Some("opus".into())))
        );
    }

    #[test]
    fn parses_other_commands_and_unknown() {
        assert_eq!(parse("/clear"), Some(Command::Clear));
        assert_eq!(
            parse("/thinking high"),
            Some(Command::Thinking(Some("high".into())))
        );
        assert_eq!(parse("/quit"), Some(Command::Quit));
        assert_eq!(parse("/bogus"), Some(Command::Unknown("bogus".into())));
    }

    #[test]
    fn parses_compact_with_optional_instructions() {
        assert_eq!(parse("/compact"), Some(Command::Compact(None)));
        assert_eq!(parse("/compact  "), Some(Command::Compact(None)));
        assert_eq!(
            parse("  /compact  keep paths\nand tool output  "),
            Some(Command::Compact(Some("keep paths\nand tool output".into())))
        );
        assert!(matching("/comp")
            .iter()
            .any(|(name, _)| *name == "/compact"));
    }

    #[test]
    fn parses_new_commands() {
        assert_eq!(parse("/copy"), Some(Command::Copy));
        assert_eq!(parse("/session"), Some(Command::Session));
        assert_eq!(parse("/export"), Some(Command::Export(None)));
        assert_eq!(
            parse("/export out.md"),
            Some(Command::Export(Some("out.md".into())))
        );
        assert_eq!(
            parse("/name My Session"),
            Some(Command::Name(Some("My Session".into())))
        );
        assert_eq!(parse("/fork"), Some(Command::Fork));
        assert_eq!(parse("/tree"), Some(Command::Tree));
        assert_eq!(parse("/resume"), Some(Command::Resume));
        assert_eq!(parse("/settings"), Some(Command::Settings));
        assert_eq!(parse("/agents"), Some(Command::Agents));
    }

    #[test]
    fn parses_ledger() {
        assert_eq!(parse("/ledger"), Some(Command::Ledger));
    }

    #[test]
    fn parses_context() {
        assert_eq!(parse("/context"), Some(Command::Context));
        assert!(is_builtin("context"));
    }

    #[test]
    fn non_command_is_none() {
        assert_eq!(parse("hello world"), None);
        assert_eq!(parse("not/a/command"), None);
    }

    #[test]
    fn autocomplete_prefix_and_matches() {
        assert!(is_command_prefix("/mo"));
        assert!(!is_command_prefix("/model x"));
        assert!(!is_command_prefix("hi"));
        let m = matching("/m");
        assert!(m.iter().any(|(n, _)| *n == "/model"));
        assert!(!m.iter().any(|(n, _)| *n == "/clear"));
    }

    #[test]
    fn is_builtin_covers_names_and_aliases() {
        assert!(is_builtin("model"));
        assert!(is_builtin("m")); // alias
        assert!(is_builtin("help"));
        assert!(is_builtin("ledger"));
        assert!(is_builtin("quit"));
        assert!(is_builtin("q")); // alias
        assert!(!is_builtin("pdf-tools"));
        assert!(!is_builtin("writing-go"));
        assert!(!is_builtin(""));
    }
}
