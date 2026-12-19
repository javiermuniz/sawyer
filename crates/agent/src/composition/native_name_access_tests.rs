use super::*;
use futures::executor::block_on;
use sawyer_runtime_session::{
    owned::{Initial, SessionService},
    runtime_import::Settings,
    session::SessionEntry,
};
use std::fs;

fn initial() -> Initial {
    Initial {
        created_at: "now".into(),
        cwd: "/home".into(),
        name: None,
        parent_id: None,
        parent_session_path: None,
        settings: Settings {
            model: None,
            thinking_level: None,
            active_tool_names: None,
        },
    }
}

#[test]
fn revoked_native_store_access_fences_a_name_write_without_changing_the_file() {
    let root = tempfile::tempdir().unwrap();
    let service = SessionService::new(
        root.path().into(),
        "folder".into(),
        "local".into(),
        Limits::default(),
    );
    let repo = service.create("id", &initial(), None).unwrap();
    let (session, _) = block_on(Composition::open(
        repo.clone(),
        Limits::default(),
        Arc::from("local"),
    ))
    .unwrap();
    let path = root.path().join("folder/.runtime/id.session");
    let before = fs::read(&path).unwrap();
    repo.reload().unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(matches!(
        session.write_name_classified("blocked"),
        Err(NameWriteError::Save(Error::Runtime(
            sawyer_runtime::protocol::Error::Storage(_)
        )))
    ));
    assert_eq!(session.0.gate().unwrap().phase, GatePhase::Fenced);
    assert!(session.0.runtime.fenced());
    assert_eq!(fs::read(&path).unwrap(), before);
    let (reopened, _) = block_on(Composition::open(
        repo,
        Limits::default(),
        Arc::from("local"),
    ))
    .unwrap();
    assert_eq!(reopened.session_metadata().unwrap().0.name, None);
}

#[test]
fn runtime_validation_refuses_a_changed_kernel_field_before_a_name_transaction_would_commit() {
    let root = tempfile::tempdir().unwrap();
    let service = SessionService::new(
        root.path().into(),
        "folder".into(),
        "local".into(),
        Limits::default(),
    );
    let repo = service.create("id", &initial(), None).unwrap();
    let runtime = repo.runtime().unwrap();
    let before = runtime.snapshot_shared().unwrap();
    let path = root.path().join("folder/.runtime/id.session");
    let bytes = fs::read(&path).unwrap();
    // Real candidate validation. write_name cannot produce this change.
    let failed = runtime.transaction(|cp| {
        cp.limits.parallel = 0;
        Ok(())
    });
    assert!(failed.is_err());
    assert!(!runtime.fenced());
    assert!(Arc::ptr_eq(&before, &runtime.snapshot_shared().unwrap()));
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn acknowledged_live_inputs_survive_release_and_a_new_file_lease_after_abort() {
    use crate::native_admission::{start_native, RunControl};
    use crate::test_support::host;
    use futures::StreamExt;
    use sawyer_ai::{UserContent, UserMessage};

    let root = tempfile::tempdir().unwrap();
    let service = SessionService::new(
        root.path().into(),
        "folder".into(),
        "local".into(),
        Limits::default(),
    );
    let repo = service.create("id", &initial(), None).unwrap();
    let open = |repo| {
        block_on(Composition::open(
            repo,
            Limits::default(),
            Arc::from("local"),
        ))
        .unwrap()
        .0
    };
    let session = open(repo);
    let provider = Arc::new(host::Provider::default());
    let prompt = |s: &str| UserMessage {
        content: UserContent::Text(s.into()),
        timestamp: 12,
    };
    let StartOutcome::Started { mut stream, .. } = start_native(
        &session,
        prompt("first"),
        HeldAction::Refuse,
        host::configuration(provider.clone()),
    )
    .unwrap() else {
        panic!("started")
    };
    let steer = stream
        .submit_control(RunControl::Steer(prompt("interrupt")))
        .unwrap();
    let follow = stream
        .submit_control(RunControl::FollowUp(prompt("later")))
        .unwrap();
    let cancel = stream.submit_control(RunControl::Abort).unwrap();
    for receipt in [&steer, &follow, &cancel] {
        assert_eq!(receipt.durability, Durability::RestartSafe);
    }
    block_on(stream.by_ref().collect::<Vec<_>>());
    drop(stream);
    drop(session);
    let reopened = open(service.open_existing("id", None).unwrap());
    let held = reopened.held_inputs().unwrap();
    // The original prompt, if still unapplied, is also part of the held set.
    assert!(held.ids.ends_with(&[steer.id.clone(), follow.id.clone()]));
    for receipt in [steer, follow] {
        let stored = held
            .checkpoint
            .controls
            .iter()
            .find(|c| c.id == receipt.id)
            .unwrap();
        assert_eq!(stored.sequence, receipt.sequence);
        assert!(!stored.applied && !stored.closed);
    }
    assert!(!held.ids.contains(&cancel.id));
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[test]
fn idle_receipts_survive_a_new_file_lease_without_a_run() {
    use crate::native_admission::RunControl;
    use sawyer_ai::{UserContent, UserMessage};

    let root = tempfile::tempdir().unwrap();
    let service = SessionService::new(
        root.path().into(),
        "folder".into(),
        "local".into(),
        Limits::default(),
    );
    let open = |repo| {
        block_on(Composition::open(
            repo,
            Limits::default(),
            Arc::from("local"),
        ))
        .unwrap()
        .0
    };
    let session = open(service.create("idle", &initial(), None).unwrap());
    let message = |text: &str| UserMessage {
        content: UserContent::Text(text.into()),
        timestamp: 1,
    };
    let steer = session
        .submit_idle_control(RunControl::Steer(message("waiting")))
        .unwrap()
        .unwrap();
    let follow = session
        .submit_idle_control(RunControl::FollowUp(message("later")))
        .unwrap()
        .unwrap();
    for receipt in [&steer, &follow] {
        assert_eq!(receipt.durability, Durability::RestartSafe);
        assert_eq!(receipt.run, receipt.admission_run + 1);
        assert!(!receipt.applied && !receipt.closed);
    }
    assert!(steer.sequence < follow.sequence);
    let path = root.path().join("folder/.runtime/idle.session");
    let bytes = fs::read(&path).unwrap();
    assert!(session
        .submit_idle_control(RunControl::Abort)
        .unwrap()
        .is_none());
    assert_eq!(
        session.no_input().unwrap(),
        Completion::NotStarted(SuccessorBlock::NoPendingMessage)
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    drop(session);

    let session = open(service.open_existing("idle", None).unwrap());
    let held = session.held_inputs().unwrap();
    assert_eq!(held.ids, [steer.id.clone(), follow.id.clone()]);
    assert_eq!(held.checkpoint.rounds, 0);
    assert!(!held.checkpoint.owner_active);
    for receipt in [steer, follow] {
        let control = held
            .checkpoint
            .controls
            .iter()
            .find(|c| c.id == receipt.id)
            .unwrap();
        assert_eq!(
            (control.sequence, control.run),
            (receipt.sequence, receipt.run)
        );
        assert!(!control.applied && !control.closed);
    }
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn idle_model_and_thinking_choices_replay_after_reopen() {
    use crate::test_support::host;
    use futures::StreamExt;

    let root = tempfile::tempdir().unwrap();
    let service = SessionService::new(
        root.path().into(),
        "folder".into(),
        "local".into(),
        Limits::default(),
    );
    let open = |repo| {
        block_on(Composition::open(
            repo,
            Limits::default(),
            Arc::from("local"),
        ))
        .unwrap()
        .0
    };
    let session = open(service.create("settings", &initial(), None).unwrap());
    session.write_model_change("provider-a", "same-id").unwrap();
    session.write_thinking_level_change("high").unwrap();
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::Started { mut stream, .. } = crate::native_admission::start_native(
        &session,
        sawyer_ai::UserMessage {
            content: sawyer_ai::UserContent::Text("prompt".into()),
            timestamp: 12,
        },
        HeldAction::Refuse,
        host::configuration(provider.clone()),
    )
    .unwrap() else {
        panic!("expected stream")
    };
    let cp = session.0.runtime.snapshot_shared().unwrap();
    for result in [
        session.write_model_change("busy", "model"),
        session.write_thinking_level_change("off"),
    ] {
        assert!(matches!(
            result,
            Err(MetadataWriteError::Admission(Error::Runtime(
                sawyer_runtime::protocol::Error::Busy
            )))
        ));
    }
    assert!(Arc::ptr_eq(
        &cp,
        &session.0.runtime.snapshot_shared().unwrap()
    ));
    block_on(stream.by_ref().collect::<Vec<_>>());
    drop(stream);
    session.write_thinking_level_change("off").unwrap();
    session.write_model_change("provider-b", "same-id").unwrap();
    drop(session);

    let session = open(service.open_existing("settings", None).unwrap());
    let (header, settings) = session.session_metadata().unwrap();
    assert_eq!(header.name, None);
    let model = settings.model.unwrap();
    assert_eq!(
        (model.provider.as_str(), model.model_id.as_str()),
        ("provider-b", "same-id")
    );
    assert_eq!(settings.thinking_level.as_deref(), Some("off"));
    let cp = session.0.runtime.snapshot_shared().unwrap();
    let entries = sawyer_runtime_session::runtime_archive::active_tree(&cp)
        .unwrap()
        .records;
    let changes: Vec<_> = entries
        .iter()
        .map(|placed| match &placed.entry {
            SessionEntry::ModelChange { provider, .. } => {
                (placed.before_message, provider.as_str())
            }
            SessionEntry::ThinkingLevelChange { thinking_level, .. } => {
                (placed.before_message, thinking_level.as_str())
            }
            _ => panic!("unexpected metadata"),
        })
        .collect();
    assert_eq!(
        changes,
        [
            (0, "provider-a"),
            (0, "high"),
            (2, "off"),
            (2, "provider-b")
        ]
    );
}
