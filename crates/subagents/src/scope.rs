//! [`scoped_child_tools`] turns a sub-agent's resolved tool-name list into
//! [`AgentTool`] instances that share the parent [`ExecutionEnv`].
//!
//! Three rules apply here:
//! 1. Drop `disallowed_tools`.
//! 2. Drop the three sub-agent tools so children cannot spawn recursively.
//! 3. Use [`ReadOnlyBashTool`] when the parent restricts Bash or the child has no file writers.

use std::sync::Arc;

use sawyer_tools::native_tool::{RemoteTool, SelectedTool};
use sawyer_tools::ExecutionEnv;
use sawyer_tools::ReadOnlyBashTool;
use std::collections::HashMap;

use crate::tool_names::ALL as SUBAGENT_TOOL_NAMES;

/// Whether a tool set is read-only (no file-writing built-ins).
pub fn is_read_only(tool_names: &[String]) -> bool {
    !tool_names.iter().any(|n| n == "write" || n == "edit")
}

/// Build the child's tools from `tool_names`, capping to `parent_allowed` when
/// set, removing `disallowed`, removing the sub-agent tool names, and
/// substituting `ReadOnlyBash` for `bash` when the set is read-only. Unknown
/// names are skipped with a warning.
pub(crate) fn scoped_child_tools(
    tool_names: &[String],
    disallowed: &[String],
    parent_allowed: Option<&[String]>,
    parent_read_only_bash: bool,
    env: Arc<dyn ExecutionEnv>,
    bound: &HashMap<String, Arc<RemoteTool>>,
) -> Vec<SelectedTool> {
    // Effective set: cap to parent_allowed, drop disallowed + sub-agent tools, dedupe, keep order.
    let mut effective: Vec<String> = Vec::new();
    for name in tool_names {
        if let Some(allowed) = parent_allowed {
            if !allowed.iter().any(|a| a == name) {
                continue;
            }
        }
        if disallowed.iter().any(|d| d == name) {
            continue;
        }
        if SUBAGENT_TOOL_NAMES.contains(&name.as_str()) {
            continue;
        }
        if !effective.iter().any(|e| e == name) {
            effective.push(name.clone());
        }
    }

    let read_only = is_read_only(&effective);
    let builtins = sawyer_tools::local_tools(env.clone());
    let mut tools = Vec::new();
    for name in &effective {
        if name == "bash" && (read_only || parent_read_only_bash) {
            tools.push(SelectedTool::Native(Arc::new(ReadOnlyBashTool::new(
                env.clone(),
            ))));
            continue;
        }
        if let Some(remote) = bound.get(name) {
            tools.push(SelectedTool::Bound(remote.clone()));
            continue;
        }
        match builtins.iter().find(|t| t.name() == name) {
            Some(tool) => tools.push(SelectedTool::Native(tool.clone())),
            None => {
                tracing::warn!("sub-agent tool {name:?} is not a known built-in; ignoring")
            }
        }
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawyer_tools::NativeEnv;

    fn env() -> Arc<dyn ExecutionEnv> {
        Arc::new(NativeEnv::new(std::env::temp_dir()))
    }

    fn build_child_tools(
        names: &[String],
        denied: &[String],
        env: Arc<dyn ExecutionEnv>,
    ) -> Vec<SelectedTool> {
        scoped_child_tools(names, denied, None, false, env, &HashMap::new())
    }

    fn names(tools: &[SelectedTool]) -> Vec<String> {
        tools.iter().map(|t| t.name().to_string()).collect()
    }

    /// Whether the `bash` tool in this set is the restricted variant: its
    /// description marks it read-only.
    fn bash_is_read_only(tools: &[SelectedTool]) -> bool {
        tools
            .iter()
            .find(|t| t.name() == "bash")
            .map(|t| matches!(t, SelectedTool::Native(tool) if tool.description().contains("READ-ONLY")))
            .unwrap_or(false)
    }

    #[test]
    fn read_write_agent_gets_full_bash() {
        let all: Vec<String> = ["read", "ls", "find", "grep", "write", "edit", "bash"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let tools = build_child_tools(&all, &[], env());
        assert_eq!(names(&tools).len(), 7);
        assert!(!bash_is_read_only(&tools), "has write/edit ⇒ full bash");
    }

    #[test]
    fn read_only_set_gets_restricted_bash() {
        let ro: Vec<String> = ["read", "bash", "grep", "find", "ls"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let tools = build_child_tools(&ro, &[], env());
        assert!(bash_is_read_only(&tools), "no write/edit ⇒ ReadOnlyBash");
        assert!(!names(&tools).contains(&"write".to_string()));
    }

    #[test]
    fn disallowed_tools_are_dropped() {
        let all: Vec<String> = ["read", "write", "edit", "bash"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let tools = build_child_tools(&all, &["write".to_string(), "edit".to_string()], env());
        let n = names(&tools);
        assert!(!n.contains(&"write".to_string()) && !n.contains(&"edit".to_string()));
        // Dropping write+edit makes the set read-only ⇒ bash is restricted.
        assert!(bash_is_read_only(&tools));
    }

    #[test]
    fn subagent_tools_and_unknown_names_are_excluded() {
        let names_in: Vec<String> = ["read", "agent", "Agent", "get_subagent_result", "bogus"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let tools = build_child_tools(&names_in, &[], env());
        assert_eq!(names(&tools), vec!["read".to_string()]);
    }

    #[test]
    fn empty_set_yields_no_tools() {
        assert!(build_child_tools(&[], &[], env()).is_empty());
    }

    #[test]
    fn parent_cap_restricts_write_child_to_read_only_tools_and_bash() {
        let child_requested: Vec<String> = ["read", "ls", "find", "grep", "write", "edit", "bash"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let parent_ro: Vec<String> = ["read", "ls", "find", "grep", "bash"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let tools = scoped_child_tools(
            &child_requested,
            &[],
            Some(&parent_ro),
            false,
            env(),
            &HashMap::new(),
        );
        let n = names(&tools);
        assert_eq!(n, vec!["read", "ls", "find", "grep", "bash"]);
        assert!(!n.contains(&"write".to_string()));
        assert!(!n.contains(&"edit".to_string()));
        assert!(bash_is_read_only(&tools));

        // Parent without bash strips bash from child too.
        let parent_no_bash = vec!["read".to_string(), "grep".to_string()];
        let tools = scoped_child_tools(
            &child_requested,
            &[],
            Some(&parent_no_bash),
            false,
            env(),
            &HashMap::new(),
        );
        assert_eq!(names(&tools), vec!["read", "grep"]);
    }
}
