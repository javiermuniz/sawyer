//! Built-in tool selection from the CLI toggle flags.
//!
//! Precedence: a `--tools` allowlist overrides `--no-tools` and
//! `--no-builtin-tools`. Without an allowlist, `--no-tools` or
//! `--no-builtin-tools` clears built-in tools. `--exclude-tools` removes named
//! tools last. `--no-builtin-tools` stays distinct from `--no-tools` because
//! `--mcp-config` tools are not built-in tools.

use std::{borrow::Cow, sync::Arc};

use sawyer_agent::composition::Composition;
use sawyer_agent::native_configuration::{NativeTools, BUILD_LIST, PLAN_LIST};
use sawyer_codemode::{ExecTool, Options, QuickJsEngine, ScriptEngine, ScriptSelector, EXEC};
use sawyer_runtime_host::controller::{ToolList, Withheld};
use sawyer_tools::ExecutionEnv;
use sawyer_tools::{native_tool::SelectedTool, AgentTool, LocalToolMode, ReadOnlyBashTool};
use sawyer_tools::{AskBroker, AskUserTool};

/// Ordered tool candidates before launch discovery. A remote name has no
/// executable implementation until its endpoint advertises it.
pub enum Candidate {
    Native(Arc<dyn AgentTool>),
    Remote(Cow<'static, str>),
}

impl Candidate {
    pub fn name(&self) -> &str {
        match self {
            Self::Native(tool) => tool.name(),
            Self::Remote(name) => name,
        }
    }

    pub fn remote_name(&self) -> Option<&str> {
        match self {
            Self::Native(_) => None,
            Self::Remote(name) => Some(name),
        }
    }

    pub fn bind(self, discovery: Option<&crate::headless_mcp::Discovery>) -> Option<SelectedTool> {
        match self {
            Self::Native(tool) => Some(SelectedTool::Native(tool)),
            Self::Remote(name) => Some(SelectedTool::Bound(
                discovery?.tools.get(name.as_ref())?.clone(),
            )),
        }
    }
}

pub fn canvas_show_available() -> bool {
    std::env::var("SAWYER_CANVAS_OSC").as_deref() == Ok("1")
}

pub fn candidates(
    env: Arc<dyn ExecutionEnv>,
    catalog_tools: bool,
    broker: Arc<AskBroker>,
    launch_tools: &[(String, u32)],
) -> Vec<Candidate> {
    let mut tools: Vec<_> = sawyer_tools::local_tools(env.clone())
        .into_iter()
        .map(Candidate::Native)
        .collect();
    let ask = if catalog_tools {
        if canvas_show_available() {
            tools.push(Candidate::Remote("canvas_show".into()));
        }
        for (name, _) in launch_tools {
            if !tools.iter().any(|tool| tool.name() == name) {
                tools.push(Candidate::Remote(name.clone().into()));
            }
        }
        if std::env::var("SAWYER_CODE_MAP").as_deref() == Ok("1") {
            tools.push(Candidate::Remote("code_map".into()));
        }
        tools.extend(
            [
                "mcp_search",
                "mcp_call",
                "brief_update",
                "research",
                "fetch_url",
            ]
            .map(|name| Candidate::Remote(name.into())),
        );
        let ask = AskUserTool::local(broker, env);
        match std::env::var("SAWYER_ASK_EVENTS_URL") {
            Ok(url) if !url.trim().is_empty() => ask.with_events(url),
            _ => ask,
        }
    } else {
        AskUserTool::local(broker, env)
    };
    tools.push(Candidate::Native(Arc::new(ask)));
    tools
}

/// The tool-toggle flags resolved from the CLI.
#[derive(Debug, Default)]
pub struct ToolSelection {
    /// `--no-tools`: disable every tool.
    pub no_tools: bool,
    /// `--no-builtin-tools`: disable built-in tools (extension/custom kept).
    pub no_builtin_tools: bool,
    /// `--tools <csv>`: allowlist of tool names to enable.
    pub allow: Option<Vec<String>>,
    /// `--exclude-tools <csv>`: denylist of tool names to disable.
    pub exclude: Option<Vec<String>>,
    /// `--read-only-bash`: replace `bash` with `ReadOnlyBashTool`.
    pub read_only_bash: bool,
}

impl ToolSelection {
    pub fn permits(&self, name: &str) -> bool {
        self.allow
            .as_ref()
            .map_or(!self.no_tools && !self.no_builtin_tools, |allow| {
                allow.iter().any(|item| item == name)
            })
            && !self
                .exclude
                .as_ref()
                .is_some_and(|exclude| exclude.iter().any(|item| item == name))
    }

    pub fn local_mode(&self) -> LocalToolMode {
        if self.read_only_bash {
            LocalToolMode::ReadOnlyBash
        } else if self.allow.is_some() {
            LocalToolMode::Explicit
        } else {
            LocalToolMode::Default
        }
    }

    /// True when the CLI explicitly narrowed built-in tools or enabled read-only bash.
    /// An orchestrator-only launch (for example `--tools Agent` or `--tools Agent,ask_user`)
    /// leaves child tool selection to the child agent definition.
    pub fn caps_child_tools(&self) -> bool {
        self.read_only_bash
            || self.exclude.is_some()
            || self.allow.as_ref().is_some_and(|allow| {
                allow
                    .iter()
                    .any(|name| sawyer_subagents::BUILTIN_TOOL_NAMES.contains(&name.as_str()))
            })
    }
}

impl ToolSelection {
    /// Whether a tool of a `--mcp-config` server is enabled. It is not a
    /// built-in tool, so `--no-builtin-tools` keeps it.
    pub fn permits_configured(&self, name: &str) -> bool {
        !self.no_tools
            && self
                .allow
                .as_ref()
                .is_none_or(|allow| allow.iter().any(|item| item == name))
            && !self
                .exclude
                .as_ref()
                .is_some_and(|exclude| exclude.iter().any(|item| item == name))
    }
}

/// Apply `selection` to the built-in `tools` and return the enabled subset.
///
/// An allowlist (`--tools`) selects the named tools and overrides `--no-tools`
/// and `--no-builtin-tools`. Without an allowlist, `--no-*` clears the set, or
/// the full set stays active. `--exclude-tools` removes named tools last.
/// When `selection.read_only_bash` is true, `bash` is replaced with
/// [`ReadOnlyBashTool`].
pub fn select_tools(
    tools: Vec<Candidate>,
    selection: &ToolSelection,
    env: Arc<dyn ExecutionEnv>,
) -> Vec<Candidate> {
    tools
        .into_iter()
        .filter(|tool| selection.permits(tool.name()))
        .map(|tool| {
            if selection.read_only_bash && tool.name() == "bash" {
                Candidate::Native(Arc::new(ReadOnlyBashTool::new(env.clone())))
            } else {
                tool
            }
        })
        .collect()
}

/// True if the host approves each call of tool `name` before the call runs.
///
/// Only ACP mode asks the host. `--dangerously-skip-permissions` turns the
/// question off for all tools, and `--allow-tools` turns it off for one tool.
pub fn host_approves(
    acp: bool,
    skip_permissions: bool,
    allow_tools: &[String],
    name: &str,
) -> bool {
    acp && !skip_permissions && !allow_tools.iter().any(|allowed| allowed == name)
}

/// The reason a run with code mode on gets no `exec` tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoExec {
    /// `--tools`, `--exclude-tools`, or `--no-tools` removes `exec`.
    NotSelected,
    /// A configured MCP tool has the name. That tool keeps its place.
    NameTaken,
    /// No tool of the script API is selected.
    NoScriptTools,
}

impl NoExec {
    /// One sentence for the diagnostic, with no final period.
    pub fn reason(self) -> &'static str {
        match self {
            Self::NotSelected => "the tool selection does not permit exec",
            Self::NameTaken => "a configured tool already has the name exec",
            Self::NoScriptTools => {
                "no tool is available in scripts. A script can call only read, grep, find, \
                 ls, edit, write, and the tools of the configured MCP servers. Of these, a \
                 script has only the tools that the tool selection has, that the setting \
                 `codeModeTools` does not exclude, and that are in the size limit \
                 `codeModeLimits.mcpApiKb`"
            }
        }
    }
}

/// The `exec` tool of this process.
///
/// - `Ok(None)`: code mode is off. This is the default.
/// - `Ok(Some(tool))`: code mode is on, and `tool` is its tool.
/// - `Err(reason)`: code mode is on, but the process gets no `exec`
///   tool. The caller reports the reason.
///
/// With code mode on, `selection` must permit `exec`, as for each other
/// tool. The script API has the tools in `tools` that `selector` selects:
/// see [`ScriptSelector`]. A tool that the host approves is also in the
/// script API: each call of a script is a nested call of the `exec`
/// call, and the run sends it through its normal authorization. `options`
/// has the limits of the tool: the size limit of the MCP declarations can
/// remove each MCP tool from the script API.
pub fn code_mode_tool(
    code_mode: bool,
    selection: &ToolSelection,
    tools: &[SelectedTool],
    selector: &ScriptSelector,
    options: &Options,
) -> Result<Option<SelectedTool>, NoExec> {
    if !code_mode {
        return Ok(None);
    }
    if !selection.permits(EXEC) {
        return Err(NoExec::NotSelected);
    }
    if tools.iter().any(|tool| tool.name() == EXEC) {
        return Err(NoExec::NameTaken);
    }
    exec_for(Arc::new(QuickJsEngine), tools, selector, options)
        .map(Some)
        .ok_or(NoExec::NoScriptTools)
}

/// The directory for the full output of a script, in the config directory.
/// Keep this path for stored results and for the removal of expired files.
const SCRIPT_OUTPUT_DIR: &str = "run-code-output";

/// The options of the `exec` tools of this process: `limits`, and the
/// directory for the full output of a script.
pub fn code_mode_options(limits: sawyer_codemode::Limits) -> Options {
    Options {
        limits,
        output_dir: Some(crate::config::paths::config_dir().join(SCRIPT_OUTPUT_DIR)),
    }
}

/// The `exec` tool for `engine` whose script API comes from `view`.
fn exec_for(
    engine: Arc<dyn ScriptEngine>,
    view: &[SelectedTool],
    selector: &ScriptSelector,
    options: &Options,
) -> Option<SelectedTool> {
    ExecTool::from_view_with(engine, view, selector, options.clone())
        .map(|tool| SelectedTool::Native(Arc::new(tool)))
}

/// Appended to the system prompt while plan mode is active, so the model drafts a
/// plan and presents it through the gate instead of hitting disabled write tools.
pub const PLAN_MODE_PREAMBLE: &str = include_str!("../prompts/plan-mode.md");

/// The text that the model gets for a call to `name`, a tool that the list
/// of the mode `plan` withholds.
fn withheld_reason(plan: bool, name: &str) -> String {
    if plan {
        format!(
            "Plan mode is active, so the tool `{name}` is not available. Plan mode permits no \
             change. Use the read-only tools, and present the plan with `present_plan`."
        )
    } else {
        format!(
            "Plan mode is not active, so the tool `{name}` is not available. Build mode is \
             active. Use the tools available in build mode."
        )
    }
}

/// The script API and the engine of the `exec` tool of each list.
#[derive(Clone)]
struct Scripts {
    selector: ScriptSelector,
    engine: Arc<dyn ScriptEngine>,
}

/// The tools of each mode of this process.
///
/// The list of the process has no `exec` tool. Each list of a mode gets
/// its own `exec`, and its script API comes from the tools of that list.
/// Thus a script that starts in plan mode has only the read-only view.
///
/// Model: `specs/agent-runtime/plan_mode_api.qnt`.
#[derive(Clone)]
pub struct RunTools {
    tools: Vec<SelectedTool>,
    plan_search: Vec<SelectedTool>,
    /// `None`: this process has no `exec` tool.
    scripts: Option<Scripts>,
    /// The limits and the output directory of each `exec` tool.
    options: Options,
}

impl RunTools {
    /// `tools` are the tools of the process, with no `exec` tool.
    /// `scripts`: the selector of the script API, if [`code_mode_tool`]
    /// gave a tool for `tools`. `None`: the process has no `exec` tool.
    pub fn new(tools: Vec<SelectedTool>, scripts: Option<ScriptSelector>) -> Self {
        let scripts = scripts.map(|selector| Scripts {
            selector,
            engine: Arc::new(QuickJsEngine),
        });
        Self {
            tools,
            plan_search: Vec::new(),
            scripts,
            options: Options::default(),
        }
    }

    pub fn with_plan_search(self, plan_search: Vec<SelectedTool>) -> Self {
        Self {
            plan_search,
            ..self
        }
    }

    /// Give each `exec` tool of this process the limits and the output
    /// directory of `options`.
    pub fn with_options(self, options: Options) -> Self {
        Self { options, ..self }
    }

    /// As [`RunTools::new`] with code mode on, for a different selection of
    /// the native tools that a script can call, and for a different engine.
    #[cfg(test)]
    pub fn with_scripts(
        tools: Vec<SelectedTool>,
        permits: fn(&str) -> bool,
        engine: Arc<dyn ScriptEngine>,
    ) -> Self {
        let selector = ScriptSelector::of_native(permits);
        Self {
            tools,
            plan_search: Vec::new(),
            scripts: Some(Scripts { selector, engine }),
            options: Options::default(),
        }
    }

    fn exec(&self, view: &[SelectedTool]) -> Option<SelectedTool> {
        let scripts = self.scripts.as_ref()?;
        exec_for(
            scripts.engine.clone(),
            view,
            &scripts.selector,
            &self.options,
        )
    }

    /// The tools of build mode.
    pub fn agent(&self) -> Vec<SelectedTool> {
        let mut tools = self.tools.clone();
        tools.extend(self.exec(&self.tools));
        tools
    }

    /// Include permitted native search in both the direct and script views of plan mode.
    pub fn plan(&self, env: Arc<dyn ExecutionEnv>) -> Vec<SelectedTool> {
        let mut tools = self.tools.clone();
        tools.extend_from_slice(&self.plan_search);
        sawyer_tools::plan_mode_tools(&tools, env, |view| self.exec(view))
    }

    /// The tool list of a mode, for a session whose mode can change during
    /// a run. The list of plan mode has the system text of plan mode. Each
    /// list withholds the tools that only the other list has: the model
    /// gets a refusal that tells it the mode.
    pub fn list(&self, plan: bool, env: Arc<dyn ExecutionEnv>) -> ToolList {
        let (agent, view) = (self.agent(), self.plan(env));
        let (label, tools, other) = if plan {
            (PLAN_LIST, view, agent)
        } else {
            (BUILD_LIST, agent, view)
        };
        let withheld = other
            .iter()
            .map(|tool| tool.name())
            .filter(|name| !tools.iter().any(|tool| tool.name() == *name))
            .map(|name| Withheld {
                name: name.to_owned(),
                reason: withheld_reason(plan, name),
            })
            .collect();
        ToolList {
            label: Some(label.to_owned()),
            tools: crate::headless_setup::bind(&tools),
            system: plan.then(|| Arc::from(PLAN_MODE_PREAMBLE)),
            withheld,
        }
    }
}

/// The tool lists of one session whose mode can change during a run.
///
/// One function gives the session the list of a mode: [`ModeLists::set`].
/// The start of a run calls it, and a change of the mode calls it. Thus a
/// run and the mode that the user sees have the same list.
///
/// Model: `specs/agent-runtime/plan_mode_api.qnt`.
pub struct ModeLists {
    process: RunTools,
    env: Arc<dyn ExecutionEnv>,
    /// The lists of the session, and the mode of its list now. `None`
    /// before the first use in a session.
    session: Option<(NativeTools, bool)>,
}

impl ModeLists {
    pub fn new(process: RunTools, env: Arc<dyn ExecutionEnv>) -> Self {
        Self {
            process,
            env,
            session: None,
        }
    }

    /// Give the session of `composition` the tool list of a mode, and
    /// return its lists for the next run. A different mode is one commit of
    /// a new policy revision. With a live run, the change applies at once:
    /// the runtime refuses each later call to a tool that the new list
    /// withholds, for a call of the model and for a call of a script, and
    /// the next model request has the tools and the system text of the new
    /// list. On an error, the session keeps its list.
    pub fn set(
        &mut self,
        composition: &Composition,
        plan: bool,
    ) -> Result<NativeTools, sawyer_agent::composition::Error> {
        match &mut self.session {
            Some((tools, mode)) => {
                if *mode != plan {
                    let list = self.process.list(plan, self.env.clone());
                    composition.change_tool_list(tools, list)?;
                    *mode = plan;
                }
                Ok(tools.clone())
            }
            None => {
                let policy = sawyer_agent::native_authorization::configuration();
                let list = self.process.list(plan, self.env.clone());
                let tools = composition.session_tools(policy, list)?;
                self.session = Some((tools.clone(), plan));
                Ok(tools)
            }
        }
    }

    /// The process has a different session. Its lists start at the next
    /// call of [`ModeLists::set`].
    pub fn new_session(&mut self) {
        self.session = None;
    }
}

/// The script API of the `exec` tool in `tools`: the names in `known`
/// that it has. `None`: `tools` has no `exec`. The description of
/// `exec` has one declaration for each tool of its script API.
#[cfg(test)]
fn script_api_of<'a>(tools: &[SelectedTool], known: &[&'a str]) -> Option<Vec<&'a str>> {
    let exec = tools.iter().find_map(|tool| match tool {
        SelectedTool::Native(tool) if tool.name() == EXEC => Some(tool),
        _ => None,
    })?;
    let description = exec.description();
    let has = |name: &&str| description.contains(&format!("\n  {name}(args"));
    Some(known.iter().copied().filter(has).collect())
}

/// Split a comma-separated tool list into trimmed, non-empty names.
pub fn parse_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
#[path = "tools_plan_trace.rs"]
mod plan_trace;

#[cfg(test)]
#[path = "tools_script_failure.rs"]
mod script_failure;
#[cfg(test)]
pub(crate) use script_failure::in_process_run::run_scripts_in;

#[cfg(test)]
#[path = "tools_script_writes.rs"]
mod script_writes;

#[cfg(test)]
mod tests {
    #[test]
    fn configured_tools_survive_no_builtin_tools_but_not_no_tools() {
        let builtin_off = ToolSelection {
            no_builtin_tools: true,
            ..Default::default()
        };
        assert!(builtin_off.permits_configured("host_tool"));
        assert!(!builtin_off.permits("read"));
        let all_off = ToolSelection {
            no_tools: true,
            ..Default::default()
        };
        assert!(!all_off.permits_configured("host_tool"));
        let listed = ToolSelection {
            allow: Some(vec!["host_tool".into()]),
            exclude: Some(vec!["other".into()]),
            ..Default::default()
        };
        assert!(listed.permits_configured("host_tool"));
        assert!(!listed.permits_configured("other"));
        assert!(!listed.permits_configured("third"));
    }

    use super::*;
    use sawyer_tools::NativeEnv;

    fn names(tools: &[Candidate]) -> Vec<String> {
        tools.iter().map(|t| t.name().to_string()).collect()
    }

    pub(super) fn test_env() -> Arc<dyn ExecutionEnv> {
        Arc::new(NativeEnv::new(std::env::temp_dir()))
    }

    fn builtins() -> Vec<Candidate> {
        candidates(test_env(), true, Arc::new(AskBroker::new()), &[])
    }

    fn bash_is_read_only(tools: &[Candidate]) -> bool {
        tools.iter().find(|t| t.name() == "bash").is_some_and(
            |t| matches!(t, Candidate::Native(tool) if tool.description().contains("READ-ONLY")),
        )
    }

    #[test]
    fn default_keeps_all_candidates_before_mode_selection() {
        let selection = ToolSelection::default();
        let kept = select_tools(builtins(), &selection, test_env());
        assert!(!bash_is_read_only(&kept));
        let selected = names(&kept);
        // Launch-dependent tools are optional. Compare the baseline in any environment.
        let core: Vec<String> = selected
            .into_iter()
            .filter(|n| !matches!(n.as_str(), "canvas_show" | "code_map"))
            .collect();
        let (ask, children) = core.split_last().expect("built-in tools");
        assert_eq!(ask, "ask_user");
        assert_eq!(children, sawyer_subagents::BUILTIN_TOOL_NAMES);
    }

    #[test]
    fn no_tools_clears_all() {
        let selection = ToolSelection {
            no_tools: true,
            ..Default::default()
        };
        assert!(select_tools(builtins(), &selection, test_env()).is_empty());
    }

    #[test]
    fn allowlist_selects_named() {
        let selection = ToolSelection {
            allow: Some(vec!["read".into(), "grep".into()]),
            ..Default::default()
        };
        let selected = names(&select_tools(builtins(), &selection, test_env()));
        assert_eq!(selected, vec!["read".to_string(), "grep".to_string()]);
    }

    #[test]
    fn allowlist_wins_over_no_tools() {
        let selection = ToolSelection {
            no_tools: true,
            allow: Some(vec!["read".into()]),
            ..Default::default()
        };
        let selected = names(&select_tools(builtins(), &selection, test_env()));
        assert_eq!(selected, vec!["read".to_string()]);
    }

    #[test]
    fn exclude_removes_named() {
        let selection = ToolSelection {
            exclude: Some(vec!["bash".into(), "write".into(), "edit".into()]),
            ..Default::default()
        };
        let selected = names(&select_tools(builtins(), &selection, test_env()));
        assert!(!selected.contains(&"bash".to_string()));
        assert!(!selected.contains(&"write".to_string()));
        assert!(selected.contains(&"read".to_string()));
    }

    #[test]
    fn exclude_applies_after_allow() {
        let selection = ToolSelection {
            allow: Some(vec!["read".into(), "bash".into()]),
            exclude: Some(vec!["bash".into()]),
            ..Default::default()
        };
        let selected = names(&select_tools(builtins(), &selection, test_env()));
        assert_eq!(selected, vec!["read".to_string()]);
    }

    #[test]
    fn read_only_bash_flag_selects_read_only_bash_without_affecting_plain_bash() {
        let plain_bash = ToolSelection {
            allow: Some(vec!["read".into(), "grep".into(), "bash".into()]),
            ..Default::default()
        };
        let selected = select_tools(builtins(), &plain_bash, test_env());
        assert!(!bash_is_read_only(&selected));

        let review_allow = ToolSelection {
            allow: Some(vec!["read".into(), "grep".into(), "bash".into()]),
            read_only_bash: true,
            ..Default::default()
        };
        let selected = select_tools(builtins(), &review_allow, test_env());
        assert!(bash_is_read_only(&selected));

        let orchestrator = ToolSelection {
            allow: Some(vec!["Agent".into(), "ask_user".into()]),
            ..Default::default()
        };
        assert!(!orchestrator.caps_child_tools());
        assert!(review_allow.caps_child_tools());
    }

    pub(super) fn bound(selection: &ToolSelection) -> Vec<SelectedTool> {
        select_tools(builtins(), selection, test_env())
            .into_iter()
            .filter_map(|tool| tool.bind(None))
            .collect()
    }

    #[test]
    fn search_follows_mode_and_never_restores_excluded_tools() {
        let selection = ToolSelection {
            exclude: Some(parse_csv("grep")),
            ..Default::default()
        };
        let mut tools = bound(&selection);
        let search = selection.local_mode().take_plan_search(&mut tools);
        let process =
            RunTools::new(tools, Some(ScriptSelector::default())).with_plan_search(search);
        for (plan, expected) in [
            (false, "read,write,edit"),
            (true, "read,ls,find"),
            (false, "read,write,edit"),
        ] {
            let view = if plan {
                process.plan(test_env())
            } else {
                process.agent()
            };
            assert_eq!(script_api_of(&view, &LOCAL).unwrap().join(","), expected);
            for name in ["ls", "find", "grep"] {
                assert_eq!(
                    view.iter().any(|t| t.name() == name),
                    plan && name != "grep"
                );
            }
        }
    }

    /// The script API of the `exec` tool that code mode adds, if any.
    fn script_api(code_mode: bool, selection: &ToolSelection) -> Option<String> {
        let mut tools = bound(selection);
        selection.local_mode().take_plan_search(&mut tools);
        let tool = code_mode_tool(
            code_mode,
            selection,
            &tools,
            &ScriptSelector::default(),
            &Options::default(),
        )
        .ok()
        .flatten()?;
        assert_eq!(tool.name(), EXEC);
        Some(script_api_of(&[tool], &LOCAL)?.join(","))
    }

    const LOCAL: [&str; 7] = ["read", "ls", "find", "grep", "write", "edit", "bash"];

    // Model: `specs/agent-runtime/plan_mode_api.qnt`. The trace test in
    // `tools_plan_trace.rs` replays the model on the same lists.
    #[test]
    fn each_run_gets_the_script_api_of_its_own_tools() {
        let full = bound(&ToolSelection::default());
        let api = |tools: &[SelectedTool]| script_api_of(tools, &LOCAL).map(|api| api.join(","));
        // Each tool of a run is in its script API here. The default script
        // API has only tools that read, so it cannot show the rule.
        let process = RunTools::with_scripts(full.clone(), |_| true, Arc::new(QuickJsEngine));
        let agent = "read,ls,find,grep,write,edit,bash";
        assert_eq!(api(&process.agent()).as_deref(), Some(agent));
        let plan = process.plan(test_env());
        assert_eq!(api(&plan).as_deref(), Some("read,ls,find,grep,bash"));
        // The run has the read-only `bash`, and a script call goes to the
        // tools of the run.
        let bash = plan.iter().find(|tool| tool.name() == "bash");
        assert!(matches!(
            bash,
            Some(SelectedTool::Native(tool)) if tool.description().contains("READ-ONLY")
        ));
        assert!(!plan
            .iter()
            .any(|tool| ["write", "edit"].contains(&tool.name())));
        // After plan mode, the full script API is back.
        assert_eq!(api(&process.agent()).as_deref(), Some(agent));

        // The default script API has `write` and `edit` in build mode
        // only: the read-only view of plan mode does not have them.
        let process = RunTools::new(full.clone(), Some(ScriptSelector::default()));
        assert_eq!(
            api(&process.agent()).as_deref(),
            Some("read,ls,find,grep,write,edit")
        );
        assert_eq!(
            api(&process.plan(test_env())).as_deref(),
            Some("read,ls,find,grep")
        );
        // A settings file removes a tool from the script API of each mode.
        let (selector, errors) = ScriptSelector::from_settings([(
            "settings.json",
            &serde_json::json!({ "exclude": ["write", "grep"] }),
        )]);
        assert!(errors.is_empty(), "{errors:?}");
        let process = RunTools::new(full.clone(), Some(selector));
        assert_eq!(api(&process.agent()).as_deref(), Some("read,ls,find,edit"));
        assert_eq!(
            api(&process.plan(test_env())).as_deref(),
            Some("read,ls,find")
        );
        // With code mode off, no run has `exec`.
        let process = RunTools::new(full, None);
        assert_eq!(api(&process.agent()), None);
        assert_eq!(api(&process.plan(test_env())), None);
    }

    #[test]
    fn the_list_of_a_mode_withholds_the_tools_of_the_other_mode_with_a_reason() {
        let process = RunTools::new(
            bound(&ToolSelection::default()),
            Some(ScriptSelector::default()),
        );
        let names = |list: &ToolList| -> Vec<String> {
            let names = list.tools.iter().map(|(tool, _)| tool.definition().name);
            names.collect()
        };
        let withheld = |list: &ToolList| -> Vec<String> {
            list.withheld.iter().map(|w| w.name.clone()).collect()
        };

        let plan = process.list(true, test_env());
        assert_eq!(plan.label.as_deref(), Some("plan"));
        assert_eq!(plan.system.as_deref(), Some(PLAN_MODE_PREAMBLE));
        // The list has no writer, and it names each one as withheld.
        assert_eq!(withheld(&plan), ["write", "edit"]);
        for name in ["read", "bash", EXEC, "present_plan"] {
            assert!(names(&plan).iter().any(|tool| tool == name), "{name}");
        }
        // The refusal tells the model that plan mode is active.
        for tool in &plan.withheld {
            assert!(tool.reason.starts_with("Plan mode is active"), "{tool:?}");
            assert!(tool.reason.contains(&format!("`{}`", tool.name)));
        }

        let build = process.list(false, test_env());
        assert_eq!(build.label.as_deref(), Some("build"));
        assert_eq!(build.system, None);
        assert_eq!(withheld(&build), ["present_plan"]);
        assert!(build.withheld[0]
            .reason
            .starts_with("Plan mode is not active"));
        for name in ["write", "edit", "bash", EXEC] {
            assert!(names(&build).iter().any(|tool| tool == name), "{name}");
        }
        // No list withholds a tool that it has: the runtime refuses such a
        // list.
        for list in [&plan, &build] {
            assert!(withheld(list)
                .iter()
                .all(|name| !names(list).contains(name)));
        }
    }

    #[test]
    fn code_mode_off_adds_no_tool() {
        let selection = ToolSelection::default();
        assert!(script_api(false, &selection).is_none());
        // The selected tools are the same with code mode on. `exec` is
        // one more tool: it replaces no direct tool.
        let before = names(&select_tools(builtins(), &selection, test_env()));
        assert!(!before.iter().any(|name| name == EXEC));
        assert!(script_api(true, &selection).is_some());
        assert_eq!(
            names(&select_tools(builtins(), &selection, test_env())),
            before
        );
    }

    #[test]
    fn code_mode_exposes_only_selected_tools_of_the_script_api() {
        let all = ToolSelection::default();
        // Scripts cannot call Bash. Search tools require an explicit selection or a restricted shell.
        assert_eq!(script_api(true, &all).as_deref(), Some("read,write,edit"));
        let restricted = ToolSelection {
            read_only_bash: true,
            ..Default::default()
        };
        assert_eq!(
            script_api(true, &restricted).as_deref(),
            Some("read,ls,find,grep,write,edit")
        );
        let excluded = ToolSelection {
            exclude: Some(vec!["grep".into(), "ls".into(), "write".into()]),
            ..Default::default()
        };
        assert_eq!(script_api(true, &excluded).as_deref(), Some("read,edit"));
        let listed = ToolSelection {
            allow: Some(vec!["read".into(), "bash".into(), EXEC.into()]),
            ..Default::default()
        };
        assert_eq!(script_api(true, &listed).as_deref(), Some("read"));
    }

    #[test]
    fn code_mode_obeys_the_tool_selection_for_exec_itself() {
        // An allowlist must name `exec`, as for each other tool.
        let unlisted = ToolSelection {
            allow: Some(vec!["read".into(), "grep".into()]),
            ..Default::default()
        };
        assert!(script_api(true, &unlisted).is_none());
        let excluded = ToolSelection {
            exclude: Some(vec![EXEC.into()]),
            ..Default::default()
        };
        assert!(script_api(true, &excluded).is_none());
        let none = ToolSelection {
            no_tools: true,
            ..Default::default()
        };
        assert!(script_api(true, &none).is_none());
        // No tool of the script API is selected, so the script API is empty.
        let shell = ToolSelection {
            allow: Some(vec!["bash".into(), "ask_user".into(), EXEC.into()]),
            ..Default::default()
        };
        assert!(script_api(true, &shell).is_none());
        // `write` is a tool of the script API.
        let writer = ToolSelection {
            allow: Some(vec!["bash".into(), "write".into(), EXEC.into()]),
            ..Default::default()
        };
        assert_eq!(script_api(true, &writer).as_deref(), Some("write"));
    }

    #[test]
    fn code_mode_that_adds_no_tool_gives_a_reason() {
        let tool = |code_mode: bool, selection: &ToolSelection| {
            code_mode_tool(
                code_mode,
                selection,
                &bound(selection),
                &ScriptSelector::default(),
                &Options::default(),
            )
        };
        let reason = |selection: &ToolSelection| tool(true, selection).err().expect("no exec tool");
        let all = ToolSelection::default();
        // Code mode off is not a failure. It needs no report.
        assert!(matches!(tool(false, &all), Ok(None)));
        let unlisted = ToolSelection {
            allow: Some(vec!["read".into()]),
            ..Default::default()
        };
        assert_eq!(reason(&unlisted), NoExec::NotSelected);
        let writers = ToolSelection {
            allow: Some(vec!["bash".into(), EXEC.into()]),
            ..Default::default()
        };
        assert_eq!(reason(&writers), NoExec::NoScriptTools);
        // Each reason is one sentence that the diagnostic completes.
        for reason in [
            NoExec::NotSelected,
            NoExec::NameTaken,
            NoExec::NoScriptTools,
        ] {
            assert!(!reason.reason().ends_with('.'), "{reason:?}");
        }
    }

    #[test]
    fn code_mode_keeps_tools_that_the_host_approves_in_scripts() {
        // In ACP mode with no `--allow-tools`, the host approves each tool.
        // The script API does not depend on it: each call of a script asks
        // the host.
        let all = ToolSelection::default();
        let tools = bound(&all);
        assert!(tools
            .iter()
            .all(|tool| host_approves(true, false, &[], tool.name())));
        assert_eq!(script_api(true, &all).as_deref(), Some("read,write,edit"));
    }

    #[test]
    fn parse_csv_trims_and_drops_empty() {
        assert_eq!(
            parse_csv(" read , bash ,, grep"),
            vec!["read", "bash", "grep"]
        );
        assert!(parse_csv("  ,  ").is_empty());
    }
}
