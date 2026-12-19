//! `sawyer-codemode` provides code mode: the `exec` tool.
//!
//! In code mode, the model writes a short script that calls Sawyer tools as
//! async functions. The script runs in an embedded sandbox in the Sawyer
//! process. Only the script result goes back into the model context.
//!
//! - [`ExecTool`] is the [`sawyer_tools::AgentTool`] that the model calls.
//! - [`ScriptEngine`] is the interface to the sandbox. [`QuickJsEngine`] is
//!   the first engine. It runs JavaScript.
//! - [`typescript_declarations`] renders the script API from the JSON Schema
//!   of each tool.
//!
//! Scripts can call the native tools in [`SCRIPT_TOOL_NAMES`], and the
//! tools of the configured MCP servers. See [`ScriptSelector`] for the
//! selection rules. A native tool is a function of the global `tools`
//! object. A tool of a server is a function of the global `mcp` object.
//!
//! Each tool call of a script is a nested call of the `exec` call. The
//! runtime sends it through the authorization of the run, a committed grant,
//! dispatch, and a committed receipt. See
//! [`sawyer_runtime_interfaces::NestedCalls`].

//!
//! A script that fails gets a report of its calls from the list of the run.
//! An output above the output limits goes to a file: see [`Options`] and
//! [`prune_output_files`]. A settings file can set each limit: see
//! [`Limits::from_settings`].

mod declarations;
mod engine;
/// Parts for the trace tests of a crate that runs scripts.
#[cfg(feature = "test-support")]
pub mod fixtures;
mod output_file;
mod quickjs;
mod selector;
mod settings;
mod tool;

pub use declarations::{mcp_declarations, typescript_declarations};
pub use engine::{
    DecisionWait, Failure, Limits, ScriptApi, ScriptCall, ScriptClock, ScriptEngine, ScriptError,
    ScriptHost, ScriptOutput, ScriptRun, ServerDeclarations, ServerSpec, ToolRun, ToolSpec,
};
pub use output_file::{prune_output_files, Options, KEEP_DAYS, KEEP_NOTICE_DAYS};
pub use quickjs::QuickJsEngine;
pub use selector::{default_script_tool, ScriptSelector, SCRIPT_TOOL_NAMES, TOOLS_KEY};
pub use settings::{LIMITS_KEY, MAX_SCRIPT_CALLS, MCP_API_KEY};
pub use tool::{ExecTool, EXEC, STORED_SCRIPT_NAME};

#[cfg(test)]
mod tests;
