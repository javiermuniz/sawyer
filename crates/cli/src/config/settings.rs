//! JSON configuration files, merged with project settings over global settings.

use std::path::Path;

use sawyer_codemode::{Limits, ScriptSelector, LIMITS_KEY, MCP_API_KEY};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The persisted settings schema.
///
/// Unknown keys are ignored so extra fields in a settings file do not fail load.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Default model id when `-m/--model` is not given (`defaultModel`).
    pub default_model: Option<String>,
    /// Protocol for models without an endpoint API hint.
    pub default_api: Option<String>,
    /// Default reasoning level: `off`/`minimal`/`low`/`medium`/`high`/`xhigh`.
    pub default_thinking_level: Option<String>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u64>,
    /// Override for the sessions directory (`sessionDir`).
    pub session_dir: Option<String>,
    /// Replaces the default system prompt entirely.
    pub system_prompt: Option<String>,
    /// Appended to the system prompt.
    pub append_system_prompt: Option<Vec<String>>,
    /// Whether skills are invocable as `/<skill-name>` slash commands in the
    /// interactive TUI (S3). Absent ⇒ enabled (default on); built-in commands
    /// always take precedence over a same-named skill.
    pub enable_skill_commands: Option<bool>,
    /// Include the current branch brief in each model request. Enabled by default.
    #[serde(alias = "ledgerGoal")]
    pub branch_brief: Option<bool>,
    /// How background sub-agent completions are delivered: `smart` (group-join —
    /// batch a parallel spawn's completions into one notification; the default)
    /// or `async` (one notification per completion). Absent ⇒ `smart`. Kept a
    /// string so a typo degrades to the default rather than failing the parse.
    pub subagent_join_mode: Option<String>,
    /// Group-join (smart mode) straggler window in seconds: how long a batch
    /// waits for its remaining members after the first one finishes before
    /// delivering the finished ones and re-batching the rest. Absent ⇒ 120.
    pub subagent_group_timeout_secs: Option<u64>,
    /// Foreground time limit in seconds for tools and background jobs
    /// (`jobTimeoutSeconds`). Absent means 30. `--job-timeout` overrides this value.
    pub job_timeout_seconds: Option<u64>,
    /// Check once every 24 hours for a newer Sawyer release in interactive mode
    /// (`checkForUpdates`). Absent means enabled for standalone installs.
    /// `SAWYER_NO_UPDATE_CHECK=1` overrides this value.
    pub check_for_updates: Option<bool>,
    /// Allow-set for caller-supplied sub-agent models (`enabledModels`).
    ///
    /// Each entry is an exact `provider/id`, a bare `id`, or a glob (`*` or `?`,
    /// for example `*sonnet*` or `anthropic/*`). `None` or an empty list allows
    /// all models. On merge, a project list replaces the global list instead of
    /// concatenating it. Enforced in `sawyer-subagents`.
    pub enabled_models: Option<Vec<String>>,
    /// Color theme preset for the interactive TUI: `dark`, `light`, or `ansi`.
    /// Defaults to `dark`. `SAWYER_THEME` overrides this value.
    pub theme: Option<String>,
    /// Experimental code mode (`codeMode`): add the `exec` tool, which
    /// runs a script that calls other tools. Absent means off.
    /// `--code-mode` and `--no-code-mode` override this value.
    pub code_mode: Option<bool>,
    /// The limits of one code mode script (`codeModeLimits`): an object
    /// with the keys `timeoutSeconds`, `memoryMb`, `maxToolCalls`,
    /// `parallelCalls`, `outputKb`, `outputLines`, and `mcpApiKb`. Each key
    /// is optional.
    /// On merge, each key of the project object replaces that key of the
    /// global object, with one exception: a 0 for `mcpApiKb` in the global
    /// object stays. A value that is not an object is an error of its
    /// file, and the other file still applies. See
    /// [`SettingsManager::code_mode_limits`] for the
    /// validated limits, and [`Limits::from_settings`] for the values.
    pub code_mode_limits: Option<Value>,
    /// The tools that a code mode script cannot call (`codeModeTools`): an
    /// object with the key `exclude`, a list of names. A file only removes
    /// tools from the script API. The two files do not merge by a
    /// replacement: a script loses each tool that the global file or the
    /// project file excludes. See [`SettingsManager::script_selector`] for
    /// the validated selection, and [`ScriptSelector::from_settings`] for
    /// the form of a name.
    pub code_mode_tools: Option<Value>,
}

impl Settings {
    /// Overlay `project` onto `self` (global). Each `Some` project field wins.
    ///
    /// The schema is flat, so each field merges with `or`.
    fn overlaid_with(self, project: Settings) -> Settings {
        Settings {
            default_model: project.default_model.or(self.default_model),
            default_api: project.default_api.or(self.default_api),
            default_thinking_level: project
                .default_thinking_level
                .or(self.default_thinking_level),
            temperature: project.temperature.or(self.temperature),
            max_tokens: project.max_tokens.or(self.max_tokens),
            session_dir: project.session_dir.or(self.session_dir),
            system_prompt: project.system_prompt.or(self.system_prompt),
            append_system_prompt: project.append_system_prompt.or(self.append_system_prompt),
            enable_skill_commands: project.enable_skill_commands.or(self.enable_skill_commands),
            branch_brief: project.branch_brief.or(self.branch_brief),
            subagent_join_mode: project.subagent_join_mode.or(self.subagent_join_mode),
            subagent_group_timeout_secs: project
                .subagent_group_timeout_secs
                .or(self.subagent_group_timeout_secs),
            job_timeout_seconds: project.job_timeout_seconds.or(self.job_timeout_seconds),
            check_for_updates: match (self.check_for_updates, project.check_for_updates) {
                (Some(false), _) => Some(false),
                (global, project) => project.or(global),
            },
            // Array field: project replaces the global list instead of merging.
            enabled_models: project.enabled_models.or(self.enabled_models),
            theme: project.theme.or(self.theme),
            code_mode: project.code_mode.or(self.code_mode),
            // Each value is an object here: see `only_object_limits`.
            code_mode_limits: match (self.code_mode_limits, project.code_mode_limits) {
                (Some(Value::Object(mut global)), Some(Value::Object(project))) => {
                    // The value 0 for the size of the MCP declarations gives
                    // a script no MCP tool. The project file cannot give
                    // these tools back, as with `codeModeTools`: a 0 of the
                    // global file stays. Only a valid 0 stays: `0.0` is
                    // an error of the limits, and it must not replace a
                    // valid value of the project file.
                    let off = global
                        .get(MCP_API_KEY)
                        .filter(|size| size.as_u64() == Some(0))
                        .cloned();
                    global.extend(project);
                    if let Some(off) = off {
                        global.insert(MCP_API_KEY.to_owned(), off);
                    }
                    Some(Value::Object(global))
                }
                (global, project) => project.or(global),
            },
            // The selection reads the value of each file before this merge:
            // see `SettingsManager::script_selector`.
            code_mode_tools: project.code_mode_tools.or(self.code_mode_tools),
        }
    }
}

/// Loads and merges global + project settings. Loading never fails the run:
/// missing files are empty; parse errors are collected (see [`Self::errors`]).
pub struct SettingsManager {
    settings: Settings,
    pub(crate) provider_profile: Option<serde_json::Value>,
    /// The validated value of `codeModeLimits`.
    code_mode_limits: Limits,
    /// The validated values of `codeModeTools` of the two files.
    script_selector: ScriptSelector,
    errors: Vec<String>,
}

impl SettingsManager {
    /// Load from the standard global + project paths for `cwd`.
    pub fn load(cwd: &Path) -> Self {
        let project = super::paths::project_settings_path(cwd);
        match super::paths::user_config_dir() {
            Some(dir) => Self::from_files(&dir.join("settings.json"), &project),
            None => Self::read(&super::paths::global_settings_path(), &project, false),
        }
    }

    pub fn from_files(global: &Path, project: &Path) -> Self {
        Self::read(global, project, true)
    }

    fn read(global_path: &Path, project_path: &Path, trusted_global: bool) -> Self {
        #[derive(Default, Deserialize)]
        struct GlobalSettings {
            #[serde(flatten)]
            settings: Settings,
            // Distinguish a missing field from explicit null (an invalid profile).
            #[serde(rename = "providerProfile", default, deserialize_with = "present")]
            profile: Option<serde_json::Value>,
        }
        fn present<'de, D: serde::Deserializer<'de>>(
            d: D,
        ) -> Result<Option<serde_json::Value>, D::Error> {
            serde_json::Value::deserialize(d).map(Some)
        }
        let mut errors = Vec::new();
        let (mut global, provider_profile) = if trusted_global {
            let global: GlobalSettings = read_settings(global_path, &mut errors);
            (global.settings, global.profile)
        } else {
            (read_settings(global_path, &mut errors), None)
        };
        only_object_limits(&mut global, global_path, &mut errors);
        let mut project: Settings = read_settings(project_path, &mut errors);
        only_object_limits(&mut project, project_path, &mut errors);
        // Each file only removes tools, so the selection reads the two
        // values before the merge.
        let (script_selector, tool_errors) = ScriptSelector::from_settings(
            [
                (global_path, &global.code_mode_tools),
                (project_path, &project.code_mode_tools),
            ]
            .into_iter()
            .filter_map(|(path, value)| Some((path.display(), value.as_ref()?))),
        );
        errors.extend(tool_errors);
        let settings = global.overlaid_with(project);
        let (code_mode_limits, limit_errors) = match &settings.code_mode_limits {
            Some(Value::Object(limits)) => Limits::from_settings(limits),
            _ => (Limits::default(), Vec::new()),
        };
        errors.extend(limit_errors);
        Self {
            settings,
            provider_profile,
            code_mode_limits,
            script_selector,
            errors,
        }
    }

    /// The limits of one code mode script, from `codeModeLimits`. A key that
    /// is absent or not valid has its default. Each key that is not valid
    /// has one text in [`Self::errors`].
    pub fn code_mode_limits(&self) -> Limits {
        self.code_mode_limits
    }

    /// The tools that a code mode script can call, from `codeModeTools` of
    /// the two files. A value that is not valid removes no tool, and it has
    /// one text in [`Self::errors`].
    pub fn script_selector(&self) -> &ScriptSelector {
        &self.script_selector
    }

    /// The merged settings.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Non-fatal load/parse errors, for warning the user.
    pub fn errors(&self) -> &[String] {
        &self.errors
    }
}

/// Merge one `key: value` string entry into the global settings file at `path`.
///
/// Existing keys stay intact, including unknown keys that [`Settings`] does not
/// model. Shared by the `persist_default_*` helpers.
///
/// The merge edits the raw JSON object so unknown keys stay intact and unset
/// fields are not written as `null`. If the file is not a JSON object, return
/// an error and leave the file untouched.
fn persist_setting(path: &Path, key: &str, value: &str) -> std::io::Result<()> {
    use serde_json::{Map, Value};

    let mut obj: Map<String, Value> = match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Map::new(),
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{}: settings root is not a JSON object", path.display()),
                ))
            }
            Err(e) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{}: {e}", path.display()),
                ))
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(e),
    };

    obj.insert(key.to_string(), Value::String(value.to_string()));

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text =
        serde_json::to_string_pretty(&Value::Object(obj)).map_err(std::io::Error::other)?;
    text.push('\n');
    std::fs::write(path, text)
}

/// Persist `defaultModel` into the global settings file so an explicit model
/// switch survives restarts. See [`persist_setting`] for merge behavior.
pub fn persist_default_model(path: &Path, model_id: &str) -> std::io::Result<()> {
    persist_setting(path, "defaultModel", model_id)
}

/// Persist `defaultThinkingLevel` (`off`/`minimal`/`low`/`medium`/`high`/`xhigh`)
/// into the global settings file, so an explicit reasoning-level change survives
/// restarts — the thinking-level counterpart of [`persist_default_model`].
pub fn persist_default_thinking_level(path: &Path, level: &str) -> std::io::Result<()> {
    persist_setting(path, "defaultThinkingLevel", level)
}

/// Remove a value of `codeModeLimits` that is not an object from the settings
/// of the file `path`, and record an error. This check is before the merge
/// of the two files. Without it, a wrong value in one file replaces the
/// limits of the other file, or the other file hides it.
fn only_object_limits(settings: &mut Settings, path: &Path, errors: &mut Vec<String>) {
    let wrong = settings
        .code_mode_limits
        .take_if(|value| !value.is_object());
    if let Some(other) = wrong {
        errors.push(format!(
            "{}: {LIMITS_KEY}: the value must be an object, but it is {other}. \
             This file sets no limit.",
            path.display()
        ));
    }
}

/// Read one settings file. Missing → empty defaults; malformed → empty defaults
/// plus a recorded error.
fn read_settings<T: serde::de::DeserializeOwned + Default>(
    path: &Path,
    errors: &mut Vec<String>,
) -> T {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(settings) => settings,
            Err(e) => {
                errors.push(format!("{}: {e}", path.display()));
                T::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => T::default(),
        Err(e) => {
            errors.push(format!("{}: {e}", path.display()));
            T::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(dir: &Path, name: &str, json: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(json.as_bytes()).unwrap();
        path
    }

    #[test]
    fn provider_profile_only_comes_from_the_user_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let global = write(
            dir.path(),
            "g.json",
            r#"{"providerProfile":{"model":"user"}}"#,
        );
        let project = write(
            dir.path(),
            "p.json",
            r#"{"providerProfile":{"model":"project"}}"#,
        );
        let mgr = SettingsManager::from_files(&global, &project);
        assert_eq!(mgr.provider_profile.unwrap()["model"], "user");
        assert!(SettingsManager::read(&global, &project, false)
            .provider_profile
            .is_none());
        assert!(
            SettingsManager::from_files(&dir.path().join("absent"), &project)
                .provider_profile
                .is_none()
        );
    }

    #[test]
    fn code_mode_is_off_by_default_and_the_project_value_wins() {
        let dir = tempfile::tempdir().unwrap();
        let empty = write(dir.path(), "empty.json", "{}");
        let on = write(dir.path(), "on.json", r#"{ "codeMode": true }"#);
        let off = write(dir.path(), "off.json", r#"{ "codeMode": false }"#);
        let code_mode = |global, project| {
            let mgr = SettingsManager::from_files(global, project);
            assert!(mgr.errors().is_empty());
            mgr.settings().code_mode
        };
        assert_eq!(code_mode(&empty, &empty), None);
        assert_eq!(code_mode(&on, &empty), Some(true));
        assert_eq!(code_mode(&on, &off), Some(false));
        assert_eq!(code_mode(&off, &on), Some(true));
    }

    #[test]
    fn each_file_removes_tools_from_scripts_and_no_file_gives_one_back() {
        let dir = tempfile::tempdir().unwrap();
        let empty = write(dir.path(), "empty.json", "{}");
        let global = write(
            dir.path(),
            "global.json",
            r#"{ "codeModeTools": { "exclude": ["write", "github.*"] } }"#,
        );
        let project = write(
            dir.path(),
            "project.json",
            r#"{ "codeModeTools": { "exclude": ["edit"] } }"#,
        );
        let mgr = SettingsManager::from_files(&empty, &empty);
        assert!(mgr.script_selector().native("write"));
        // The project file does not replace the list of the global file.
        let mgr = SettingsManager::from_files(&global, &project);
        assert!(mgr.errors().is_empty(), "{:?}", mgr.errors());
        let selector = mgr.script_selector();
        assert!(!selector.native("write"));
        assert!(!selector.native("edit"));
        assert!(selector.native("read"));
        assert!(!selector.remote("github", "create_issue"));
        assert!(selector.remote("docs", "search"));
        // A value that is not valid removes no tool, and it is an error.
        let wrong = write(
            dir.path(),
            "wrong.json",
            r#"{ "codeModeTools": ["write"] }"#,
        );
        let mgr = SettingsManager::from_files(&wrong, &project);
        assert!(mgr.script_selector().native("write"));
        assert!(!mgr.script_selector().native("edit"));
        // The error names the file with the wrong value.
        assert_eq!(
            mgr.errors(),
            [format!(
                "{}: codeModeTools: the value must be an object, but it is [\"write\"]. \
                 This value removes no tool.",
                wrong.display()
            )]
        );
    }

    // The value 0 of `mcpApiKb` gives a script no MCP tool. A project file
    // cannot give these tools back. Each other value merges by key.
    #[test]
    fn a_global_zero_for_the_mcp_declarations_stays_zero() {
        let dir = tempfile::tempdir().unwrap();
        let limits = |global: &str, project: &str| {
            let global = write(dir.path(), "global.json", global);
            let project = write(dir.path(), "project.json", project);
            let mgr = SettingsManager::from_files(&global, &project);
            assert!(mgr.errors().is_empty(), "{:?}", mgr.errors());
            mgr.code_mode_limits()
        };
        let off = r#"{ "codeModeLimits": { "mcpApiKb": 0, "outputKb": 8 } }"#;
        let small = r#"{ "codeModeLimits": { "mcpApiKb": 4 } }"#;
        let large = r#"{ "codeModeLimits": { "mcpApiKb": 64, "outputKb": 16 } }"#;

        let merged = limits(off, large);
        assert_eq!(merged.mcp_api_bytes, 0);
        assert_eq!(merged.output_bytes, 16 * 1024);
        assert_eq!(limits(small, large).mcp_api_bytes, 64 * 1024);
        assert_eq!(limits(large, small).mcp_api_bytes, 4 * 1024);
        assert_eq!(limits(large, off).mcp_api_bytes, 0);
        assert_eq!(limits(off, "{}").mcp_api_bytes, 0);
        // `0.0` is not a valid 0, so the value of the project file applies.
        let not_valid = r#"{ "codeModeLimits": { "mcpApiKb": 0.0 } }"#;
        assert_eq!(limits(not_valid, large).mcp_api_bytes, 64 * 1024);
    }

    #[test]
    fn code_mode_limits_merge_by_key_and_each_bad_value_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let empty = write(dir.path(), "empty.json", "{}");
        let global = write(
            dir.path(),
            "global.json",
            r#"{ "codeModeLimits": { "timeoutSeconds": 120, "maxToolCalls": 50 } }"#,
        );
        let project = write(
            dir.path(),
            "project.json",
            r#"{ "codeModeLimits": { "maxToolCalls": 10, "outputKb": 8 } }"#,
        );
        let defaults = Limits::default();

        let mgr = SettingsManager::from_files(&empty, &empty);
        assert!(mgr.errors().is_empty());
        assert_eq!(mgr.code_mode_limits(), defaults);

        // A key of the project file replaces that key of the global file.
        // Each other key of the global file stays.
        let mgr = SettingsManager::from_files(&global, &project);
        assert!(mgr.errors().is_empty(), "{:?}", mgr.errors());
        assert_eq!(
            mgr.code_mode_limits(),
            Limits {
                timeout: std::time::Duration::from_secs(120),
                max_tool_calls: 10,
                output_bytes: 8 * 1024,
                ..defaults
            }
        );

        // A value that is not valid keeps its default. The other keys and
        // the other settings of the file apply.
        let bad = write(
            dir.path(),
            "bad.json",
            r#"{ "codeMode": true, "codeModeLimits": { "timeoutSeconds": 0, "memoryMb": 32, "calls": 5 } }"#,
        );
        let mgr = SettingsManager::from_files(&empty, &bad);
        assert_eq!(mgr.settings().code_mode, Some(true));
        assert_eq!(
            mgr.code_mode_limits(),
            Limits {
                memory_bytes: 32 * 1024 * 1024,
                ..defaults
            }
        );
        assert_eq!(
            mgr.errors(),
            [
                "codeModeLimits.timeoutSeconds: the value must be a whole number from 1 to \
                 3600, but it is 0. The default value applies.",
                "codeModeLimits.calls: this key is not known. The keys are: timeoutSeconds, \
                 memoryMb, maxToolCalls, parallelCalls, outputKb, outputLines, mcpApiKb.",
            ]
        );

        // A value that is not an object is an error of its file. Each
        // other setting of that file applies, and the limits of the other
        // file apply.
        let number = write(
            dir.path(),
            "number.json",
            r#"{ "codeMode": true, "codeModeLimits": 30 }"#,
        );
        let wrong = |path: &Path| {
            [format!(
                "{}: codeModeLimits: the value must be an object, but it is 30. \
                 This file sets no limit.",
                path.display()
            )]
        };
        let of_global = Limits {
            timeout: std::time::Duration::from_secs(120),
            max_tool_calls: 50,
            ..defaults
        };
        let mgr = SettingsManager::from_files(&global, &number);
        assert_eq!(mgr.settings().code_mode, Some(true));
        assert_eq!(mgr.code_mode_limits(), of_global);
        assert_eq!(mgr.errors(), wrong(&number));
        // The wrong value in the global file: the project file does not
        // hide the error.
        let mgr = SettingsManager::from_files(&number, &global);
        assert_eq!(mgr.settings().code_mode, Some(true));
        assert_eq!(mgr.code_mode_limits(), of_global);
        assert_eq!(mgr.errors(), wrong(&number));
        let mgr = SettingsManager::from_files(&number, &empty);
        assert_eq!(mgr.code_mode_limits(), defaults);
        assert_eq!(mgr.errors(), wrong(&number));
    }

    #[test]
    fn project_overrides_global_field_wise() {
        let dir = tempfile::tempdir().unwrap();
        let global = write(
            dir.path(),
            "global.json",
            r#"{ "defaultModel": "qwen3", "temperature": 0.2, "daemonUrl": "http://127.0.0.1:1234" }"#,
        );
        let project = write(
            dir.path(),
            "project.json",
            r#"{ "defaultModel": "claude-opus-4-8", "maxTokens": 4096 }"#,
        );

        let mgr = SettingsManager::from_files(&global, &project);
        assert!(mgr.errors().is_empty());
        let s = mgr.settings();
        // project wins
        assert_eq!(s.default_model.as_deref(), Some("claude-opus-4-8"));
        assert_eq!(s.max_tokens, Some(4096));
        // global retained where project is silent
        assert_eq!(s.temperature, Some(0.2));
    }

    #[test]
    fn platform_legacy_expertise_is_ignored_and_preserved_on_write() {
        let dir = tempfile::tempdir().unwrap();
        let global = write(
            dir.path(),
            "g.json",
            r#"{ "expertise": "beginner", "temperature": 0.5 }"#,
        );
        let project = write(
            dir.path(),
            "p.json",
            r#"{ "expertise": "expert", "maxTokens": 4096 }"#,
        );
        persist_default_model(&global, "qwen3").unwrap();

        let mgr = SettingsManager::from_files(&global, &project);
        assert!(mgr.errors().is_empty());
        assert_eq!(mgr.settings().default_model.as_deref(), Some("qwen3"));
        assert_eq!(mgr.settings().temperature, Some(0.5));
        assert_eq!(mgr.settings().max_tokens, Some(4096));
        assert!(serde_json::to_value(mgr.settings())
            .unwrap()
            .get("expertise")
            .is_none());
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&global).unwrap()).unwrap();
        assert_eq!(raw["expertise"], "beginner");
    }

    #[test]
    fn branch_brief_project_overrides_global() {
        let global = Settings {
            branch_brief: Some(true),
            ..Default::default()
        };
        let project = Settings {
            branch_brief: Some(false),
            ..Default::default()
        };
        assert_eq!(global.overlaid_with(project).branch_brief, Some(false));
        let global = Settings {
            branch_brief: Some(false),
            ..Default::default()
        };
        assert_eq!(
            global.overlaid_with(Settings::default()).branch_brief,
            Some(false)
        );
    }

    #[test]
    fn enabled_models_array_replaces_not_concats() {
        let dir = tempfile::tempdir().unwrap();
        let global = write(
            dir.path(),
            "g.json",
            r#"{ "enabledModels": ["anthropic/*", "openai/gpt-5.5"] }"#,
        );
        let project = write(dir.path(), "p.json", r#"{ "enabledModels": ["*sonnet*"] }"#);

        // Project's list wins wholesale (replace, not concat).
        let mgr = SettingsManager::from_files(&global, &project);
        assert!(mgr.errors().is_empty());
        assert_eq!(
            mgr.settings().enabled_models.as_deref(),
            Some(&["*sonnet*".to_string()][..])
        );

        // Global's list is retained when the project file is silent.
        let mgr = SettingsManager::from_files(&global, &dir.path().join("absent.json"));
        assert_eq!(
            mgr.settings().enabled_models.as_deref(),
            Some(&["anthropic/*".to_string(), "openai/gpt-5.5".to_string()][..])
        );
    }

    #[test]
    fn branch_brief_accepts_current_and_legacy_opt_out() {
        for json in [r#"{"branchBrief": false}"#, r#"{"ledgerGoal": false}"#] {
            let s: Settings = serde_json::from_str(json).unwrap();
            assert_eq!(s.branch_brief, Some(false));
        }
    }

    #[test]
    fn missing_files_are_empty_no_errors() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SettingsManager::from_files(
            &dir.path().join("nope-global.json"),
            &dir.path().join("nope-project.json"),
        );
        assert_eq!(mgr.settings(), &Settings::default());
        assert!(mgr.errors().is_empty());
    }

    #[test]
    fn malformed_file_records_error_and_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let global = write(dir.path(), "g.json", "{ not json ");
        let mgr = SettingsManager::from_files(&global, &dir.path().join("absent.json"));
        assert_eq!(mgr.settings(), &Settings::default());
        assert_eq!(mgr.errors().len(), 1);
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let global = write(
            dir.path(),
            "g.json",
            r#"{ "defaultModel": "m", "defaultProvider": "anthropic", "themes": {} }"#,
        );
        let mgr = SettingsManager::from_files(&global, &dir.path().join("absent.json"));
        assert!(mgr.errors().is_empty());
        assert_eq!(mgr.settings().default_model.as_deref(), Some("m"));
    }

    #[test]
    fn persist_default_model_creates_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        // A nested, not-yet-existing path: parent dirs are created.
        let path = dir.path().join("nested/settings.json");
        persist_default_model(&path, "qwen3").unwrap();

        let mgr = SettingsManager::from_files(&path, &dir.path().join("absent.json"));
        assert!(mgr.errors().is_empty());
        assert_eq!(mgr.settings().default_model.as_deref(), Some("qwen3"));
    }

    #[test]
    fn persist_default_model_preserves_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            "settings.json",
            r#"{ "temperature": 0.5, "themes": { "x": 1 } }"#,
        );
        persist_default_model(&path, "claude-opus-4-8").unwrap();

        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["defaultModel"], "claude-opus-4-8");
        // Existing modeled + unknown keys survive the merge.
        assert_eq!(v["temperature"], 0.5);
        assert_eq!(v["themes"]["x"], 1);
    }

    #[test]
    fn persist_default_model_overwrites_existing_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "settings.json", r#"{ "defaultModel": "old" }"#);
        persist_default_model(&path, "new").unwrap();
        let mgr = SettingsManager::from_files(&path, &dir.path().join("absent.json"));
        assert_eq!(mgr.settings().default_model.as_deref(), Some("new"));
    }

    #[test]
    fn persist_default_model_refuses_to_clobber_malformed() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "settings.json", "{ not json ");
        assert!(persist_default_model(&path, "m").is_err());
        // The user's (broken) file is left exactly as it was.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json ");
    }

    #[test]
    fn persist_default_thinking_level_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        persist_default_thinking_level(&path, "high").unwrap();
        let mgr = SettingsManager::from_files(&path, &dir.path().join("absent.json"));
        assert!(mgr.errors().is_empty());
        assert_eq!(
            mgr.settings().default_thinking_level.as_deref(),
            Some("high")
        );
    }

    #[test]
    fn persist_helpers_do_not_clobber_each_other() {
        // Writing the model default then the thinking default leaves both set —
        // each merges into the same file rather than replacing it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        persist_default_model(&path, "qwen3").unwrap();
        persist_default_thinking_level(&path, "low").unwrap();
        let mgr = SettingsManager::from_files(&path, &dir.path().join("absent.json"));
        assert_eq!(mgr.settings().default_model.as_deref(), Some("qwen3"));
        assert_eq!(
            mgr.settings().default_thinking_level.as_deref(),
            Some("low")
        );
    }

    #[test]
    fn theme_setting_merges_project_over_global() {
        let dir = tempfile::tempdir().unwrap();
        let global = write(dir.path(), "g.json", r#"{ "theme": "light" }"#);
        let project = write(dir.path(), "p.json", r#"{ "theme": "ansi" }"#);
        let mgr = SettingsManager::from_files(&global, &project);
        assert!(mgr.errors().is_empty());
        assert_eq!(mgr.settings().theme.as_deref(), Some("ansi"));

        let global_only = SettingsManager::from_files(&global, &dir.path().join("absent.json"));
        assert_eq!(global_only.settings().theme.as_deref(), Some("light"));
    }
}
