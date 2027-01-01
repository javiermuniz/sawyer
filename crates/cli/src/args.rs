//! The command-line surface: help text, option parsing, and the parsed
//! per-run options the rest of the binary consumes.
use super::*;
use sawyer_agent::native_admission::HeldAction;

pub(crate) const HELP: &str = "\
sawyer — a coding agent

USAGE:
    sawyer [OPTIONS] [--] [@FILE...] [PROMPT]
    sawyer acp [OPTIONS]
    sawyer login [chatgpt|openrouter|openai|anthropic|local] [NAME] [--env|--browser]
    sawyer login chatgpt|openrouter [NAME] --remote
    sawyer doctor              Check local settings without a provider request
    sawyer auth status|doctor|use NAME|model ID|forget NAME
    sawyer logout [NAME]
    sawyer update [--check]    Update standalone Sawyer to the latest stable release
    echo \"<prompt>\" | sawyer

FIRST RUN:
    Run sawyer in a trusted directory. Choose a provider and sign in.
    Use sawyer doctor for offline checks and sawyer auth doctor for model discovery.
    Use sawyer --list-models to see available models. API providers bill separately.

REMOTE LOGIN:
    Open the link on another device. Paste the ChatGPT callback URL or the
    OpenRouter one-time code at the hidden terminal prompt, never in chat.

OPTIONS:
    -m, --model <ID>          Model (default: settings.defaultModel, else first listed)
        --api <PROTOCOL>      Override the model API for this run (openai-completions, openai-responses, anthropic-messages)
        --direct-provider          Use providerProfile from your user settings
        --model-catalog-url <URL>  Model catalog address (default: $SAWYER_MODEL_CATALOG_URL)
        --thinking <LEVEL>    off|minimal|low|medium|high|xhigh (default: medium)
        --temperature <F>     Sampling temperature
        --mode <MODE>         Output mode: print (default), json, or interactive
        --json                Shorthand for --mode json
        --login               Set up a Sawyer provider profile in a terminal
        --dangerously-skip-permissions  ACP: approve all selected model tools
        --allow-tools <CSV>   ACP: permit named model tools without asking
        --sandbox             ACP: restrict worker writes with Linux bubblewrap
        --trust-mcp-file <PATH>  ACP: trust exact stdio definitions in a JSON array
        --add-dir <DIR>       ACP: add a workspace root (repeatable)
    -i, --interactive         Interactive TUI (default when no prompt on a terminal)
    -C, --cwd <DIR>           Working directory for tools (default: current dir)
        --max-turns <N>       Cap on assistant turns (default: 100)
        --job-timeout <SECS>  Foreground time limit for tools and jobs in seconds (default: 30)
        --tools <CSV>         Allowlist of tool names to enable
        --exclude-tools <CSV> Denylist of tool names to disable
        --read-only-bash      Use the read-only bash tool
        --code-mode           Experimental: add the exec tool, which runs a
                              script that calls other tools
        --no-code-mode        Turn code mode off (overrides settings.codeMode)
        --no-tools            Disable all tools
        --no-builtin-tools    Disable the built-in tools
        --mcp-config <PATH>   Add the tools of the MCP servers in a JSON file
                              (repeatable; see docs/ACP.md)
        --no-context-files    Skip AGENTS.md/CLAUDE.md discovery
        --no-skills           Skip skill discovery (--skill still loads)
        --skill <PATH>        Load a skill from a path (repeatable)
        --system-prompt <T>   Replace the default system prompt
        --system-prompt-file <PATH>  Replace it with the text of a file
        --system-policy <T>   Policy for default and standalone child prompts
        --append-system-prompt <T>  Append a section (repeatable)
        --append-system-prompt-file <PATH>  Append the text of a file (repeatable)
        --list-models         List the configured model catalog and exit
    -n, --name <NAME>         Set the session display name
    -c, --continue            Continue the most recent session for this cwd
    -r, --resume [ID]         Resume session <ID> (created if absent); bare
                              --resume opens the interactive picker
        --session <PATH|ID>   Resume a specific session (file path or id prefix)
        --session-dir <DIR>   Sessions root (default: ~/.sawyer/sessions)
        --no-session          Do not record a session
        --send-held           Send the held prompts before the new prompt (print and JSON mode)
        --drop-held           Remove the held inputs before the new prompt (print and JSON mode)
    -p, --print               Print mode (default)
        --                    End option parsing; all remaining arguments are literal prompt text
    -h, --help                Print help
    -V, --version             Print version

ENVIRONMENT:
    SAWYER_AUTO_COMPACT_THRESHOLD_PERCENT
                              Auto-compact when the context is above this percent
                              of the model's context window (1-100, default: 50)
    SAWYER_NO_UPDATE_CHECK    Set to 1 to disable daily interactive update checks

@FILE arguments before -- are expanded into the first prompt: text files are
inlined and images are attached. Piped stdin is combined with the prompt too.
Use -- before a prompt that starts with a dash: sawyer -- \"- item\".
";

pub(crate) enum Mode {
    Print,
    Json,
    Acp,
    Interactive,
}

/// Default reasoning level when no option or setting specifies one.
pub(crate) const DEFAULT_THINKING_LEVEL: &str = "medium";

pub(crate) struct Opts {
    pub(crate) prompt: String,
    /// `@file` arguments (the `@` stripped), expanded into the initial message.
    pub(crate) file_args: Vec<String>,
    pub(crate) model: Option<String>,
    pub(crate) api: Option<String>,
    pub(crate) model_catalog_url: Option<String>,
    pub(crate) direct_provider: bool,
    pub(crate) mode: Mode,
    pub(crate) allow_tools: Vec<String>,
    pub(crate) skip_permissions: bool,
    pub(crate) login: bool,
    pub(crate) sandbox: bool,
    pub(crate) add_dirs: Vec<String>,
    pub(crate) trusted_mcp: Vec<serde_json::Value>,
    pub(crate) cwd: Option<String>,
    pub(crate) max_turns: Option<usize>,
    pub(crate) job_timeout: Option<u64>,
    pub(crate) no_tools: bool,
    pub(crate) no_builtin_tools: bool,
    /// `--mcp-config <PATH>` files (repeatable), read in `run`.
    pub(crate) mcp_configs: Vec<String>,
    pub(crate) tools: Option<Vec<String>>,
    pub(crate) exclude_tools: Option<Vec<String>>,
    pub(crate) read_only_bash: bool,
    /// `--code-mode` or `--no-code-mode`. `None` leaves the setting in effect.
    pub(crate) code_mode: Option<bool>,
    pub(crate) no_context_files: bool,
    /// `--no-skills`: skip skill discovery from roots (explicit `--skill` paths
    /// still load).
    pub(crate) no_skills: bool,
    /// `--skill <path>` entries (repeatable), highest-precedence skill sources.
    pub(crate) skill_paths: Vec<String>,
    pub(crate) list_models: bool,
    pub(crate) name: Option<String>,
    pub(crate) thinking: Option<String>,
    pub(crate) temperature: Option<f64>,
    pub(crate) system_prompt: Option<String>,
    pub(crate) system_policy: Option<String>,
    pub(crate) append_system_prompt: Vec<String>,
    pub(crate) continue_recent: bool,
    pub(crate) resume: bool,
    /// `--resume <id>`: open (or create) the session with this exact id. Set by
    /// the value form; the bare `--resume` sets `resume` instead (picker).
    pub(crate) resume_id: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) session_dir: Option<String>,
    pub(crate) no_session: bool,
    pub(crate) held: HeldAction,
}

pub(crate) enum Parsed {
    Help,
    Version,
    Run(Box<Opts>),
    Error(String),
}

pub(crate) fn parse_args(args: &[String]) -> Parsed {
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut file_args: Vec<String> = Vec::new();
    let mut model = None;
    let mut api = None;
    let mut model_catalog_url = None;
    let mut direct_provider = false;
    let acp = args.first().is_some_and(|arg| arg == "acp");
    let mut mode = if acp { Mode::Acp } else { Mode::Print };
    let mut allow_tools = Vec::new();
    let mut skip_permissions = false;
    let mut login = false;
    let mut sandbox = false;
    let mut add_dirs = Vec::new();
    let mut trusted_mcp = Vec::new();
    let mut cwd = None;
    let mut max_turns = None;
    let mut job_timeout = None;
    let mut no_tools = false;
    let mut no_builtin_tools = false;
    let mut mcp_configs = Vec::new();
    let mut tools: Option<Vec<String>> = None;
    let mut exclude_tools: Option<Vec<String>> = None;
    let mut read_only_bash = false;
    let mut code_mode = None;
    let mut no_context_files = false;
    let mut no_skills = false;
    let mut skill_paths: Vec<String> = Vec::new();
    let mut list_models = false;
    let mut name = None;
    let mut thinking = None;
    let mut temperature = None;
    let mut system_prompt = None;
    let mut system_policy = None;
    let mut append_system_prompt = Vec::new();
    let mut continue_recent = false;
    let mut resume = false;
    let mut resume_id = None;
    let mut session = None;
    let mut session_dir = None;
    let mut no_session = false;
    let mut held = HeldAction::Refuse;
    let mut options_done = false;

    let mut i = usize::from(acp);
    while i < args.len() {
        if options_done {
            prompt_parts.push(args[i].clone());
            i += 1;
            continue;
        }
        let arg = args[i].as_str();
        let mut take_value = |name: &str| -> Result<String, String> {
            if i + 1 < args.len() {
                i += 1;
                Ok(args[i].clone())
            } else {
                Err(format!("{name} requires a value"))
            }
        };
        match arg {
            "--" => options_done = true,
            "-h" | "--help" => return Parsed::Help,
            "-V" | "--version" => return Parsed::Version,
            "-p" | "--print" => mode = Mode::Print,
            "--json" => mode = Mode::Json,
            "--sandbox" if acp => sandbox = true,
            "--login" if acp => login = true,
            "--dangerously-skip-permissions" if acp => skip_permissions = true,
            "--allow-tools" if acp => match take_value("--allow-tools") {
                Ok(v) => allow_tools.extend(tools::parse_csv(&v)),
                Err(e) => return Parsed::Error(e),
            },
            "--trust-mcp-file" if acp => match take_value("--trust-mcp-file").and_then(|file| {
                let data = std::fs::read(file).map_err(|e| e.to_string())?;
                serde_json::from_slice::<Vec<serde_json::Value>>(&data).map_err(|e| e.to_string())
            }) {
                Ok(entries) => trusted_mcp.extend(entries),
                Err(e) => return Parsed::Error(format!("invalid MCP trust file: {e}")),
            },
            "--add-dir" if acp => match take_value("--add-dir") {
                Ok(v) => add_dirs.push(v),
                Err(e) => return Parsed::Error(e),
            },
            "-i" | "--interactive" => mode = Mode::Interactive,
            "--send-held" | "--drop-held" => {
                let send = arg == "--send-held";
                if matches!(
                    (send, held),
                    (true, HeldAction::Drop) | (false, HeldAction::Send)
                ) {
                    return Parsed::Error("cannot combine --send-held and --drop-held".into());
                }
                held = if send {
                    HeldAction::Send
                } else {
                    HeldAction::Drop
                };
            }
            "--no-tools" | "-nt" => no_tools = true,
            "--no-builtin-tools" | "-nbt" => no_builtin_tools = true,
            "--mcp-config" => match take_value("--mcp-config") {
                Ok(v) => mcp_configs.push(v),
                Err(e) => return Parsed::Error(e),
            },
            "--no-context-files" | "-nc" => no_context_files = true,
            "--no-skills" => no_skills = true,
            "--skill" => match take_value("--skill") {
                Ok(v) => skill_paths.push(v),
                Err(e) => return Parsed::Error(e),
            },
            "--list-models" => list_models = true,
            "-c" | "--continue" => continue_recent = true,
            "-r" | "--resume" => {
                // Optional value: `--resume <id>` opens/creates that exact
                // session; bare `--resume` keeps the interactive picker (or
                // continue-recent off a terminal). Treat the next token as the
                // id only when it doesn't look like another flag or a prompt
                // (no leading `-`, no whitespace) — session ids never contain
                // spaces, so a quoted prompt after a bare `--resume` is left
                // for the positional.
                match args.get(i + 1) {
                    Some(next)
                        if !next.starts_with('-')
                            && !next.starts_with('@')
                            && !next.is_empty()
                            && !next.chars().any(char::is_whitespace) =>
                    {
                        resume_id = Some(next.clone());
                        i += 1;
                    }
                    _ => resume = true,
                }
            }
            "--no-session" => no_session = true,
            "-m" | "--model" => match take_value("--model") {
                Ok(v) => model = Some(v),
                Err(e) => return Parsed::Error(e),
            },
            "--api" => match take_value("--api") {
                Ok(v)
                    if matches!(
                        v.as_str(),
                        "openai-completions" | "openai-responses" | "anthropic-messages"
                    ) =>
                {
                    api = Some(v)
                }
                Ok(_) => return Parsed::Error(
                    "--api requires openai-completions, openai-responses, or anthropic-messages."
                        .into(),
                ),
                Err(e) => return Parsed::Error(e),
            },
            "--direct-provider" => direct_provider = true,
            "--model-catalog-url" => match take_value("--model-catalog-url") {
                Ok(v) => model_catalog_url = Some(v),
                Err(e) => return Parsed::Error(e),
            },
            "--thinking" => match take_value("--thinking") {
                Ok(v) => thinking = Some(v),
                Err(e) => return Parsed::Error(e),
            },
            "-n" | "--name" => match take_value("--name") {
                Ok(v) => name = Some(v),
                Err(e) => return Parsed::Error(e),
            },
            "-t" | "--tools" => match take_value("--tools") {
                Ok(v) => tools = Some(tools::parse_csv(&v)),
                Err(e) => return Parsed::Error(e),
            },
            "-xt" | "--exclude-tools" => match take_value("--exclude-tools") {
                Ok(v) => exclude_tools = Some(tools::parse_csv(&v)),
                Err(e) => return Parsed::Error(e),
            },
            "--read-only-bash" => read_only_bash = true,
            "--code-mode" => code_mode = Some(true),
            "--no-code-mode" => code_mode = Some(false),
            "--temperature" => match take_value("--temperature") {
                Ok(v) => match v.parse::<f64>() {
                    Ok(t) => temperature = Some(t),
                    Err(_) => {
                        return Parsed::Error(format!("--temperature expects a number, got {v}"))
                    }
                },
                Err(e) => return Parsed::Error(e),
            },
            "--system-prompt" => match take_value("--system-prompt") {
                Ok(v) => system_prompt = Some(v),
                Err(e) => return Parsed::Error(e),
            },
            "--system-prompt-file" => match take_value("--system-prompt-file") {
                Ok(path) => match read_prompt_file("--system-prompt-file", &path) {
                    Ok(text) => system_prompt = Some(text),
                    Err(e) => return Parsed::Error(e),
                },
                Err(e) => return Parsed::Error(e),
            },
            "--append-system-prompt-file" => match take_value("--append-system-prompt-file") {
                Ok(path) => match read_prompt_file("--append-system-prompt-file", &path) {
                    Ok(text) => append_system_prompt.push(text),
                    Err(e) => return Parsed::Error(e),
                },
                Err(e) => return Parsed::Error(e),
            },
            "--system-policy" => match take_value("--system-policy") {
                Ok(v) => system_policy = Some(v),
                Err(e) => return Parsed::Error(e),
            },
            "--append-system-prompt" => match take_value("--append-system-prompt") {
                Ok(v) => append_system_prompt.push(v),
                Err(e) => return Parsed::Error(e),
            },
            "--session" => match take_value("--session") {
                Ok(v) => session = Some(v),
                Err(e) => return Parsed::Error(e),
            },
            "--session-dir" => match take_value("--session-dir") {
                Ok(v) => session_dir = Some(v),
                Err(e) => return Parsed::Error(e),
            },
            "-C" | "--cwd" => match take_value("--cwd") {
                Ok(v) => cwd = Some(v),
                Err(e) => return Parsed::Error(e),
            },
            "--mode" => match take_value("--mode") {
                Ok(v) => match v.as_str() {
                    "print" => mode = Mode::Print,
                    "json" => mode = Mode::Json,
                    "interactive" => mode = Mode::Interactive,
                    other => return Parsed::Error(format!("unknown mode: {other}")),
                },
                Err(e) => return Parsed::Error(e),
            },
            "--max-turns" => match take_value("--max-turns") {
                Ok(v) => match v.parse::<usize>() {
                    Ok(n) => max_turns = Some(n),
                    Err(_) => {
                        return Parsed::Error(format!("--max-turns expects a number, got {v}"))
                    }
                },
                Err(e) => return Parsed::Error(e),
            },
            "--job-timeout" => match take_value("--job-timeout") {
                Ok(v) => match v.parse::<u64>() {
                    Ok(0) => {
                        return Parsed::Error("--job-timeout must be at least 1 second".into())
                    }
                    Ok(secs) => job_timeout = Some(secs),
                    Err(_) => {
                        return Parsed::Error(format!(
                            "--job-timeout expects a positive integer in seconds, got {v}"
                        ))
                    }
                },
                Err(e) => return Parsed::Error(e),
            },
            other if other.starts_with("--job-timeout=") => {
                let v = &other["--job-timeout=".len()..];
                match v.parse::<u64>() {
                    Ok(0) => {
                        return Parsed::Error("--job-timeout must be at least 1 second".into())
                    }
                    Ok(secs) => job_timeout = Some(secs),
                    Err(_) => {
                        return Parsed::Error(format!(
                            "--job-timeout expects a positive integer in seconds, got {v}"
                        ))
                    }
                }
            }
            other if other.starts_with('@') && other.len() > 1 => {
                file_args.push(other[1..].to_string());
            }
            other if other.starts_with('-') && other != "-" => {
                return Parsed::Error(format!("unknown option: {other}"));
            }
            _ => prompt_parts.push(args[i].clone()),
        }
        i += 1;
    }

    // stdin and `@file` expansion are combined with the prompt in `run`, not
    // here — they need cwd and the resolved mode.
    let prompt = prompt_parts.join(" ");

    if acp
        && (!matches!(mode, Mode::Acp)
            || !prompt.is_empty()
            || !file_args.is_empty()
            || list_models
            || !matches!(held, HeldAction::Refuse))
    {
        return Parsed::Error(
            "acp takes prompts over stdio and cannot use another output mode or held-input flag"
                .into(),
        );
    }
    if direct_provider && model_catalog_url.is_some() {
        return Parsed::Error(
            "--direct-provider and --model-catalog-url cannot be used together.".into(),
        );
    }
    Parsed::Run(Box::new(Opts {
        prompt,
        file_args,
        model,
        api,
        model_catalog_url,
        direct_provider,
        mode,
        allow_tools,
        skip_permissions,
        login,
        sandbox,
        add_dirs,
        trusted_mcp,
        cwd,
        max_turns,
        job_timeout,
        no_tools,
        no_builtin_tools,
        mcp_configs,
        tools,
        exclude_tools,
        read_only_bash,
        code_mode,
        no_context_files,
        no_skills,
        skill_paths,
        list_models,
        name,
        thinking,
        temperature,
        system_prompt,
        system_policy,
        append_system_prompt,
        continue_recent,
        resume,
        resume_id,
        session,
        session_dir,
        no_session,
        held,
    }))
}

/// A prompt file is read when the arguments are parsed, so a host can pass a
/// prompt that is too long for a command line.
fn read_prompt_file(flag: &str, path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{flag}: cannot read {path}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acp_requires_the_subcommand() {
        assert!(matches!(run_opts(&["acp"]).mode, Mode::Acp));
        assert!(matches!(parse_args(&["--rpc".into()]), Parsed::Error(_)));
    }

    #[test]
    fn platform_prompt_files_keep_their_text_and_their_order() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main.md");
        let extra = dir.path().join("extra.md");
        std::fs::write(&main, "main prompt\r\nline two").unwrap();
        std::fs::write(&extra, "from a file").unwrap();
        let opts = run_opts(&[
            "--system-prompt-file",
            main.to_str().unwrap(),
            "--append-system-prompt",
            "inline",
            "--append-system-prompt-file",
            extra.to_str().unwrap(),
        ]);
        assert_eq!(
            opts.system_prompt.as_deref(),
            Some("main prompt\r\nline two")
        );
        assert_eq!(opts.append_system_prompt, ["inline", "from a file"]);
        let missing = dir.path().join("missing.md");
        let Parsed::Error(error) =
            parse_args(&["--system-prompt-file".into(), missing.display().to_string()])
        else {
            panic!("a missing prompt file must fail")
        };
        assert!(
            error.starts_with("--system-prompt-file: cannot read"),
            "{error}"
        );
    }

    #[test]
    fn system_policy_is_one_literal_value_with_last_value_winning() {
        for policy in ["", "{style} {env_block}\n\"quoted\"\\", "🦀 é\n"] {
            let opts = run_opts(&["--system-policy", "earlier", "--system-policy", policy]);
            assert_eq!(opts.system_policy.as_deref(), Some(policy));
            assert!(opts.prompt.is_empty());
        }
        let Parsed::Error(error) = parse_args(&["--system-policy".into()]) else {
            panic!("missing policy value must fail")
        };
        assert_eq!(error, "--system-policy requires a value");
        assert!(run_opts(&[]).system_policy.is_none());
    }

    #[test]
    fn held_flags_are_exclusive_and_repeating_one_preserves_the_choice() {
        assert!(matches!(run_opts(&[]).held, HeldAction::Refuse));
        assert!(matches!(
            run_opts(&["--send-held", "--send-held"]).held,
            HeldAction::Send
        ));
        assert!(matches!(
            run_opts(&["--drop-held", "--drop-held"]).held,
            HeldAction::Drop
        ));
        for ordered in [
            ["--send-held", "--drop-held"],
            ["--drop-held", "--send-held"],
        ] {
            let argv = ordered.map(str::to_owned);
            assert!(
                matches!(parse_args(&argv), Parsed::Error(reason) if reason == "cannot combine --send-held and --drop-held")
            );
        }
    }

    fn run_opts(argv: &[&str]) -> Box<Opts> {
        let args: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        match parse_args(&args) {
            Parsed::Run(opts) => opts,
            other => panic!(
                "expected Run, got {}",
                match other {
                    Parsed::Help => "Help",
                    Parsed::Version => "Version",
                    Parsed::Error(_) => "Error",
                    Parsed::Run(_) => unreachable!(),
                }
            ),
        }
    }

    #[test]
    fn resume_with_id_sets_resume_id_not_resume() {
        // The embedded form: `--resume <uuid>` carries the exact id and
        // does NOT trip the bare-resume picker flag.
        let opts = run_opts(&["--resume", "11111111-2222-4333-8444-555555555555"]);
        assert_eq!(
            opts.resume_id.as_deref(),
            Some("11111111-2222-4333-8444-555555555555")
        );
        assert!(!opts.resume);
        assert!(opts.prompt.is_empty());
    }

    #[test]
    fn bare_resume_sets_resume_flag() {
        // Last arg, or followed by another flag: no id, so it stays the picker.
        let opts = run_opts(&["--resume"]);
        assert!(opts.resume);
        assert_eq!(opts.resume_id, None);

        let opts = run_opts(&["--resume", "--no-tools"]);
        assert!(opts.resume);
        assert_eq!(opts.resume_id, None);
        assert!(opts.no_tools);
    }

    #[test]
    fn bare_resume_then_multiword_prompt_is_not_an_id() {
        // A whitespace-bearing token can't be a session id, so it falls through
        // to the positional prompt and `--resume` stays the picker.
        let opts = run_opts(&["--resume", "fix the bug"]);
        assert!(opts.resume);
        assert_eq!(opts.resume_id, None);
        assert_eq!(opts.prompt, "fix the bug");
    }

    #[test]
    fn interactive_flag_keeps_prompt_for_seeding() {
        // A host can start work in a worktree with `sawyer --resume <id> -i "<prompt>"`:
        // `-i` forces interactive mode while the prompt is preserved (main.rs turns
        // it into `InteractiveOptions::initial_prompt`), rather than a print run.
        let opts = run_opts(&[
            "--resume",
            "11111111-2222-4333-8444-555555555555",
            "-i",
            "kick off the work",
        ]);
        assert!(matches!(opts.mode, Mode::Interactive));
        assert_eq!(
            opts.resume_id.as_deref(),
            Some("11111111-2222-4333-8444-555555555555")
        );
        assert_eq!(opts.prompt, "kick off the work");
    }

    #[test]
    fn resume_id_then_prompt_keeps_both() {
        // `--resume <id>` consumes exactly the id; a following token is prompt.
        let opts = run_opts(&["--resume", "abc123", "hello"]);
        assert_eq!(opts.resume_id.as_deref(), Some("abc123"));
        assert_eq!(opts.prompt, "hello");
    }

    #[test]
    fn removed_expertise_flag_is_unknown_and_not_in_help() {
        let args = ["--expertise", "expert", "hello"].map(String::from);
        assert!(matches!(
            parse_args(&args),
            Parsed::Error(error) if error == "unknown option: --expertise"
        ));
        assert!(!HELP.contains("--expertise"));
    }

    #[test]
    fn at_file_tokens_become_file_args() {
        let opts = run_opts(&["@notes.md", "@img.png", "summarize"]);
        assert_eq!(
            opts.file_args,
            vec!["notes.md".to_string(), "img.png".to_string()]
        );
        assert_eq!(opts.prompt, "summarize");
    }

    #[test]
    fn bare_at_is_a_prompt_token() {
        // A lone `@` is not a file mention; it stays in the prompt.
        let opts = run_opts(&["@"]);
        assert!(opts.file_args.is_empty());
        assert_eq!(opts.prompt, "@");
    }

    #[test]
    fn tool_toggle_flags_parse() {
        let opts = run_opts(&[
            "--tools",
            "read, grep",
            "--exclude-tools",
            "bash",
            "--read-only-bash",
            "--no-builtin-tools",
            "--no-context-files",
            "go",
        ]);
        assert_eq!(
            opts.tools,
            Some(vec!["read".to_string(), "grep".to_string()])
        );
        assert_eq!(opts.exclude_tools, Some(vec!["bash".to_string()]));
        assert!(opts.read_only_bash);
        assert!(opts.no_builtin_tools);
        assert!(opts.no_context_files);
        assert_eq!(opts.prompt, "go");
    }

    #[test]
    fn code_mode_flags_parse_and_the_last_one_wins() {
        assert_eq!(run_opts(&["go"]).code_mode, None);
        assert_eq!(run_opts(&["--code-mode", "go"]).code_mode, Some(true));
        assert_eq!(run_opts(&["--no-code-mode", "go"]).code_mode, Some(false));
        assert_eq!(
            run_opts(&["--code-mode", "--no-code-mode", "go"]).code_mode,
            Some(false)
        );
    }

    #[test]
    fn skill_flags_parse() {
        let opts = run_opts(&[
            "--no-skills",
            "--skill",
            "/abs/skill-a",
            "--skill",
            "./rel/skill-b.md",
            "go",
        ]);
        assert!(opts.no_skills);
        assert_eq!(
            opts.skill_paths,
            vec!["/abs/skill-a".to_string(), "./rel/skill-b.md".to_string()]
        );
        assert_eq!(opts.prompt, "go");
    }

    #[test]
    fn skills_default_off_flags() {
        let opts = run_opts(&["go"]);
        assert!(!opts.no_skills);
        assert!(opts.skill_paths.is_empty());
    }

    #[test]
    fn name_and_list_models_parse() {
        let opts = run_opts(&["--name", "Refactor auth", "--list-models"]);
        assert_eq!(opts.name.as_deref(), Some("Refactor auth"));
        assert!(opts.list_models);

        let opts = run_opts(&["-n", "short"]);
        assert_eq!(opts.name.as_deref(), Some("short"));
    }

    #[test]
    fn resume_does_not_consume_at_file() {
        // `--resume` followed by an @file is the picker form, not an id.
        let opts = run_opts(&["--resume", "@notes.md"]);
        assert!(opts.resume);
        assert_eq!(opts.resume_id, None);
        assert_eq!(opts.file_args, vec!["notes.md".to_string()]);
    }

    #[test]
    fn double_dash_stops_option_parsing_and_keeps_prompt() {
        let opts = run_opts(&["--mode", "json", "--", "- Summarize the changes"]);
        assert!(matches!(opts.mode, Mode::Json));
        assert!(opts.file_args.is_empty());
        assert_eq!(opts.prompt, "- Summarize the changes");
    }

    #[test]
    fn tokens_after_double_dash_are_literal() {
        let opts = run_opts(&["--", "--help", "@notes.md", "--"]);
        assert!(opts.file_args.is_empty());
        assert_eq!(opts.prompt, "--help @notes.md --");
    }

    #[test]
    fn options_and_at_files_before_double_dash_still_parse() {
        let opts = run_opts(&[
            "--no-tools",
            "@notes.md",
            "--",
            "@literal.md",
            "--mode",
            "json",
        ]);
        assert!(opts.no_tools);
        assert_eq!(opts.file_args, vec!["notes.md".to_string()]);
        assert!(matches!(opts.mode, Mode::Print));
        assert_eq!(opts.prompt, "@literal.md --mode json");
    }

    #[test]
    fn double_dash_preserves_multiple_positional_join_and_whitespace() {
        let opts = run_opts(&["--", "-first", "-second"]);
        assert_eq!(opts.prompt, "-first -second");

        let opts = run_opts(&["--", "- Summarize the changes\n"]);
        assert_eq!(opts.prompt, "- Summarize the changes\n");
    }

    #[test]
    fn resume_before_double_dash_stays_picker() {
        let opts = run_opts(&["--resume", "--", "- item"]);
        assert!(opts.resume);
        assert_eq!(opts.resume_id, None);
        assert_eq!(opts.prompt, "- item");
    }

    #[test]
    fn double_dash_as_an_option_value_is_unchanged() {
        let opts = run_opts(&["--name", "--", "hello"]);
        assert_eq!(opts.name.as_deref(), Some("--"));
        assert_eq!(opts.prompt, "hello");
    }

    #[test]
    fn double_dash_before_acp_is_prompt_text() {
        let opts = run_opts(&["--", "acp"]);
        assert!(matches!(opts.mode, Mode::Print));
        assert_eq!(opts.prompt, "acp");
    }

    #[test]
    fn job_timeout_parses_positive_seconds_and_rejects_zero() {
        let opts = run_opts(&["--job-timeout", "45", "hello"]);
        assert_eq!(opts.job_timeout, Some(45));
        assert_eq!(opts.prompt, "hello");

        let opts = run_opts(&["--job-timeout=12", "hello"]);
        assert_eq!(opts.job_timeout, Some(12));

        assert!(matches!(
            parse_args(&["--job-timeout".into(), "0".into(), "hello".into()]),
            Parsed::Error(msg) if msg.contains("at least 1")
        ));
        assert!(matches!(
            parse_args(&["--job-timeout".into(), "abc".into(), "hello".into()]),
            Parsed::Error(msg) if msg.contains("positive integer")
        ));
    }
}
