//! `sawyer` — the coding agent CLI.
//!
//! M7: config/settings, daemon-URL/model/thinking discovery, a richer system
//! prompt, and session record/resume on the M5c store. M6 delivered print/json
//! modes end to end.
//!
//! ```text
//! sawyer "list the rust files in this crate"
//! sawyer -m claude-opus-4-8 --thinking medium "summarize main.rs"
//! sawyer -c "now add tests"          # continue the most recent session
//! sawyer --resume <id>               # open (or create) a session by exact id
//! sawyer --session 0190ab "..."      # resume a specific session by id prefix
//! ```

mod accounts;
mod args;
mod banner;
mod child_manager;
mod compaction;
mod config;
#[cfg(test)]
mod headless_consumer_tests;
mod headless_end;
mod headless_mcp;
mod headless_output;
mod headless_setup;
mod held_output;
mod input;
mod jobs;
mod launch_context;
#[cfg(test)]
mod legacy_guard;
mod mcp_config;
mod model_catalog;
mod modes;
mod provider_profile;
mod session;
mod system_prompt;
mod tools;
mod update;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use sawyer_agent::{
    native_configuration::{self, NativeModelSettings, NativeRunSettings},
    native_session, SessionIds, ToolExecutionMode,
};
use sawyer_ai::providers::openai_responses::OpenAiResponsesProvider;
use sawyer_ai::{
    register_api_provider, InputContent, Model, OpenAiCompletionsProvider, TextContent,
    ThinkingLevel, UserContent, UserMessage,
};
use sawyer_tools::ExecutionEnv;
use sawyer_tools::{AskBroker, AskUserTool, NativeEnv};

use args::{parse_args, Mode, Opts, Parsed, DEFAULT_THINKING_LEVEL, HELP};
use config::{paths, SettingsManager};
use modes::interactive::tool_format::{compact_json, COMPACT_CAP_PRINT};
use session::SessionMode;
use system_prompt::{build_system_prompt, SystemPromptOptions};

/// Skill-discovery roots in precedence order (highest first, before CLI
/// `--skill` paths which the caller prepends). For each directory from `cwd` up
/// to the filesystem root, `.sawyer/skills` (loose `*.md` allowed) precedes
/// `.agents/skills` (`SKILL.md` directories only), then `.claude/skills`. The
/// global roots come last. Keep-first collision resolution then makes the
/// nearest definition win.
///
/// Every `.claude/skills` root is command-only. Those skills often target
/// Claude Code only, so the model must not see or open them. A person can
/// still run them as slash commands.
fn skill_discovery_roots(cwd: &Path) -> Vec<sawyer_skills::SkillRoot> {
    use sawyer_skills::{SkillRoot, SkillSource};

    let mut roots = Vec::new();
    let sawyer_dirs = paths::project_skills_dirs(cwd);
    let agents_dirs = paths::project_agents_skills_dirs(cwd);
    let claude_dirs = paths::project_claude_skills_dirs(cwd);
    for ((sawyer_dir, agents_dir), claude_dir) in
        sawyer_dirs.into_iter().zip(agents_dirs).zip(claude_dirs)
    {
        roots.push(SkillRoot::new(sawyer_dir, SkillSource::Project, true));
        roots.push(SkillRoot::new(agents_dir, SkillSource::Project, false));
        // Compatibility root: lowest precedence within each ancestor level.
        roots.push(SkillRoot::new(claude_dir, SkillSource::Project, false).command_only());
    }
    let globals = [
        Some(SkillRoot::new(
            paths::global_skills_dir(),
            SkillSource::Global,
            true,
        )),
        paths::agents_skills_dir().map(|dir| SkillRoot::new(dir, SkillSource::Global, false)),
        paths::claude_skills_dir()
            .map(|dir| SkillRoot::new(dir, SkillSource::Global, false).command_only()),
    ];
    for root in globals.into_iter().flatten() {
        add_global_root(&mut roots, root);
    }
    roots
}

// The ancestor walk often includes the home directory. Keep the first scan
// only when both the path and the discovery rules match.
fn add_global_root(roots: &mut Vec<sawyer_skills::SkillRoot>, root: sawyer_skills::SkillRoot) {
    if !roots.iter().any(|prior| {
        prior.dir == root.dir
            && prior.include_root_files == root.include_root_files
            && prior.command_only == root.command_only
    }) {
        roots.push(root);
    }
}

/// A model resolved from the requested query, plus an optional notice when the
/// requested model was unavailable and we fell back to another one.
struct ResolvedModel {
    model: Model,
    notice: Option<String>,
}

fn resolve_model(models: &[Model], requested: Option<&str>) -> Result<ResolvedModel, String> {
    match requested {
        Some(query) => {
            if let Some(model) = models
                .iter()
                .find(|m| m.id == query)
                .or_else(|| models.iter().find(|m| m.id.contains(query)))
                .cloned()
            {
                return Ok(ResolvedModel {
                    model,
                    notice: None,
                });
            }
            // Requested model isn't available — rather than exit, boot the agent
            // on the first available model and surface a notice (shown in the TUI).
            match models.first().cloned() {
                Some(model) => {
                    let notice = format!("model '{query}' not found — switched to '{}'", model.id);
                    Ok(ResolvedModel {
                        model,
                        notice: Some(notice),
                    })
                }
                None => Err("the model catalog returned no models".to_string()),
            }
        }
        None => models
            .first()
            .cloned()
            .map(|model| ResolvedModel {
                model,
                notice: None,
            })
            .ok_or_else(|| "the model catalog returned no models".to_string()),
    }
}

/// Resolve model defaults. Bind the current conversation when the run starts.
fn model_settings(
    model: Model,
    opts: &Opts,
    settings: &config::settings::Settings,
    stored_thinking: Option<&str>,
) -> NativeModelSettings {
    NativeModelSettings {
        model,
        reasoning: parse_thinking(
            opts.thinking
                .as_deref()
                .or(stored_thinking)
                .or(settings.default_thinking_level.as_deref())
                .or(Some(DEFAULT_THINKING_LEVEL)),
        ),
        temperature: opts.temperature.or(settings.temperature),
        max_tokens: settings.max_tokens,
        session: SessionIds::default(),
        subagent_tag: None,
    }
}

/// Parse a thinking-level string; `off`/empty/`None` → no reasoning.
fn parse_thinking(level: Option<&str>) -> Option<ThinkingLevel> {
    match level.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("off") => None,
        Some("minimal") => Some(ThinkingLevel::Minimal),
        Some("low") => Some(ThinkingLevel::Low),
        Some("medium") => Some(ThinkingLevel::Medium),
        Some("high") => Some(ThinkingLevel::High),
        Some("xhigh") => Some(ThinkingLevel::Xhigh),
        Some(other) => {
            let _ = writeln!(
                std::io::stderr(),
                "sawyer: unknown thinking level '{other}', using provider default"
            );
            None
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn main() -> ExitCode {
    // Fix the glibc mmap threshold before the runtime starts a thread. Else
    // each worker thread that reads one large file whole keeps about 32 MB of
    // free memory: about 650 MB RSS against 18 MB after 15 `grep` calls over
    // a tree with two 31 MB files. The function has the details. It does
    // nothing where there is no glibc.
    sawyer_tools::malloc::fix_mmap_threshold();
    // The same runtime that `#[tokio::main]` builds.
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed building the Runtime")
        .block_on(async_main())
}

async fn async_main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let worker = args.first().is_some_and(|s| s == "--internal-acp-worker");
    if worker {
        args.remove(0);
    }
    #[cfg(windows)]
    if !worker {
        update::cleanup_recorded_backup();
    }
    if !worker && args.first().map(String::as_str) == Some("update") {
        let words = args.iter().map(String::as_str).collect::<Vec<_>>();
        return match update::command(&words).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("sawyer: {error}");
                ExitCode::from(2)
            }
        };
    }
    if !worker
        && matches!(
            args.first().map(String::as_str),
            Some("login" | "logout" | "auth" | "doctor" | "uninstall")
        )
    {
        let words = args.iter().map(String::as_str).collect::<Vec<_>>();
        return match accounts::command(&words).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("sawyer: {error}");
                ExitCode::from(2)
            }
        };
    }
    let first_run = args.is_empty()
        || matches!(args.as_slice(), [arg] if arg == "-i" || arg == "--interactive");
    if first_run && !worker && accounts::terminal() && !accounts::managed() {
        let cwd = std::env::current_dir().unwrap_or_default();
        let settings = SettingsManager::load(&cwd);
        if settings.provider_profile.is_none()
            && settings.errors().is_empty()
            && matches!(accounts::active(), Ok(None))
        {
            if let Err(error) = accounts::command(&["login"]).await {
                eprintln!("sawyer: {error}");
                return ExitCode::from(2);
            }
        }
    }
    let parsed = parse_args(&args);
    // Parsed options own their values. Do not retain a second policy (or seed
    // prompt) in the argv vector for the lifetime of the interactive session.
    drop(args);
    match parsed {
        Parsed::Help => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Parsed::Version => {
            println!("sawyer {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Parsed::Error(message) => {
            let _ = writeln!(std::io::stderr(), "sawyer: {message}");
            let _ = writeln!(std::io::stderr(), "Run `sawyer --help`.");
            ExitCode::from(2)
        }
        Parsed::Run(opts) if opts.login && !worker => modes::acp::login::run(&opts),
        Parsed::Run(opts) if matches!(opts.mode, Mode::Acp) && !worker => {
            modes::acp::server::serve(opts).await
        }
        Parsed::Run(mut opts) => {
            let setup = if worker {
                let mut line = String::new();
                let setup = std::io::stdin()
                    .read_line(&mut line)
                    .map_err(|e| e.to_string())
                    .and_then(|_| {
                        serde_json::from_str::<modes::acp::server::Setup>(&line)
                            .map_err(|e| e.to_string())
                    });
                match setup.and_then(|s| {
                    s.configure(&mut opts)?;
                    Ok(s)
                }) {
                    Ok(s) => Some(s),
                    Err(e) => {
                        eprintln!("sawyer: {e}");
                        return ExitCode::from(2);
                    }
                }
            } else {
                None
            };
            run(*opts, setup).await
        }
    }
}

async fn open_session(
    opts: &Opts,
    root: &Path,
    cwd: &Path,
    limits: &NativeRunSettings,
    interactive: bool,
    output: &mut headless_output::Output<impl Write, impl Write>,
) -> Result<native_session::OpenedSession, ExitCode> {
    let mode = if interactive && opts.resume_id.is_none() && opts.resume && !opts.no_session {
        let profile = sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            String::new(),
            limits.limits(),
        );
        let folder = PathBuf::from(sawyer_runtime_session::location::cwd_segment(cwd));
        let listing = sawyer_runtime_session::discovery::list(root, &folder, &profile)
            .map_err(|e| headless_setup::open_error(e.into(), output))?;
        for error in listing.errors {
            output.diagnostic(format_args!(
                "session: {}: {}",
                error.path.display(),
                error.problem
            ));
        }
        let rows = listing
            .rows
            .into_iter()
            .map(|row| session::SessionSummary {
                path: row.selection.path,
                id: row.selection.identity,
                created_at: row.display.created_at.value,
                preview: row.label,
            })
            .collect::<Vec<_>>();
        if !rows.is_empty() {
            let path = modes::picker::pick_session(rows).ok_or_else(|| {
                output.diagnostic(format_args!("resume cancelled."));
                ExitCode::SUCCESS
            })?;
            return native_session::open_path(root, cwd, &path, limits)
                .await
                .map_err(|e| headless_setup::open_error(e, output));
        }
        output.diagnostic(format_args!("no sessions to resume; starting a new one."));
        SessionMode::New
    } else {
        SessionMode::from(opts)
    };
    native_session::open(root, cwd, mode, limits)
        .await
        .map_err(|e| headless_setup::open_error(e, output))
}

// A picker, a held input, or a protocol choice can own stdin at startup.
// Never let a draft compete with those flows or an initial prompt.
fn can_start_draft(opts: &Opts, models: &[Model]) -> bool {
    opts.prompt.trim().is_empty()
        && opts.file_args.is_empty()
        && matches!(SessionMode::from(opts), SessionMode::New)
        && !models.is_empty()
        && models.iter().all(|model| !model.api.is_empty())
}

async fn run(mut opts: Opts, setup: Option<modes::acp::server::Setup>) -> ExitCode {
    sawyer_tools::native_env::enable_tool_env_filter();
    let cwd = opts
        .cwd
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());

    let mut output = headless_output::Output::new(
        matches!(opts.mode, Mode::Json),
        std::io::stdout(),
        std::io::stderr(),
    );
    let settings_manager = SettingsManager::load(&cwd);
    for error in settings_manager.errors() {
        output.diagnostic(format_args!("settings: {error}"));
    }
    let mut settings = settings_manager.settings().clone();

    let catalog_url = opts.model_catalog_url.take().or_else(|| {
        std::env::var("SAWYER_MODEL_CATALOG_URL")
            .ok()
            .filter(|address| !address.is_empty())
    });
    let catalog = match model_catalog::ModelSource::select(
        opts.direct_provider,
        catalog_url,
        settings_manager.provider_profile.as_ref(),
        opts.api.as_deref(),
        settings.default_api.as_deref(),
    ) {
        Ok(source) => Arc::new(source),
        Err(error) => {
            output.diagnostic(format_args!("{error}"));
            return ExitCode::from(2);
        }
    };
    let models = match catalog.initial_models().await {
        Ok(models) => models,
        Err(error) => {
            output.diagnostic(format_args!("{error}"));
            return ExitCode::from(2);
        }
    };

    if opts.list_models {
        for model in &models {
            println!("{}\t{}", model.id, model.name);
        }
        return ExitCode::SUCCESS;
    }

    if let Some(name) = catalog.key_env() {
        sawyer_tools::native_env::exclude_tool_env(name);
    }
    let provider_base = catalog.provider_base();
    match catalog.as_ref() {
        model_catalog::ModelSource::Account(account) => {
            settings.default_model = None;
            register_api_provider(account.clone());
        }
        model_catalog::ModelSource::Direct(profile) => {
            let protocols: &[&str] = if profile.model.api.is_empty() {
                &[
                    "openai-completions",
                    "openai-responses",
                    "anthropic-messages",
                ]
            } else {
                &[profile.model.api.as_str()]
            };
            for api in protocols {
                match profile.provider(api) {
                    Ok(provider) => register_api_provider(provider),
                    Err(error) => {
                        output.diagnostic(format_args!("{error}"));
                        return ExitCode::from(2);
                    }
                }
            }
        }
        model_catalog::ModelSource::Catalog(source) => {
            let brief = settings
                .branch_brief
                .unwrap_or(true)
                .then(|| launch_context::BriefSource::new(headless_mcp::launch_token()))
                .flatten();
            let register = |provider: Arc<dyn sawyer_ai::ApiProvider>| {
                register_api_provider(match &brief {
                    Some(brief) => brief.wrap(provider),
                    None => provider,
                });
            };
            let provider_client = match source.provider_client() {
                Ok(client) => client,
                Err(error) => {
                    eprintln!("Error: {error}");
                    return ExitCode::FAILURE;
                }
            };
            register(Arc::new(
                sawyer_ai::providers::anthropic::AnthropicProvider::new(
                    provider_base,
                    provider_client.clone(),
                ),
            ));
            register(Arc::new(OpenAiCompletionsProvider::with_client(
                provider_base,
                provider_client.clone(),
            )));
            register(Arc::new(OpenAiResponsesProvider::with_client(
                provider_base,
                provider_client,
            )));
        }
    }
    let env_impl: Arc<dyn ExecutionEnv> =
        Arc::new(NativeEnv::new(cwd.clone()).without_env(catalog.key_env()));
    let tool_selection = tools::ToolSelection {
        no_tools: opts.no_tools,
        no_builtin_tools: opts.no_builtin_tools,
        allow: opts.tools.clone(),
        exclude: opts.exclude_tools.clone(),
        read_only_bash: opts.read_only_bash,
    };
    let mut mcp_servers = match setup.as_ref().map(|s| s.servers()).transpose() {
        Ok(servers) => servers.unwrap_or_default(),
        Err(error) => {
            eprintln!("sawyer: {error}");
            return ExitCode::from(2);
        }
    };
    for path in &opts.mcp_configs {
        match mcp_config::load(path, |name| std::env::var(name).ok()) {
            Ok(servers) => mcp_servers.extend(servers),
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "sawyer: --mcp-config: {error}");
                return ExitCode::from(2);
            }
        }
    }
    match mcp_config::launch_servers() {
        Ok(servers) => mcp_servers.extend(servers),
        Err(error) => {
            eprintln!("sawyer: SAWYER_MCP_CONFIG: {error}");
            return ExitCode::from(2);
        }
    }
    // The shared `ask_user` rendezvous. Built once here; the same `Arc` is
    // handed to whichever frontend can answer (interactive TUI / RPC host),
    // which calls `attach()`. Headless print/json never attach, so asks there
    // auto-resolve to their recommended defaults instead of hanging.
    let ask_broker = Arc::new(AskBroker::new());
    let mut ask = AskUserTool::local(ask_broker.clone(), env_impl.clone());
    if matches!(catalog.as_ref(), model_catalog::ModelSource::Catalog(_)) {
        if let Ok(url) = std::env::var("SAWYER_ASK_EVENTS_URL") {
            if !url.trim().is_empty() {
                ask = ask.with_events(url);
            }
        }
    }
    let builtins = tools::candidates(env_impl.clone(), ask);
    // Names that a `--mcp-config` tool cannot take.
    let taken: Vec<String> = builtins
        .iter()
        .map(|tool| tool.name().to_owned())
        .chain(
            sawyer_subagents::tool_names::ALL
                .iter()
                .map(|s| s.to_string()),
        )
        .chain(["open_skill", "present_plan", "manage_job"].map(str::to_owned))
        .collect();
    let agent_allowed = tool_selection.permits(sawyer_subagents::tool_names::AGENT)
        || tool_selection.permits(sawyer_subagents::tool_names::STORED_AGENT);
    let caps_children = tool_selection.caps_child_tools();
    let mut tools = tools::select_tools(builtins, &tool_selection, env_impl.clone());

    // --- session resolution ---
    let sessions_root = opts
        .session_dir
        .clone()
        .or_else(|| settings.session_dir.clone())
        .map(PathBuf::from)
        .unwrap_or_else(paths::sessions_root);

    // Piped stdin is combined with the prompt (not dropped). Don't read it in
    // rpc (stdin is the control protocol) or explicit interactive (the TUI owns
    // stdin); a TTY read is a no-op anyway.
    let stdin_content = if matches!(opts.mode, Mode::Acp | Mode::Interactive) {
        None
    } else {
        input::read_piped_stdin()
    };

    // `@file` arguments are not supported in ACP mode.
    if matches!(opts.mode, Mode::Acp) && !opts.file_args.is_empty() {
        eprintln!("sawyer: @file arguments are not supported in ACP mode");
        return ExitCode::from(2);
    }

    // Check whether this run enters the interactive TUI. Piped stdin or `@file`
    // arguments force a non-interactive print run.
    let want_interactive = match opts.mode {
        Mode::Interactive => true,
        Mode::Print => {
            opts.prompt.trim().is_empty()
                && opts.file_args.is_empty()
                && stdin_content.is_none()
                && std::io::stdout().is_terminal()
        }
        Mode::Json | Mode::Acp => false,
    };

    let headless = !want_interactive && !matches!(opts.mode, Mode::Acp);
    if headless && opts.max_turns == Some(0) {
        let _ = writeln!(
            std::io::stderr(),
            "sawyer: --max-turns expects a number of 1 or more, got 0"
        );
        let _ = writeln!(std::io::stderr(), "Run `sawyer --help`.");
        return ExitCode::from(2);
    }

    if !headless
        && !matches!(
            opts.held,
            sawyer_agent::native_admission::HeldAction::Refuse
        )
    {
        let _ = writeln!(
            std::io::stderr(),
            "sawyer: --send-held and --drop-held are only available in print and JSON modes"
        );
        return ExitCode::from(2);
    }

    // J188: a refused headless command must not create, import or settle a
    // session. RPC receives its inputs later over stdin; the interactive UI owns its input.
    let (message_text, prompt_images) = if want_interactive || matches!(opts.mode, Mode::Acp) {
        (String::new(), Vec::new())
    } else {
        let processed = if opts.file_args.is_empty() {
            input::ProcessedFiles::default()
        } else {
            match input::process_file_mentions(&cwd, &opts.file_args) {
                Ok(processed) => processed,
                Err(e) => {
                    output.diagnostic(format_args!("{e}"));
                    return ExitCode::from(2);
                }
            }
        };
        let message_text = input::build_initial_message(
            stdin_content,
            processed.text,
            std::mem::take(&mut opts.prompt),
        );
        if message_text.trim().is_empty() && processed.images.is_empty() {
            output.diagnostic(format_args!(
                "no prompt provided. Pass a prompt, @file, or pipe one on stdin."
            ));
            let _ = writeln!(std::io::stderr(), "Run `sawyer --help`.");
            return ExitCode::from(2);
        }
        (message_text, processed.images)
    };

    let rounds = if want_interactive {
        usize::MAX
    } else {
        opts.max_turns
            .unwrap_or(sawyer_agent::config::DEFAULT_MAX_TURNS)
            .max(1)
    };
    let limits = match NativeRunSettings::new(
        rounds as u64,
        sawyer_agent::config::DEFAULT_MAX_RETRIES as u32,
    ) {
        Ok(limits) => limits,
        Err(error) => {
            output.diagnostic(format_args!("{error}"));
            return ExitCode::from(2);
        }
    };
    let mut draft = if want_interactive
        && can_start_draft(&opts, &models)
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
    {
        models.first().and_then(|model| {
            modes::interactive::Startup::start(
                model.clone(),
                cwd.clone(),
                catalog.key_env().map(str::to_owned),
                settings.theme.as_deref(),
            )
        })
    } else {
        None
    };
    if draft.is_some() && std::io::stderr().is_terminal() {
        output.defer_diagnostics();
    }
    let mut opened = match open_session(
        &opts,
        &sessions_root,
        &cwd,
        &limits,
        want_interactive,
        &mut output,
    )
    .await
    {
        Ok(session) => session,
        Err(code) => return code,
    };
    let pending_child_result_count = opened.recovery.pending_child_result_count;
    let selected = if want_interactive {
        headless_setup::resolve_run_model(&opened, &opts, &models, &settings, true, &mut output)
            .and_then(|model| {
                headless_setup::apply_name(&opened, &opts, &mut output)?;
                Ok(model)
            })
    } else {
        headless_setup::prepare(&mut opened, &opts, &models, &settings, &mut output)
    };
    let headless_setup::RunModel {
        settings: request,
        provider,
        notice,
    } = match selected {
        Ok(model) => model,
        Err(code) => return code,
    };
    let registry = child_manager::registry(&cwd);
    let mut remote = None;
    if !mcp_servers.is_empty() && !tool_selection.no_tools {
        let discovery = remote.get_or_insert_with(headless_mcp::Discovery::empty);
        let servers =
            discovery.add_servers(&mcp_servers, &taken, output.surface_sender(), |warning| {
                output.diagnostic(format_args!("{warning}"));
            });
        let found = tokio::select! {
            result = servers => result,
            _ = modes::interactive::Startup::quit(&mut draft) => return ExitCode::SUCCESS,
        };
        match found {
            Ok(added) => tools.extend(
                added
                    .into_iter()
                    .filter(|tool| tool_selection.permits_configured(tool.name()))
                    .map(sawyer_tools::native_tool::SelectedTool::Bound),
            ),
            Err(error) => {
                output.diagnostic(format_args!("{error}"));
                return ExitCode::from(2);
            }
        }
    }
    if let Some(setup) = setup.as_ref().filter(|_| !tool_selection.no_tools) {
        let mut reserved = taken;
        reserved.extend(tools.iter().map(|t| t.name().to_owned()));
        match modes::acp::stdio_mcp::discover(
            &setup.params,
            &opts,
            &cwd,
            catalog.key_env(),
            &reserved,
        )
        .await
        {
            Ok(found) => tools.extend(
                found
                    .into_iter()
                    .filter(|t| tool_selection.permits_configured(t.name())),
            ),
            Err(e) => {
                eprintln!("sawyer: {e}");
                return ExitCode::from(2);
            }
        }
    }
    // Child permissions include permitted search tools for read-only agents.
    let permitted_names: Vec<_> = tools.iter().map(|t| t.name().to_string()).collect();
    let local_mode = tool_selection.local_mode();
    let plan_search = local_mode.take_plan_search(&mut tools);
    let tool_names: Vec<_> = tools.iter().map(|t| t.name().to_string()).collect();
    // Experimental code mode. Each tool call of a script is a nested call of
    // the run, with its own authorization. Thus a script can call a tool that
    // the host approves.
    let script_options = tools::code_mode_options(settings_manager.code_mode_limits());
    let exec = match tools::code_mode_tool(
        opts.code_mode.or(settings.code_mode).unwrap_or(false),
        &tool_selection,
        &tools,
        settings_manager.script_selector(),
        &script_options,
    ) {
        Ok(tool) => tool,
        Err(reason) => {
            // The diagnostic goes to stderr. In ACP mode, stdout carries
            // only the protocol.
            output.diagnostic(format_args!(
                "code mode is on, but exec is not available: {}.",
                reason.reason()
            ));
            None
        }
    };
    let parent_path = opened.location.as_ref().map(|l| l.path.as_path());
    if !want_interactive {
        if setup.is_none() && banner::acts_without_asking(&tool_names, agent_allowed) {
            for (index, line) in banner::SAFETY_WARNING_LINES.iter().enumerate() {
                let label = if index == 0 { "warning:" } else { "        " };
                output.diagnostic(format_args!("{label} {line}"));
            }
        }
        output.diagnostic(format_args!(
            "using model '{}' via {provider_base}",
            request.model.id
        ));
        if let Some(path) = parent_path {
            output.diagnostic(format_args!("session {}", path.display()));
        }
    }

    let context_files = if opts.no_context_files {
        Vec::new()
    } else {
        input::load_context_files(&cwd)
    };
    // Skills: explicit `--skill` paths first (highest precedence, loaded even with
    // `--no-skills`), then discovered roots (project nearest-first, then global)
    // unless `--no-skills`. Name collisions resolve keep-first, so the most
    // specific definition wins. Only metadata reaches the prompt — the model
    // reads a skill's file on demand (progressive disclosure).
    let roots = if opts.no_skills {
        Vec::new()
    } else {
        skill_discovery_roots(&cwd)
    };
    let skills =
        match sawyer_skills::load_skill_catalog(opts.skill_paths.iter().map(Path::new), &roots)
            .await
        {
            Ok(catalog) => Arc::new(catalog),
            Err(error) => {
                output.diagnostic(format_args!("skills: {error}"));
                return ExitCode::from(2);
            }
        };
    let skills_block = sawyer_skills::format_catalog_for_native_prompt(&skills);
    let runtime_skills =
        (skills_block.is_some() && tool_selection.permits("open_skill")).then(|| {
            sawyer_runtime_host::controller::SkillConfiguration {
                catalog: skills.clone(),
                max_body_bytes: 100 * 1024,
            }
        });
    let mut append = opts.append_system_prompt.clone();
    if let Some(extra) = &settings.append_system_prompt {
        append.extend(extra.iter().cloned());
    }
    // --- sub-agents: decide availability up front so the launcher + its two
    // companions are advertised in the system prompt (tool list + delegation
    // guidelines). Subagents are a first-class, default part of how sawyer
    // works, so the prompt must reflect them whenever they're enabled. The same
    // `agent_allowed` gate also controls whether the tools are actually pushed
    // onto the run's tool set below. ---

    let mut prompt_tool_names = tool_names.clone();
    if agent_allowed {
        prompt_tool_names.extend(
            sawyer_subagents::tool_names::ALL
                .iter()
                .map(|s| s.to_string()),
        );
    }

    let system_policy: Option<Arc<str>> = opts
        .system_policy
        .take()
        .filter(|text| !text.is_empty())
        .map(Arc::from);
    let prompt_options = SystemPromptOptions {
        system_policy: system_policy.as_deref(),
        custom_prompt: opts
            .system_prompt
            .as_deref()
            .or(settings.system_prompt.as_deref()),
        append: &append,
        cwd: &cwd,
        tool_names: &prompt_tool_names,
        context_files: &context_files,
        skills_block: skills_block.as_deref(),
        code_mode: false,
    };
    let child_prompt = build_system_prompt(&prompt_options);
    let job_timeout = std::time::Duration::from_secs(
        opts.job_timeout
            .or(settings.job_timeout_seconds)
            .filter(|&seconds| seconds > 0)
            .unwrap_or(sawyer_agent::DEFAULT_JOB_TIMEOUT.as_secs()),
    );
    let join_mode =
        sawyer_subagents::JoinMode::from_setting(settings.subagent_join_mode.as_deref());
    let group_timeout = settings
        .subagent_group_timeout_secs
        .map(std::time::Duration::from_secs)
        .unwrap_or(sawyer_subagents::group_join::DEFAULT_GROUP_TIMEOUT);
    let group_join_timeout = match join_mode {
        sawyer_subagents::JoinMode::Async => std::time::Duration::ZERO,
        sawyer_subagents::JoinMode::Smart => group_timeout,
    };
    // Do not give child agents the main session's jobs or script API.
    let job_tools =
        !tool_selection.no_tools && tool_selection.permits(sawyer_agent::MANAGE_JOB_NAME);
    let jobs = opened
        .composition
        .create_job_supervisor(sawyer_agent::JobLimits {
            group_join_timeout,
            expose_manage_job: job_tools,
            ..Default::default()
        });
    let main_tool_names = (exec.is_some() || job_tools).then(|| {
        let mut names = prompt_tool_names.clone();
        if let Some(tool) = &exec {
            names.push(tool.name().to_string());
        }
        if job_tools {
            names.push(sawyer_agent::MANAGE_JOB_NAME.into());
        }
        names
    });
    let main_prompt = (runtime_skills.is_some() || main_tool_names.is_some()).then(|| {
        build_system_prompt(&SystemPromptOptions {
            skills_block: prompt_options
                .skills_block
                .filter(|_| runtime_skills.is_none()),
            tool_names: main_tool_names
                .as_deref()
                .unwrap_or(prompt_options.tool_names),
            code_mode: exec.is_some(),
            ..prompt_options
        })
    });

    // Child workers have no editor callback. Deny tools that would require an unanswered permission request.
    let parent_tool_cap = if setup.is_some() {
        Some(
            permitted_names
                .iter()
                .filter(|name| {
                    (opts.skip_permissions || opts.allow_tools.contains(name))
                        && !(opts.read_only_bash && *name == "bash")
                })
                .cloned()
                .collect(),
        )
    } else {
        caps_children.then_some(permitted_names)
    };
    let subagent_manager = child_manager::build(child_manager::LaunchInputs {
        registry,
        remote: remote.as_ref(),
        key_env: catalog.key_env(),
        env: env_impl.clone(),
        cwd: &cwd,
        sessions_root: &sessions_root,
        native_prompt: &child_prompt,
        models: &models,
        model: &request.model,
        parent_path,
        parent_id: opened.location.as_ref().map(|location| location.id.clone()),
        enabled_models: settings.enabled_models.as_deref(),
        system_policy,
        parent_tool_cap,
        local_mode,
    });
    if agent_allowed {
        child_manager::attach(&mut tools, &subagent_manager);
    }
    // Each run gets its own `exec`, from the tools of that run.
    let scripts = exec
        .is_some()
        .then(|| settings_manager.script_selector().clone());
    let mut tools = tools::RunTools::new(tools, scripts).with_plan_search(plan_search);
    if exec.is_some() {
        // The full output of a script stays for a fixed time.
        if let Some(dir) = &script_options.output_dir {
            sawyer_codemode::prune_output_files(dir);
        }
        tools = tools.with_options(script_options);
    }

    // The auto-compaction settings of every mode below. The trigger percent
    // comes from `SAWYER_AUTO_COMPACT_THRESHOLD_PERCENT`, read here only.
    let compaction_settings = compaction::auto_compaction_settings_from_env();

    let system_prompt = main_prompt.unwrap_or(child_prompt);
    if !want_interactive {
        drop(skills);
        let tools = tools.agent();
        if let Some(setup) = setup {
            let approve_tools = tools
                .iter()
                .map(|tool| tool.name())
                .chain(runtime_skills.as_ref().map(|_| "open_skill"))
                .filter(|name| {
                    tools::host_approves(true, opts.skip_permissions, &opts.allow_tools, name)
                })
                .map(str::to_owned)
                .collect();
            return modes::acp::run(modes::acp::SessionOptions {
                jobs,
                job_timeout,
                setup,
                cwd,
                tools,
                system_prompt,
                models,
                model: request.model,
                reasoning: request.reasoning,
                temperature: request.temperature,
                max_tokens: request.max_tokens,
                session: opened,
                skills: runtime_skills,
                remote,
                subagent_manager,
                ask_broker,
                compaction_settings,
                approve_tools,
            })
            .await;
        }
        let system_prompt: Arc<str> = Arc::from(system_prompt);
        let headless_jobs = (!tool_selection.no_tools).then(|| jobs.clone());
        let build_configuration =
            |opened: &native_session::OpenedSession,
             provider: Arc<dyn sawyer_ai::ApiProvider>,
             request: &NativeModelSettings,
             tools_list: &[sawyer_tools::native_tool::SelectedTool],
             skills_cfg: &Option<sawyer_runtime_host::controller::SkillConfiguration>| {
                let (clock, delay) = native_configuration::production_timing();
                // Print mode has one tool list, with the native policy. The list
                // has the label of the full tools, so the serial of a stored
                // session continues.
                let bound = opened.composition.fixed_tools(
                    sawyer_agent::native_authorization::configuration(),
                    native_configuration::BUILD_LIST,
                    headless_setup::bind(tools_list),
                )?;
                Ok::<_, sawyer_agent::composition::Error>(native_configuration::configuration(
                    native_configuration::NativeControllerInputs {
                        provider,
                        model: opened.inference_settings(request.clone()),
                        system: Arc::clone(&system_prompt),
                        tools: bound,
                        tool_mode: ToolExecutionMode::Parallel,
                        job_timeout: Some(job_timeout),
                        jobs: headless_jobs.clone(),
                        compaction: Some(compaction_settings),
                        skills: skills_cfg.as_ref().map(|s| {
                            sawyer_runtime_host::controller::SkillConfiguration {
                                catalog: s.catalog.clone(),
                                max_body_bytes: s.max_body_bytes,
                            }
                        }),
                    },
                    clock,
                    delay,
                ))
            };
        let configuration =
            match build_configuration(&opened, provider.clone(), &request, &tools, &runtime_skills)
            {
                Ok(configuration) => configuration,
                Err(error) => {
                    jobs::shutdown(&jobs).await;
                    if let Some(d) = &remote {
                        d.close().await;
                    }
                    output.diagnostic(format_args!("session: {error}"));
                    return ExitCode::from(2);
                }
            };
        let prompt = UserMessage {
            content: user_content(message_text, prompt_images),
            timestamp: now_ms(),
        };
        let mut started = match sawyer_agent::native_admission::start_native(
            &opened.composition,
            prompt,
            opts.held,
            configuration,
        ) {
            Ok(started) => started,
            Err(error) => {
                jobs::shutdown(&jobs).await;
                if let Some(d) = &remote {
                    d.close().await;
                }
                return headless_setup::admission_error(error, &mut output);
            }
        };
        if matches!(
            started,
            sawyer_agent::composition::StartOutcome::Started { .. }
        ) {
            output.pending_child_results(pending_child_result_count);
        }
        let mut end = output
            .finish_run(&mut started, std::future::ready(()))
            .await;
        // Drain background jobs in headless mode and wake successor runs until
        // all active jobs finish, the idle drain deadline expires, or the user interrupts.
        let drain_idle_limit = std::cmp::max(
            job_timeout.saturating_mul(10),
            std::time::Duration::from_secs(300),
        );
        let mut wake_turns = 1usize;
        let mut drain_deadline = tokio::time::Instant::now() + drain_idle_limit;
        while matches!(end, headless_end::End::Success) && wake_turns < rounds {
            let report = match jobs::deliver(&jobs, true) {
                Ok(report) => report,
                Err(error) => {
                    output.diagnostic(format_args!("job delivery failed: {error}"));
                    end = headless_end::End::Failure(Some(error.into()));
                    break;
                }
            };
            if !report.events.is_empty() {
                drain_deadline = tokio::time::Instant::now() + drain_idle_limit;
            }
            if report.woke {
                let next_config = match build_configuration(
                    &opened,
                    provider.clone(),
                    &request,
                    &tools,
                    &runtime_skills,
                ) {
                    Ok(config) => config,
                    Err(error) => {
                        output.diagnostic(format_args!("session: {error}"));
                        end = headless_end::End::Failure(Some(error.to_string().into()));
                        break;
                    }
                };
                match opened.composition.start_after_child(next_config) {
                    Ok(Some(sawyer_agent::composition::PendingStart::Started(mut stream))) => {
                        wake_turns += 1;
                        end = output.finish_stream(&mut stream).await;
                        drain_deadline = tokio::time::Instant::now() + drain_idle_limit;
                        continue;
                    }
                    Ok(Some(sawyer_agent::composition::PendingStart::NotStarted(reason))) => {
                        output.diagnostic(format_args!(
                            "could not resume after background job: {reason:?}"
                        ));
                        break;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        output.diagnostic(format_args!("session: {error}"));
                        end = headless_end::End::Failure(Some(error.to_string().into()));
                        break;
                    }
                }
            }
            if !jobs.has_pending() {
                break;
            }
            tokio::select! {
                _ = jobs.changed() => {}
                _ = tokio::time::sleep_until(drain_deadline) => {
                    output.diagnostic(format_args!(
                        "background jobs did not finish within {}s; cancelling",
                        drain_idle_limit.as_secs()
                    ));
                    break;
                }
                _ = tokio::signal::ctrl_c() => {
                    break;
                }
            }
        }
        jobs::shutdown(&jobs).await;
        subagent_manager.abort_all();
        subagent_manager.dispose().await;
        if let Some(d) = &remote {
            d.close().await;
        }
        return match end {
            headless_end::End::Success | headless_end::End::TurnLimit => ExitCode::SUCCESS,
            headless_end::End::Failure(_) => ExitCode::from(1),
            headless_end::End::Refused(_) | headless_end::End::MissingPrompt => ExitCode::from(2),
        };
    }
    modes::interactive::run(modes::interactive::InteractiveOptions {
        draft,
        startup_warnings: output.take_diagnostics(),
        jobs,
        job_timeout,
        session: opened,
        limits,
        models,
        request,
        system: Arc::from(system_prompt),
        compaction_settings,
        runtime_skills,
        remote,
        surfaces: output.take_surfaces(),
        cwd,
        sessions_root,
        env: env_impl,
        full_tools: tools,
        model_catalog: catalog,
        notice,
        subagent_manager,
        skills,
        enable_skill_commands: settings.enable_skill_commands.unwrap_or(true),
        check_for_updates: settings.check_for_updates,
        theme: settings.theme.clone(),
        join_mode,
        group_timeout,
        ask_broker: ask_broker.clone(),
        // A prompt given alongside `-i`/`--interactive` (or `--mode interactive`)
        // seeds the first turn instead of forcing a one-shot print run. A host
        // can use this to kick off work in a fresh worktree while keeping the
        // session live and re-attachable. `@file` expansion happens in the
        // interactive SendPrompt path, so pass the raw prompt through.
        initial_prompt: {
            let seed = opts.prompt.trim();
            (!seed.is_empty()).then(|| opts.prompt.clone())
        },
    })
    .await
}

/// Build a user message's content from combined text + image attachments: a bare
/// string when there are no images, else a text+image block list.
fn user_content(text: String, images: Vec<sawyer_ai::ImageContent>) -> UserContent {
    if images.is_empty() {
        return UserContent::Text(text);
    }
    let mut blocks: Vec<InputContent> = Vec::new();
    if !text.is_empty() {
        blocks.push(InputContent::Text(TextContent {
            text,
            ..Default::default()
        }));
    }
    for image in images {
        blocks.push(InputContent::Image(image));
    }
    UserContent::Blocks(blocks)
}

#[cfg(test)]
#[path = "headless_measurement.rs"]
mod platform_headless_measurement;

#[cfg(test)]
mod tests {
    use super::*;

    fn model_with_id(id: &str) -> Model {
        Model {
            id: id.to_string(),
            name: id.to_string(),
            api: sawyer_ai::api::ANTHROPIC_MESSAGES.to_string(),
            provider: "sawyer".to_string(),
            base_url: "http://127.0.0.1:5288".to_string(),
            reasoning: false,
            thinking_level_map: None,
            input: vec![sawyer_ai::Modality::Text],
            cost: sawyer_ai::ModelCost::default(),
            context_window: 8192,
            max_tokens: 4096,
            headers: None,
            compat: None,
        }
    }

    #[test]
    fn only_unseeded_new_sessions_with_known_protocols_can_start_a_draft() {
        let mut models = [model_with_id("configured"), model_with_id("other")];
        for (args, allowed) in [
            (vec![], true),
            (vec!["-i"], true),
            (vec!["-i", "prompt"], false),
            (vec!["-i", "@file"], false),
            (vec!["--no-session"], false),
            (vec!["--session", "path"], false),
            (vec!["--continue"], false),
            (vec!["--resume"], false),
            (vec!["--resume", "exact"], false),
        ] {
            let words = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            let Parsed::Run(opts) = parse_args(&words) else {
                panic!("{args:?}")
            };
            assert_eq!(can_start_draft(&opts, &models), allowed, "{args:?}");
        }
        let Parsed::Run(opts) = parse_args(&[]) else {
            panic!("expected defaults")
        };
        models[1].api.clear();
        assert!(!can_start_draft(&opts, &models));
        assert!(!can_start_draft(&opts, &[]));
    }

    #[test]
    fn resolve_model_exact_match_has_no_notice() {
        let models = vec![model_with_id("a"), model_with_id("b")];
        let resolved = resolve_model(&models, Some("b")).unwrap();
        assert_eq!(resolved.model.id, "b");
        assert!(resolved.notice.is_none());
    }

    #[test]
    fn resolve_model_falls_back_to_first_with_notice() {
        // The requested model is unavailable: rather than erroring, fall back to
        // the first available model and surface a notice.
        let models = vec![model_with_id("qwen3"), model_with_id("other")];
        let resolved = resolve_model(&models, Some("claude-opus-4-8")).unwrap();
        assert_eq!(resolved.model.id, "qwen3");
        let notice = resolved.notice.expect("expected a fallback notice");
        assert!(notice.contains("claude-opus-4-8"));
        assert!(notice.contains("qwen3"));
    }

    #[test]
    fn resolve_model_errors_only_when_no_models() {
        assert!(resolve_model(&[], Some("anything")).is_err());
        assert!(resolve_model(&[], None).is_err());
    }

    #[test]
    fn claude_skills_stay_out_of_parent_and_child_prompts() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        let write = |dir: &Path, name: &str| {
            let dir = dir.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {name} skill\n---\nbody"),
            )
            .unwrap();
        };
        write(&cwd.join(".sawyer/skills"), "sawyer-own");
        write(&cwd.join(".agents/skills"), "agents-own");
        write(&cwd.join(".claude/skills"), "claude-only");
        let explicit = cwd.join("explicit");
        write(&explicit, "cli-own");
        // Use only the project roots so that the test does not read `$HOME`.
        let roots: Vec<_> = skill_discovery_roots(cwd)
            .into_iter()
            .filter(|root| root.dir.starts_with(cwd))
            .collect();
        let catalog = futures::executor::block_on(sawyer_skills::load_skill_catalog(
            [explicit.join("cli-own").as_path()],
            &roots,
        ))
        .unwrap();
        let block = sawyer_skills::format_catalog_for_native_prompt(&catalog);
        // `run` builds the child prompt this way and gives it to the subagents.
        let child_prompt = build_system_prompt(&SystemPromptOptions {
            system_policy: None,
            custom_prompt: None,
            append: &[],
            cwd,
            tool_names: &[],
            context_files: &[],
            skills_block: block.as_deref(),
            code_mode: false,
        });
        for visible in ["sawyer-own", "agents-own", "cli-own"] {
            assert!(child_prompt.contains(visible), "{child_prompt}");
        }
        assert!(!child_prompt.contains("claude-only"), "{child_prompt}");
        let claude = catalog
            .entries()
            .iter()
            .find(|entry| entry.metadata.name == "claude-only")
            .expect("the slash command still finds the skill");
        assert!(claude.metadata.disable_model_invocation);
        let text =
            futures::executor::block_on(sawyer_skills::open_command_skill(&catalog, &claude.key))
                .unwrap();
        assert!(text.ends_with("body"));
    }

    #[test]
    fn platform_global_skills_skip_only_identical_ancestor_scans() {
        use sawyer_skills::{SkillRoot, SkillSource};
        let path = "home/.agents/skills";
        let mut roots = vec![SkillRoot::new(path, SkillSource::Project, false)];
        let global = SkillRoot::new(path, SkillSource::Global, false);
        add_global_root(&mut roots, global.clone());
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].source, SkillSource::Project);

        add_global_root(&mut roots, global.command_only());
        add_global_root(&mut roots, SkillRoot::new(path, SkillSource::Global, true));
        add_global_root(
            &mut roots,
            SkillRoot::new("other", SkillSource::Global, false),
        );
        assert_eq!(roots.len(), 4);
        assert!(roots[1].command_only);
        assert!(roots[2].include_root_files);
        assert_eq!(roots[3].dir, Path::new("other"));
    }

    #[test]
    fn skill_discovery_roots_precedence_and_flags() {
        use sawyer_skills::SkillSource;
        let roots = skill_discovery_roots(Path::new("/a/b"));
        // Project roots come first, nearest directory first. At each level,
        // `.sawyer/skills` precedes `.agents/skills`, then `.claude/skills`.
        // `.claude/skills` is the lowest-precedence compatibility root.
        assert_eq!(roots[0].dir, PathBuf::from("/a/b/.sawyer/skills"));
        assert_eq!(roots[0].source, SkillSource::Project);
        assert!(roots[0].include_root_files);
        assert_eq!(roots[1].dir, PathBuf::from("/a/b/.agents/skills"));
        assert!(!roots[1].include_root_files);
        assert_eq!(roots[2].dir, PathBuf::from("/a/b/.claude/skills"));
        assert!(!roots[2].include_root_files);
        assert_eq!(roots[3].dir, PathBuf::from("/a/.sawyer/skills"));
        assert_eq!(roots[4].dir, PathBuf::from("/a/.agents/skills"));
        assert_eq!(roots[5].dir, PathBuf::from("/a/.claude/skills"));
        // Global roots come last; at least the `~/.sawyer/skills` one (loose .md).
        assert!(roots
            .iter()
            .any(|r| r.source == SkillSource::Global && r.include_root_files));
        // The global `.claude/skills` compat shim is present and never allows
        // loose `*.md` (SKILL.md dirs only).
        assert!(roots.iter().any(|r| r.dir.ends_with(".claude/skills")
            && r.source == SkillSource::Global
            && !r.include_root_files));
        // Only `.claude/skills` roots are command-only.
        for root in &roots {
            assert_eq!(
                root.command_only,
                root.dir.ends_with(".claude/skills"),
                "{}",
                root.dir.display()
            );
        }
    }
}
