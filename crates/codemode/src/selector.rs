//! The selection of the tools that a script can call: the script API.
//!
//! The script API of a run is a part of the tool list of that run. A tool
//! that the run does not have is never in the script API. Thus the tool
//! selection of the process, and the read-only view of plan mode, also
//! remove a tool from scripts.
//!
//! A selected tool gets no permission from the selection. Each call of a
//! script is a nested call of the run, with its own authorization.

use std::fmt;
use std::sync::Arc;

use sawyer_runtime_interfaces::Tool;
use sawyer_tools::native_tool::SelectedTool;
use sawyer_tools::{AgentTool, ToolExecutionMode};
use serde_json::Value;

use crate::engine::{ServerSpec, ToolSpec};
use crate::tool::EXEC;

/// The native tools that a script can call by default.
///
/// The first four tools only read. `edit` and `write` change a file: a
/// nested call of one of them runs alone, as a direct call does.
///
/// These tools are never in the list: `exec` (a script starts no
/// script), `bash` (a script has no shell), `ask_user`, and the tools for
/// sub-agents.
pub const SCRIPT_TOOL_NAMES: [&str; 6] = ["read", "grep", "find", "ls", "edit", "write"];

/// The default selection of the native tools that a script can call: the
/// names in [`SCRIPT_TOOL_NAMES`].
pub fn default_script_tool(name: &str) -> bool {
    SCRIPT_TOOL_NAMES.contains(&name)
}

/// The key of the selection in a settings file. Its value is an object: see
/// [`ScriptSelector::from_settings`].
pub const TOOLS_KEY: &str = "codeModeTools";

/// The key of the list of the tools that a settings file removes.
const EXCLUDE: &str = "exclude";

/// Selects the tools of a run that a script can call.
///
/// A native tool is in the script API if its name is in
/// [`SCRIPT_TOOL_NAMES`]. A tool of a configured MCP server is in the
/// script API. A tool with no server name is not: for example, a tool of a
/// launch endpoint of the host. A settings file can remove tools, and it
/// can add none.
#[derive(Clone)]
pub struct ScriptSelector {
    /// The native tools, by name.
    native: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// The entries of `exclude` in the settings files.
    exclude: Vec<String>,
}

impl Default for ScriptSelector {
    fn default() -> Self {
        Self::of_native(default_script_tool)
    }
}

impl fmt::Debug for ScriptSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptSelector")
            .field("exclude", &self.exclude)
            .finish_non_exhaustive()
    }
}

/// The tools of a run that a script can call.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Selected {
    /// The native tools, in the order of the run.
    pub tools: Vec<ToolSpec>,
    /// The names of the native tools that run alone.
    pub alone: Vec<String>,
    /// The MCP servers, in the order of their first tool in the run. Each
    /// server is in the list one time.
    pub servers: Vec<ServerSpec>,
}

impl ScriptSelector {
    /// A selector with a different rule for the native tools: `native`
    /// gives true for the name of each native tool of the script API. The
    /// rule for the tools of the MCP servers does not change.
    ///
    /// The caller is responsible for the selection. A tool with an effect
    /// that is not known to plan mode must not be in it.
    pub fn of_native(native: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        Self {
            native: Arc::new(native),
            exclude: Vec::new(),
        }
    }

    /// The default selector without the tools that the settings files
    /// remove, and one error text for each value that does not apply.
    ///
    /// `files` has the value of [`TOOLS_KEY`] of each settings file that
    /// has the key, with the name of the file: each error text starts with
    /// that name. The value is an object with one key, `exclude`: a list
    /// of entries. An entry has one of these forms:
    ///
    /// | Entry | The script API loses |
    /// |---|---|
    /// | `write` | The tool with this name: a native tool, or a tool of a server |
    /// | `github.*` | Each tool of the MCP server `github` |
    /// | `github.create_issue` | The tool `create_issue` of the MCP server `github` |
    ///
    /// A settings file only removes tools. The selector removes each tool
    /// that one file or more excludes, so a project file cannot give back a
    /// tool that the global file removes. An entry that matches no tool
    /// removes nothing, and it gives no error: the tools of the servers are
    /// not known when the settings load.
    pub fn from_settings<'a, S: fmt::Display>(
        files: impl IntoIterator<Item = (S, &'a Value)>,
    ) -> (Self, Vec<String>) {
        let mut selector = Self::default();
        let mut errors = Vec::new();
        for (source, file) in files {
            let Some(object) = file.as_object() else {
                errors.push(format!(
                    "{source}: {TOOLS_KEY}: the value must be an object, but it is {file}. \
                     This value removes no tool."
                ));
                continue;
            };
            for name in object.keys().filter(|name| *name != EXCLUDE) {
                errors.push(format!(
                    "{source}: {TOOLS_KEY}.{name}: this key is not known. The key is: {EXCLUDE}."
                ));
            }
            let Some(list) = object.get(EXCLUDE) else {
                continue;
            };
            let Some(entries) = list.as_array() else {
                errors.push(format!(
                    "{source}: {TOOLS_KEY}.{EXCLUDE}: the value must be a list of names, but it \
                     is {list}. This value removes no tool."
                ));
                continue;
            };
            for entry in entries {
                match entry.as_str().map(str::trim) {
                    Some(text) if !text.is_empty() => {
                        if !selector.exclude.iter().any(|known| known == text) {
                            selector.exclude.push(text.to_owned());
                        }
                    }
                    _ => errors.push(format!(
                        "{source}: {TOOLS_KEY}.{EXCLUDE}: each entry must be a name, but one \
                         entry is {entry}. This entry removes no tool."
                    )),
                }
            }
        }
        (selector, errors)
    }

    /// A settings file removes the tool with this name.
    fn excluded(&self, name: &str) -> bool {
        self.exclude.iter().any(|entry| entry == name)
    }

    /// The native tool with this name is in the script API.
    pub fn native(&self, name: &str) -> bool {
        name != EXEC && (self.native)(name) && !self.excluded(name)
    }

    /// The tool `tool` of the configured MCP server `server` is in the
    /// script API.
    pub fn remote(&self, server: &str, tool: &str) -> bool {
        // An entry is the name of the server, a period, and the name of
        // the tool or `*`. A name can have a period, so the test compares
        // the parts and does not split the entry.
        let of_server = |entry: &str| {
            entry
                .strip_prefix(server)
                .and_then(|rest| rest.strip_prefix('.'))
                .is_some_and(|rest| rest == "*" || rest == tool)
        };
        !self.excluded(tool) && !self.exclude.iter().any(|entry| of_server(entry))
    }

    /// The script API of a run with the tools `view`.
    pub(crate) fn select(&self, view: &[SelectedTool]) -> Selected {
        let mut selected = Selected::default();
        for tool in view {
            match tool {
                SelectedTool::Native(tool) if self.native(tool.name()) => {
                    selected.add_native(tool.as_ref());
                }
                SelectedTool::Native(_) => {}
                SelectedTool::Bound(tool) => {
                    // A tool with no server is not a tool of a configured
                    // MCP server.
                    let Some(server) = tool.server() else {
                        continue;
                    };
                    if !self.remote(server, tool.name()) {
                        continue;
                    }
                    let definition = tool.definition();
                    let spec = ToolSpec {
                        name: definition.name,
                        description: definition.description,
                        parameters: definition.parameters,
                    };
                    match selected
                        .servers
                        .iter_mut()
                        .find(|known| known.name == server)
                    {
                        Some(known) => known.tools.push(spec),
                        None => selected.servers.push(ServerSpec {
                            name: server.to_owned(),
                            tools: vec![spec],
                        }),
                    }
                }
            }
        }
        selected
    }
}

impl Selected {
    /// Add a native tool to the script API.
    pub(crate) fn add_native(&mut self, tool: &dyn AgentTool) {
        if tool.execution_mode() == Some(ToolExecutionMode::Sequential) {
            self.alone.push(tool.name().to_owned());
        }
        self.tools.push(ToolSpec {
            name: tool.name().to_owned(),
            description: tool.description().to_owned(),
            parameters: tool.parameters(),
        });
    }

    /// No tool is in the script API.
    pub(crate) fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.servers.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The selector of settings files with the names `0.json`, `1.json`, …
    fn from(files: &[Value]) -> (ScriptSelector, Vec<String>) {
        let named = files.iter().enumerate();
        ScriptSelector::from_settings(named.map(|(index, file)| (format!("{index}.json"), file)))
    }

    #[test]
    fn the_default_selection_has_the_six_native_tools_and_each_tool_of_a_server() {
        let selector = ScriptSelector::default();
        for name in SCRIPT_TOOL_NAMES {
            assert!(selector.native(name), "{name}");
        }
        for name in [EXEC, "bash", "ask_user", "agent", "Agent", "mcp_call"] {
            assert!(!selector.native(name), "{name}");
        }
        assert!(selector.remote("github", "create_issue"));
    }

    #[test]
    fn a_selector_for_other_native_tools_never_has_exec() {
        let selector = ScriptSelector::of_native(|_| true);
        assert!(selector.native("bash"));
        assert!(!selector.native(EXEC));
    }

    #[test]
    fn an_entry_removes_a_tool_a_server_or_one_tool_of_a_server() {
        let (selector, errors) = from(&[json!({
            "exclude": ["write", "github.*", "docs.delete", " grep ", "search"]
        })]);
        assert_eq!(errors, Vec::<String>::new());
        assert!(!selector.native("write"));
        assert!(!selector.native("grep"));
        assert!(selector.native("edit"));
        assert!(!selector.remote("github", "create_issue"));
        assert!(!selector.remote("docs", "delete"));
        assert!(selector.remote("docs", "read"));
        // The name of a tool with no server name removes that tool of each
        // server.
        assert!(!selector.remote("docs", "search"));
        // A name is the full name: no entry removes a part of a name.
        assert!(selector.remote("github2", "create_issue"));
        assert!(selector.remote("doc", "s.delete"));
    }

    #[test]
    fn a_name_with_a_period_is_one_name() {
        let (selector, _) = from(&[json!({ "exclude": ["my.server.*", "a.b.c"] })]);
        assert!(!selector.remote("my.server", "tool"));
        assert!(selector.remote("my", "server"));
        // The entry `a.b.c` is the tool `b.c` of the server `a`, and the
        // tool `c` of the server `a.b`.
        assert!(!selector.remote("a", "b.c"));
        assert!(!selector.remote("a.b", "c"));
    }

    #[test]
    fn each_file_only_removes_tools() {
        let (selector, errors) = from(&[
            json!({ "exclude": ["write"] }),
            json!({ "exclude": ["edit", "write"] }),
        ]);
        assert_eq!(errors, Vec::<String>::new());
        assert!(!selector.native("write"));
        assert!(!selector.native("edit"));
        assert!(selector.native("read"));
        // A file with no entry gives nothing back.
        let (selector, _) = from(&[json!({ "exclude": ["write"] }), json!({ "exclude": [] })]);
        assert!(!selector.native("write"));
    }

    #[test]
    fn a_value_that_is_not_valid_removes_no_tool_and_gives_an_error() {
        let (selector, errors) = from(&[
            json!(["write"]),
            json!({ "exclude": "write" }),
            json!({ "exclude": ["edit", 7, ""], "include": ["bash"] }),
        ]);
        assert!(selector.native("write"));
        assert!(!selector.native("edit"));
        assert!(!selector.native("bash"));
        assert_eq!(
            errors,
            [
                "0.json: codeModeTools: the value must be an object, but it is [\"write\"]. \
                 This value removes no tool.",
                "1.json: codeModeTools.exclude: the value must be a list of names, but it is \
                 \"write\". This value removes no tool.",
                "2.json: codeModeTools.include: this key is not known. The key is: exclude.",
                "2.json: codeModeTools.exclude: each entry must be a name, but one entry is 7. \
                 This entry removes no tool.",
                "2.json: codeModeTools.exclude: each entry must be a name, but one entry is \
                 \"\". This entry removes no tool.",
            ]
        );
    }
}
