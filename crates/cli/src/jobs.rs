//! Keep jobs out of one-shot processes, child catalogs and script APIs.
use crate::tools::ToolSelection;
use sawyer_agent::composition::Composition;
use sawyer_tools::{
    jobs::{JobEvent, Jobs, ManageJob},
    native_tool::SelectedTool,
    BashTool, ExecutionEnv,
};
use std::sync::Arc;

pub fn registration(owner: &Composition) -> sawyer_tools::jobs::Register {
    let owner = owner.clone();
    Arc::new(move |id, call| owner.register_job(id, call).map_err(|e| e.to_string()))
}

pub fn attach(
    tools: &mut Vec<SelectedTool>,
    selection: &ToolSelection,
    env: Arc<dyn ExecutionEnv>,
    jobs: &Jobs,
) -> bool {
    if selection.read_only_bash
        || !selection.permits("manage_job")
        || tools.iter().any(|t| t.name() == "manage_job")
    {
        return false;
    }
    let Some(shell) = tools
        .iter_mut()
        .find(|t| matches!(t, SelectedTool::Native(n) if n.name() == "bash"))
    else {
        return false;
    };
    *shell = SelectedTool::Native(Arc::new(BashTool::supervised(env, jobs.clone())));
    tools.push(SelectedTool::Native(Arc::new(ManageJob(jobs.clone()))));
    true
}

pub fn deliver(owner: &Composition, event: &JobEvent, interactive: bool) -> Result<bool, String> {
    if event.status == "running" {
        return Ok(false);
    }
    let text = (!event.consumed).then_some(event.summary.as_str());
    owner
        .finish_job(&event.id, text, interactive && event.wake)
        .map_err(|error| error.to_string())
}

pub async fn shutdown(jobs: &Jobs, owner: &Composition) {
    for event in jobs.shutdown().await {
        if let Err(error) = deliver(owner, &event, false) {
            eprintln!("sawyer: job {}: {error}", event.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_access_requires_both_tools_and_an_unrestricted_shell() {
        let env: Arc<dyn ExecutionEnv> = Arc::new(sawyer_tools::NativeEnv::new("."));
        let jobs = Jobs::new(Arc::new(|_, _| Ok(())));
        let mut tools = vec![SelectedTool::Native(Arc::new(BashTool::new(env.clone())))];
        for selection in [
            ToolSelection {
                read_only_bash: true,
                ..Default::default()
            },
            ToolSelection {
                allow: Some(vec!["bash".into()]),
                ..Default::default()
            },
            ToolSelection {
                exclude: Some(vec!["manage_job".into()]),
                ..Default::default()
            },
        ] {
            assert!(!attach(&mut tools, &selection, env.clone(), &jobs));
        }
        assert!(attach(
            &mut tools,
            &ToolSelection::default(),
            env.clone(),
            &jobs
        ));
        assert_eq!(tools.len(), 2);
        let plan = sawyer_tools::read_only_view(&tools, env);
        assert_eq!(plan.len(), 1);
        let SelectedTool::Native(shell) = &plan[0] else {
            panic!("missing native bash")
        };
        assert_eq!(shell.name(), "bash");
        assert!(shell.parameters()["properties"]
            .get("run_in_background")
            .is_none());
    }
}
