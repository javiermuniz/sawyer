//! Native child launches share the tool registry and retain their own session files.
use crate::config::paths;
use sawyer_ai::Model;
use sawyer_subagents::{
    load_custom_agents, AgentLaunchTool, AgentRegistry, GetSubagentResultTool, ModelScope,
    SteerSubagentTool, SubagentManager, SubagentManagerConfig,
};
use sawyer_tools::native_tool::SelectedTool;
use sawyer_tools::ExecutionEnv;
use std::io::Write;
use std::{path::Path, sync::Arc};

pub(super) struct LaunchInputs<'a> {
    pub registry: AgentRegistry,
    pub remote: Option<&'a crate::headless_mcp::Discovery>,
    pub key_env: Option<&'a str>,
    pub env: Arc<dyn ExecutionEnv>,
    pub cwd: &'a Path,
    pub sessions_root: &'a Path,
    pub native_prompt: &'a str,
    pub models: &'a [Model],
    pub model: &'a Model,
    pub parent_path: Option<&'a Path>,
    pub parent_id: Option<String>,
    pub enabled_models: Option<&'a [String]>,
    pub system_policy: Option<Arc<str>>,
    pub parent_tool_cap: Option<Vec<String>>,
    pub local_mode: sawyer_tools::LocalToolMode,
}

pub(super) fn registry(cwd: &Path) -> AgentRegistry {
    AgentRegistry::new(
        true,
        load_custom_agents(
            Some(&paths::global_agents_dir()),
            &paths::project_agents_dir(cwd),
        ),
    )
}

pub(super) fn build(inputs: LaunchInputs<'_>) -> Arc<SubagentManager> {
    let (scope, warnings) = ModelScope::from_patterns(inputs.enabled_models);
    for warning in warnings {
        let _ = writeln!(std::io::stderr(), "sawyer: settings: {warning}");
    }
    let registry = inputs
        .registry
        .with_child_defaults(inputs.remote.map_or(&[], |d| &d.child_defaults));
    let child_tools = inputs.remote.map(|remote| {
        remote
            .children
            .iter()
            .filter(|(name, _)| registry.permits_child_tool(name))
            .map(|(name, tool)| (name.clone(), tool.clone()))
            .collect()
    });
    let mut manager = SubagentManager::new(SubagentManagerConfig {
        registry,
        env: inputs.env,
        cwd: inputs.cwd.to_path_buf(),
        parent_system_prompt: inputs.native_prompt.to_string(),
        catalog: inputs.models.to_vec(),
        parent_model: inputs.model.clone(),
        grace_turns: 5,
        default_max_turns: None,
        sessions_root: Some(inputs.sessions_root.to_path_buf()),
        parent_session_path: inputs.parent_path.map(|p| p.to_string_lossy().into_owned()),
        max_concurrent: 4,
        // Resolve global skill roots and user memory here to honor SAWYER_CONFIG_DIR.
        // Project skill roots derive per spawn from the child cwd.
        global_skill_roots: std::iter::once(paths::global_skills_dir())
            .chain(paths::agents_skills_dir())
            .chain(paths::claude_skills_dir())
            .collect(),
        user_memory_base: paths::agent_memory_user_dir(),
        model_scope: scope,
        system_policy: inputs.system_policy,
    });
    manager = manager.with_local_tools(inputs.key_env);
    if let Some(tools) = child_tools {
        manager = manager.with_launch_tools(tools);
    }
    if let Some(cap) = inputs.parent_tool_cap {
        manager = manager.with_parent_tool_cap(cap);
    }
    let manager = Arc::new(manager.with_local_mode(inputs.local_mode));
    manager.set_parent_session_id(inputs.parent_id);
    manager
}

pub(super) fn attach(tools: &mut Vec<SelectedTool>, manager: &Arc<SubagentManager>) {
    tools.push(SelectedTool::Native(Arc::new(AgentLaunchTool::new(
        manager.clone(),
    ))));
    tools.push(SelectedTool::Native(Arc::new(GetSubagentResultTool::new(
        manager.clone(),
    ))));
    tools.push(SelectedTool::Native(Arc::new(SteerSubagentTool::new(
        manager.clone(),
    ))));
}
