//! Context policy is fixed at session creation, never repaired by execution open.
use futures::executor::block_on;
use sawyer_agent::composition::{Composition, Error};
use sawyer_runtime::{
    checkpoint::Checkpoint,
    protocol::*,
    repository::{native, Profile},
};
use sawyer_runtime_session::{
    owned::{Initial, SessionService},
    runtime_import::Settings,
    runtime_profile::SawyerProfile,
};
use std::{path::Path, sync::Arc};
fn created() -> Checkpoint {
    SessionService::new(
        "unused".into(),
        "folder".into(),
        "scope".into(),
        Limits::default(),
    )
    .initial_checkpoint(
        "context-policy",
        &Initial {
            created_at: "created".into(),
            cwd: "scope".into(),
            name: None,
            parent_id: None,
            parent_session_path: None,
            settings: Settings {
                model: None,
                thinking_level: None,
                active_tool_names: None,
            },
        },
    )
    .expect("create local checkpoint")
}
fn foreign(retries: Option<u32>) -> Checkpoint {
    let template = created();
    let mut cp = Checkpoint::new_closed(
        template.lane.clone(),
        template.scope.clone(),
        vec![],
        template.limits.clone(),
    );
    cp.configure_execution_policy(sawyer_runtime_session::execution_policy::sawyer())
        .expect("configure foreign execution policy");
    cp.host = template.host;
    if let Some(n) = retries {
        cp.configure_context(vec![], n)
            .expect("configure foreign context");
    }
    cp
}
#[test]
fn ephemeral_context_policy_is_checked_without_a_claim_or_repair() {
    for retries in [None, Some(0), Some(2), Some(u32::MAX)] {
        let result = block_on(Composition::ephemeral(
            foreign(retries),
            Limits::default(),
            Arc::from("local"),
        ));
        match retries {
            None => assert!(matches!(result, Err(Error::ContextMissing))),
            Some(_) => assert!(matches!(result, Err(Error::ContextPolicy))),
        }
    }
    let (session, _) = block_on(Composition::ephemeral(
        created(),
        Limits::default(),
        Arc::from("local"),
    ))
    .unwrap();
    let cp = session.held_inputs().unwrap().checkpoint;
    assert_eq!(cp.context.as_ref().unwrap().overflow_retries, 1);
    assert_eq!(cp.owner_generation, 0);
    assert_eq!(cp.next_operation, 0);
}
#[test]
fn platform_foreign_context_keeps_read_only_capture_and_file_bytes() {
    for retries in [None, Some(0), Some(2)] {
        let root = tempfile::tempdir().unwrap();
        let profile = Arc::new(SawyerProfile::new("scope".into(), Limits::default()));
        let cp = foreign(retries);
        profile.validate_checkpoint(&cp, "context-policy").unwrap();
        let repo = native::open(
            root.path(),
            Path::new("folder"),
            "context-policy",
            profile.clone(),
        )
        .unwrap();
        repo.create(cp.clone()).unwrap();
        let path = root.path().join("folder/.runtime/context-policy.session");
        let before = std::fs::read(&path).unwrap();
        let result = block_on(Composition::open(
            repo,
            Limits::default(),
            Arc::from("local"),
        ));
        assert!(matches!(
            (retries, result),
            (None, Err(Error::ContextMissing)) | (Some(_), Err(Error::ContextPolicy))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let view =
            sawyer_runtime_session::read_only::read_canonical(&path, "context-policy", &profile)
                .unwrap();
        assert_eq!(view.checkpoint, cp);
        let reopened =
            native::open(root.path(), Path::new("folder"), "context-policy", profile).unwrap();
        assert_eq!(*reopened.read_checkpoint().unwrap().unwrap(), cp);
    }
}
