use super::*;
use futures::executor::block_on;
use serde_json::json;
use std::fs;

fn image_path(root: &Path, folder: &Path, id: &str) -> PathBuf {
    root.join(folder)
        .join(".runtime")
        .join(format!("{id}.session"))
}

fn settings() -> NativeRunSettings {
    NativeRunSettings::new(4, 1).unwrap()
}

fn observed(root: &Path, cwd: &Path, mode: SessionMode) -> SelectedPlan {
    SelectedPlan::select(
        root,
        cwd,
        mode,
        &SawyerProfile::new("execution".into(), settings().limits()),
    )
    .unwrap()
}

fn run(root: &Path, cwd: &Path, mode: SessionMode) -> Result<OpenedSession, OpenError> {
    block_on(open(root, cwd, mode, &settings()))
}

fn run_with_fs<F: sawyer_runtime::repository::native::FsOps>(
    root: &Path,
    cwd: &Path,
    mode: SessionMode,
    fs: F,
) -> Result<OpenedSession, OpenError> {
    block_on(open_with_fs(root, cwd, mode, &settings(), fs))
}

fn legacy(path: &Path, id: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let header = json!({"type":"session","version":3,"id":id,"timestamp":"old","cwd":"/other"});
    fs::write(path, format!("{header}\n")).unwrap();
}

#[test]
fn ephemeral_has_no_parent_or_disk_state_and_exact_resume_owns_its_id() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sessions");
    let cwd = temp.path().join("project");
    let volatile = run(&root, &cwd, SessionMode::Ephemeral).unwrap();
    assert!(volatile.location.is_none());
    let ephemeral = volatile.composition.held_inputs().unwrap().checkpoint;
    assert_eq!(
        ephemeral.scope,
        format!("sawyer-session-v1:{}", ephemeral.lane.0)
    );
    assert!(!root.exists());
    drop(volatile);
    let session = run(&root, &cwd, SessionMode::Resume("exact".into())).unwrap();
    let reference = session.location.as_ref().unwrap();
    assert_eq!(reference.id, "exact");
    assert_eq!(reference.folder, PathBuf::from(location::cwd_segment(&cwd)));
    assert!(reference.path.is_file());
    session.composition.write_name("a name").unwrap();
    assert!(run(&root, &cwd, SessionMode::Resume("exact".into())).is_err());
    drop(session);
    let restored = run(&root, &cwd, SessionMode::Continue).unwrap();
    assert_eq!(restored.location.unwrap().id, "exact");
    assert_eq!(
        restored
            .composition
            .session_metadata()
            .unwrap()
            .0
            .name
            .as_deref(),
        Some("a name")
    );
}

#[test]
fn missing_selected_source_refuses_continue_or_prefix_but_exact_resume_can_create() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Path::new("/work");
    let folder = PathBuf::from(location::cwd_segment(cwd));
    let root = temp.path();
    let source = root.join(&folder).join("wrong-filename.jsonl");
    legacy(&source, "chosen");
    let prefix = observed(root, cwd, SessionMode::Open("cho".into()));
    let recent = observed(root, cwd, SessionMode::Continue);
    let exact = observed(root, cwd, SessionMode::Resume("chosen".into()));
    fs::remove_file(&source).unwrap();
    for plan in [prefix, recent] {
        assert!(
            matches!(block_on(plan.open(root,cwd,&settings())),Err(OpenError::Session(ServiceError::NotFound {identity,..})) if identity == "chosen")
        );
        assert!(!image_path(root, &folder, "chosen").exists());
    }
    legacy(&source, "other");
    let bytes = fs::read(&source).unwrap();
    // A stale selected source now names another identity. Its bytes cannot be imported as chosen.
    assert!(block_on(exact.open(root, cwd, &settings())).is_err());
    assert_eq!(fs::read(&source).unwrap(), bytes);
    let opened = run(root, cwd, SessionMode::Resume("chosen".into())).unwrap();
    assert_eq!(opened.location.unwrap().id, "chosen");
    assert_eq!(fs::read(source).unwrap(), bytes);
}

#[test]
fn explicit_external_import_takes_the_replacement_header_and_preserves_its_source() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sessions");
    let cwd = Path::new("/work");
    let path = temp.path().join("input.jsonl");
    legacy(&path, "before");
    let plan = observed(
        &root,
        cwd,
        SessionMode::Open(path.to_string_lossy().into_owned()),
    );
    legacy(&path, "after");
    let bytes = fs::read(&path).unwrap();
    let opened = block_on(plan.open(&root, cwd, &settings())).unwrap();
    let loc = opened.location.unwrap();
    assert_eq!(loc.id, "after");
    assert_eq!(
        opened.composition.held_inputs().unwrap().checkpoint.scope,
        "sawyer-session-v1:after"
    );
    assert_eq!(loc.folder, PathBuf::from(location::cwd_segment(cwd)));
    assert!(loc.path.is_file());
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert!(!image_path(&root, &loc.folder, "before").exists());
}

#[cfg(unix)]
#[test]
fn explicit_legacy_open_returns_the_folder_at_import_after_directory_alias_changes() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cwd = Path::new("/work");
    for (folder, id) in [("first", "before"), ("second", "after")] {
        legacy(&root.join(folder).join("input.jsonl"), id);
    }
    let alias = root.join("alias");
    symlink(root.join("first"), &alias).unwrap();
    let path = alias.join("input.jsonl");
    let plan = observed(
        root,
        cwd,
        SessionMode::Open(path.to_string_lossy().into_owned()),
    );
    fs::remove_file(&alias).unwrap();
    symlink(root.join("second"), &alias).unwrap();
    let opened = block_on(plan.open(root, cwd, &settings())).unwrap();
    let loc = opened.location.unwrap();
    assert_eq!(loc.id, "after");
    assert_eq!(
        opened.composition.held_inputs().unwrap().checkpoint.scope,
        "sawyer-session-v1:after"
    );
    assert_eq!(loc.folder, Path::new("second"));
    assert_eq!(loc.path, root.join("second/.runtime/after.session"));
    assert!(loc.path.is_file());
    assert!(!root.join("second/input.jsonl").exists());
    assert!(root.join("first/input.jsonl").is_file());
    assert!(!root.join("first/.runtime").exists());
}

#[test]
fn continue_creates_only_without_a_selection_and_new_allocates_another_identity() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("project");
    let first = run(temp.path(), &cwd, SessionMode::Continue)
        .unwrap()
        .location
        .unwrap();
    let reopened = run(temp.path(), &cwd, SessionMode::Continue)
        .unwrap()
        .location
        .unwrap();
    assert_eq!(reopened, first);
    let new = run(temp.path(), &cwd, SessionMode::New)
        .unwrap()
        .location
        .unwrap();
    assert_ne!(new.id, first.id);
    assert!(new.path.is_file() && first.path.is_file());
}

#[test]
fn canonical_wins_a_prefix_import_race_and_explicit_legacy_reports_its_location() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Path::new("/project");
    let folder = PathBuf::from(location::cwd_segment(cwd));
    let root = temp.path();
    let source = root.join(&folder).join("unrelated-name.jsonl");
    legacy(&source, "header-identity");
    let old = fs::read(&source).unwrap();
    let prefix = observed(root, cwd, SessionMode::Open("header-".into()));
    let exact = run(root, cwd, SessionMode::Resume("header-identity".into())).unwrap();
    let loc = exact.location.unwrap();
    drop(exact.composition);
    assert!(!source.exists());
    fs::write(&source, &old).unwrap();
    let opened = block_on(prefix.open(root, cwd, &settings())).unwrap();
    assert_eq!(opened.location.unwrap(), loc);
    drop(opened.composition);
    assert!(
        matches!(run(root,cwd,SessionMode::Open(source.to_string_lossy().into_owned())),
        Err(OpenError::Session(ServiceError::AlreadyImported{identity,path})) if identity == loc.id && path == loc.path.canonicalize().unwrap())
    );
    assert_eq!(fs::read(source).unwrap(), old);
}

#[test]
fn damaged_and_deleted_images_keep_authority_over_a_legacy_copy() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Path::new("/project");
    let root = temp.path();
    let folder = PathBuf::from(location::cwd_segment(cwd));
    let original = run(root, cwd, SessionMode::Resume("exact".into()))
        .unwrap()
        .location
        .unwrap();
    // The native Sawyer retention policy cannot delete a session. Load a valid
    // tombstone as an existing image, as in the service discovery fixtures.
    use sawyer_runtime::repository::envelope::{Body, Envelope};
    let profile = SawyerProfile::new("execution".into(), settings().limits());
    let mut envelope = Envelope::decode(fs::File::open(&original.path).unwrap(), &profile).unwrap();
    envelope.body = Body::Deleted(Default::default());
    fs::write(&original.path, envelope.encode(&profile).unwrap()).unwrap();
    let copy = root.join(&folder).join("saved.jsonl");
    legacy(&copy, "exact");
    let legacy_bytes = fs::read(&copy).unwrap();
    let tombstone = fs::read(&original.path).unwrap();
    for mode in [
        SessionMode::Resume("exact".into()),
        SessionMode::Open("exa".into()),
    ] {
        assert!(matches!(
            run(root, cwd, mode),
            Err(OpenError::Session(ServiceError::Deleted { .. }))
        ));
    }
    let fresh = run(root, cwd, SessionMode::Continue)
        .unwrap()
        .location
        .unwrap();
    assert_ne!(fresh.id, "exact");
    assert_eq!(fs::read(&original.path).unwrap(), tombstone);
    fs::remove_file(fresh.path).unwrap();
    fs::write(&original.path, b"damaged authority").unwrap();
    for mode in [
        SessionMode::Resume("exact".into()),
        SessionMode::Open("exa".into()),
        SessionMode::Continue,
    ] {
        assert!(matches!(
            run(root, cwd, mode),
            Err(OpenError::Session(ServiceError::InvalidImage { .. }))
        ));
    }
    assert_eq!(fs::read(copy).unwrap(), legacy_bytes);
    assert_eq!(fs::read(original.path).unwrap(), b"damaged authority");
}

#[test]
fn explicit_subagent_image_uses_its_own_folder_and_external_image_stays_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sessions");
    let cwd = Path::new("/actual");
    let child_folder = PathBuf::from("parent").join("subagents");
    let service = SessionService::new(
        root.clone(),
        child_folder.clone(),
        "original-scope".into(),
        settings().limits(),
    );
    drop(
        service
            .create("child", &initial(Path::new("/original")), None)
            .unwrap(),
    );
    let child = image_path(&root, &child_folder, "child");
    let opened = run(
        &root,
        cwd,
        SessionMode::Open(child.to_string_lossy().into_owned()),
    )
    .unwrap();
    let loc = opened.location.unwrap();
    assert_eq!(loc.folder, child_folder);
    assert_eq!(loc.path, child);
    assert_eq!(
        opened.composition.session_metadata().unwrap().0.cwd,
        "/original"
    );
    let outside = temp.path().join("child.session");
    let bytes = fs::read(child).unwrap();
    fs::write(&outside, &bytes).unwrap();
    assert!(matches!(
        run(
            &root,
            cwd,
            SessionMode::Open(outside.to_string_lossy().into_owned())
        ),
        Err(OpenError::Discovery(DiscoveryError::CanonicalPath(_)))
    ));
    assert_eq!(fs::read(outside).unwrap(), bytes);
}

#[test]
fn failed_import_cleanup_reports_once_while_the_canonical_session_opens() {
    use sawyer_runtime::repository::native::{Fault, FaultFs};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cwd = Path::new("/project");
    let path = root.join(location::cwd_segment(cwd)).join("legacy.jsonl");
    legacy(&path, "legacy-id");
    let original = fs::read(&path).unwrap();
    let opened = run_with_fs(
        root,
        cwd,
        SessionMode::Continue,
        FaultFs::armed(Fault::Unlink),
    )
    .unwrap();
    assert_eq!(opened.cleanup_diagnostics.len(), 1);
    assert!(opened.location.as_ref().unwrap().path.is_file());
    assert_eq!(fs::read(&path).unwrap(), original);
    drop(opened);
    let reopened = run(root, cwd, SessionMode::Resume("legacy-id".into())).unwrap();
    assert!(reopened.cleanup_diagnostics.is_empty());
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn prefix_search_uses_local_match_then_other_folder_and_preserves_resumed_settings() {
    use std::io::Write;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cwd = Path::new("/current");
    let local = root.join(location::cwd_segment(cwd)).join("legacy.jsonl");
    let remote = root.join("other").join("legacy.jsonl");
    legacy(&local, "prefix-local");
    legacy(&remote, "prefix-other");
    let mut source = fs::OpenOptions::new().append(true).open(&remote).unwrap();
    writeln!(source, "{}", json!({"type":"model_change","id":"m","parentId":null,"timestamp":"then","provider":"test","modelId":"resumed"})).unwrap();
    writeln!(source, "{}", json!({"type":"thinking_level_change","id":"t","parentId":"m","timestamp":"then","thinkingLevel":"high"})).unwrap();
    drop(source);
    let first = run(root, cwd, SessionMode::Open("prefix-".into()))
        .unwrap()
        .location
        .unwrap();
    assert_eq!(first.id, "prefix-local");
    assert!(!local.exists() && remote.is_file());
    let opened = run(root, cwd, SessionMode::Open("prefix-o".into())).unwrap();
    assert_eq!(opened.location.as_ref().unwrap().folder, Path::new("other"));
    assert_eq!(opened.settings.model.as_ref().unwrap().model_id, "resumed");
    assert_eq!(opened.settings.thinking_level.as_deref(), Some("high"));
    assert!(!remote.exists());
}

#[test]
fn torn_final_line_keeps_the_legacy_source_but_an_invalid_complete_line_refuses_import() {
    use std::io::Write;
    let cwd = Path::new("/project");
    for (suffix, should_open) in [("{\"type\":", true), ("{}\n", false)] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let folder = PathBuf::from(location::cwd_segment(cwd));
        let src = root.join(&folder).join("input.jsonl");
        legacy(&src, "id");
        fs::OpenOptions::new()
            .append(true)
            .open(&src)
            .unwrap()
            .write_all(suffix.as_bytes())
            .unwrap();
        let bytes = fs::read(&src).unwrap();
        let result = run(root, cwd, SessionMode::Continue);
        assert_eq!(result.is_ok(), should_open);
        assert_eq!(image_path(root, &folder, "id").exists(), should_open);
        assert_eq!(fs::read(&src).unwrap(), bytes);
        assert!(!root.join(folder).join("recovered-input.jsonl").exists());
    }
}

#[test]
fn successor_uses_derived_scope_and_preserves_a_forks_source_scope() {
    use crate::{
        composition::{Completion, StartOutcome},
        native_admission::{self, HeldAction},
        test_support::host,
    };
    use futures::StreamExt;
    use std::sync::Arc;
    let cwd = Path::new("/project");
    let run_settings = settings();
    for (import, fork) in [(false, false), (true, false), (true, true)] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        if import {
            legacy(
                &root.join(location::cwd_segment(cwd)).join("in.jsonl"),
                "id",
            );
        }
        let parent = run(root, cwd, SessionMode::Resume("id".into())).unwrap();
        let location = parent.location.unwrap();
        drop(parent.composition);
        let id = if fork {
            let profile = SawyerProfile::new(String::new(), run_settings.limits());
            let source =
                sawyer_runtime_session::read_only::read_canonical(&location.path, "id", &profile)
                    .unwrap();
            let service = SessionService::for_transfer(root.into(), location.folder);
            service.fork(&source, "child", "cancel", "test").unwrap();
            "child"
        } else {
            "id"
        };
        let mode = || SessionMode::Resume(id.into());
        let opened = block_on(open(root, cwd, mode(), &run_settings)).unwrap();
        let provider = Arc::new(host::Provider::default());
        let result = native_admission::start_native(
            &opened.composition,
            sawyer_ai::UserMessage {
                content: sawyer_ai::UserContent::Text("new".into()),
                timestamp: 17,
            },
            HeldAction::Refuse,
            host::configuration(provider.clone()),
        )
        .unwrap();
        let StartOutcome::Started {
            receipt,
            stream,
            completion,
        } = result
        else {
            panic!("successor must start")
        };
        block_on(stream.for_each(|_| futures::future::ready(())));
        assert_eq!(completion.read(), Completion::CompletedStored);
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
        drop(opened);
        let reopened = block_on(open(root, cwd, mode(), &run_settings)).unwrap();
        let checkpoint = reopened.composition.held_inputs().unwrap().checkpoint;
        assert_eq!(checkpoint.scope, "sawyer-session-v1:id");
        let accepted = checkpoint
            .controls
            .iter()
            .find(|c| c.id == receipt.id)
            .unwrap();
        assert!(accepted.applied);
        assert_eq!(accepted.scope, "sawyer-session-v1:id");
    }
}

#[test]
fn held_foreign_content_is_refused_by_user_projection_and_drop_can_remove_it() {
    use crate::{
        composition::{Completion, HeldAction, StartOutcome},
        native_admission::start_native,
        test_support::{fixture, host},
    };
    use futures::StreamExt;
    use sawyer_ai::{UserContent, UserMessage};
    use sawyer_runtime::{
        protocol::{Content, ControlKind},
        repository::native,
    };
    use std::sync::Arc;

    for choice in [HeldAction::Send, HeldAction::Drop] {
        let temp = tempfile::tempdir().unwrap();
        let mut cp = fixture::natural(fixture::Natural::Clean);
        let limits = cp.limits.clone();
        let mut message = (*fixture::user("foreign")).clone();
        message.metadata.clear();
        message.content.push(Content::Extension {
            namespace: "runtime.thinking.v1".into(),
            value: json!({"thinking":"private"}),
        });
        fixture::admit(&mut cp, "foreign", ControlKind::Steer(message.into()));
        let profile = Arc::new(SawyerProfile::new(cp.scope.clone(), limits.clone()));
        let open = || {
            native::open(
                temp.path(),
                Path::new("folder"),
                "composition",
                profile.clone(),
            )
            .unwrap()
        };
        let repo = open();
        repo.create(cp).unwrap();
        drop(repo);
        let (session, _) = block_on(Composition::open(open(), limits, "local".into())).unwrap();
        assert!(session.preflight_held(choice).unwrap().is_none());
        let provider = Arc::new(host::Provider::default());
        let StartOutcome::Started {
            stream, completion, ..
        } = start_native(
            &session,
            UserMessage {
                content: UserContent::Text("new".into()),
                timestamp: 70,
            },
            choice,
            host::configuration(provider.clone()),
        )
        .unwrap()
        else {
            panic!("expected a started run")
        };
        let events = block_on(stream.collect::<Vec<_>>());
        if matches!(choice, HeldAction::Drop) {
            assert_eq!(completion.read(), Completion::CompletedStored);
            assert_eq!(provider.requests.lock().unwrap().len(), 1);
        } else {
            assert!(provider.requests.lock().unwrap().is_empty());
            let result = completion.read();
            assert!(
                matches!(&result,Completion::RunFailed(reason) if reason.contains("unsupported generated typed user content")),
                "{result:?}"
            );
            assert!(events
                .iter()
                .any(|ev| matches!(ev, crate::AgentEvent::RunError { .. })));
        }
    }
}

#[test]
fn switching_keeps_the_current_lease_until_the_new_session_is_ready() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sessions");
    let cwd = temp.path();
    let mut active = run(&root, cwd, SessionMode::Resume("first".into())).unwrap();
    let first = active.location.as_ref().unwrap().path.clone();
    active
        .composition
        .write_thinking_level_change("high")
        .unwrap();
    let before = fs::read(&first).unwrap();

    // Restoring this session refreshes settings through its live handle.
    block_on(active.switch_path(&root, cwd, first.strip_prefix(cwd).unwrap(), &settings()))
        .unwrap();
    assert_eq!(active.settings.thinking_level.as_deref(), Some("high"));
    assert_eq!(fs::read(&first).unwrap(), before);
    assert!(run(&root, cwd, SessionMode::Resume("first".into())).is_err());

    let other = run(&root, cwd, SessionMode::Resume("second".into())).unwrap();
    other
        .composition
        .write_model_change("provider", "model")
        .unwrap();
    let second = other.location.as_ref().unwrap().path.clone();
    assert!(block_on(active.switch_path(&root, cwd, &second, &settings())).is_err());
    assert!(
        block_on(active.switch_path(&root, cwd, &cwd.join("missing.session"), &settings()))
            .is_err()
    );
    assert_eq!(active.location.as_ref().unwrap().path, first);
    assert_eq!(fs::read(&first).unwrap(), before);
    active.composition.write_name("still owns first").unwrap();

    drop(other);
    block_on(active.switch_path(&root, cwd, &second, &settings())).unwrap();
    assert_eq!(active.location.as_ref().unwrap().path, second);
    assert_eq!(active.settings.model.as_ref().unwrap().model_id, "model");
    assert!(active.settings.thinking_level.is_none());
    let released = run(&root, cwd, SessionMode::Resume("first".into())).unwrap();
    assert_eq!(
        released
            .composition
            .session_metadata()
            .unwrap()
            .0
            .name
            .as_deref(),
        Some("still owns first")
    );
}

#[test]
fn switching_away_releases_a_fenced_session_so_its_saved_input_can_be_recovered() {
    use crate::native_admission::RunControl;
    use sawyer_ai::{UserContent, UserMessage};
    use sawyer_runtime::repository::native::{Fault, FaultFs};
    use std::sync::Arc;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sessions");
    let cwd = temp.path();
    let second = run(&root, cwd, SessionMode::New)
        .unwrap()
        .location
        .unwrap()
        .path;
    let fault_fs = Arc::new(FaultFs::default());
    let mut active = run_with_fs(&root, cwd, SessionMode::New, fault_fs.clone()).unwrap();
    let first = active.location.as_ref().unwrap().path.clone();
    fault_fs.arm(Fault::LostAppendAnswer);
    assert!(active
        .composition
        .submit_idle_control(RunControl::Steer(UserMessage {
            content: UserContent::Text("saved before the acknowledgement".into()),
            timestamp: 1,
        }))
        .is_err());
    assert!(matches!(
        block_on(active.switch_path(&root, cwd, &first, &settings())),
        Err(OpenError::Execution(composition::Error::Reopen))
    ));
    assert_eq!(active.location.as_ref().unwrap().path, first);
    block_on(active.switch_path(&root, cwd, &second, &settings())).unwrap();
    block_on(active.switch_path(&root, cwd, &first, &settings())).unwrap();
    let listing = active.composition.held_listing().unwrap();
    assert_eq!(listing.count(), 1);
    let Some(composition::HeldEntry::Prompt(message)) = listing.entries().next() else {
        panic!("expected the saved prompt");
    };
    assert_eq!(
        message.text_blocks().collect::<Vec<_>>(),
        ["saved before the acknowledgement"]
    );
}

#[test]
fn clear_archives_queued_users_in_order_and_leaves_captured_mail_pending_after_reopen() {
    use crate::test_support::fixture::user;
    use sawyer_runtime::protocol::{ControlKind, Id};
    use sawyer_runtime_session::runtime_archive::{index, read_branch};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sessions");
    let open_session = || run(&root, temp.path(), SessionMode::Resume("kept".into())).unwrap();
    let session = open_session();
    let path = session.location.unwrap().path;
    for (id, kind) in [
        ("one", ControlKind::Steer(user("one"))),
        (
            "mail",
            ControlKind::Observation(
                sawyer_runtime::input::external(
                    Id("mail".into()),
                    "child".into(),
                    "finished".into(),
                )
                .into(),
            ),
        ),
        ("two", ControlKind::FollowUp(user("two"))),
    ] {
        session
            .composition
            .admit_idle_control(Id(id.into()), kind)
            .unwrap();
    }
    drop(session.composition);
    let session = open_session();
    assert_eq!(session.composition.held_listing().unwrap().count(), 3);
    session.composition.clear_history().unwrap();
    let after = fs::read(&path).unwrap();
    session.composition.clear_history().unwrap();
    assert_eq!(fs::read(&path).unwrap(), after);
    assert_eq!(
        session.composition.held_inputs().unwrap().ids,
        [Id("mail".into())]
    );
    drop(session);
    let session = open_session();
    let held = session.composition.held_inputs().unwrap();
    assert_eq!(held.ids, [Id("mail".into())]);
    assert_eq!(
        session.composition.idle_history().unwrap().message_count(),
        0
    );
    let branches = index(&held.checkpoint).unwrap().branches;
    assert_eq!(branches.len(), 1);
    let branch = read_branch(&held.checkpoint, &branches[0].namespace).unwrap();
    assert_eq!(
        branch
            .pending_inputs
            .iter()
            .map(|input| (input.id.0.as_str(), &input.message))
            .collect::<Vec<_>>(),
        [("one", &*user("one")), ("two", &*user("two"))]
    );
}

#[test]
fn manual_compaction_rejects_a_stale_summary_and_preserves_the_file_on_failure() {
    use crate::{native_admission::RunControl, CompactionSettings};
    use sawyer_ai::providers::faux::{
        faux_assistant_message, faux_text, register_faux_provider, FauxResponseStep,
        RegisterFauxProviderOptions,
    };
    use sawyer_ai::{AssistantMessage, Message, StopReason, UserContent, UserMessage};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sessions");
    let source = temp.path().join("summary.jsonl");
    legacy(&source, "summary");
    let mut bytes = fs::read_to_string(&source).unwrap();
    let answer = Message::Assistant(AssistantMessage {
        api: "openai-completions".into(),
        provider: "openai".into(),
        model: "fixture".into(),
        ..Default::default()
    });
    let user = |s: &str| UserMessage {
        content: UserContent::Text(s.into()),
        timestamp: 1,
    };
    for (id, parent, message) in [
        ("old", None, Message::User(user("old context"))),
        ("keep", Some("old"), answer),
        (
            "latest",
            Some("keep"),
            Message::User(user("protected suffix")),
        ),
    ] {
        let row =
            json!({"type":"message","id":id,"parentId":parent,"timestamp":"t","message":message});
        bytes.push_str(&format!("{row}\n"));
    }
    fs::write(&source, bytes).unwrap();
    let open_session = || run(&root, temp.path(), SessionMode::Resume("summary".into())).unwrap();
    let opened = run(
        &root,
        temp.path(),
        SessionMode::Open(source.to_string_lossy().into_owned()),
    )
    .unwrap();
    opened
        .composition
        .submit_idle_control(RunControl::Steer(user("held outside summary")))
        .unwrap();
    drop(opened);
    let opened = open_session();
    let path = &opened.location.as_ref().unwrap().path;
    let before = fs::read(path).unwrap();
    let held = opened.composition.held_inputs().unwrap();
    assert_eq!(held.ids.len(), 1);

    let provider = register_faux_provider(RegisterFauxProviderOptions::default());
    let config = CompactionSettings {
        keep_recent_tokens: 1,
        ..Default::default()
    };
    let error = AssistantMessage {
        error_message: Some("summary unavailable".into()),
        ..faux_assistant_message(vec![], StopReason::Error)
    };
    provider.set_responses(vec![error.into()]);
    let compact = || {
        block_on(
            opened
                .composition
                .compact_idle(provider.get_model(), &config, None),
        )
    };
    assert!(compact()
        .unwrap_err()
        .to_string()
        .contains("summary unavailable"));
    assert_eq!(fs::read(path).unwrap(), before);

    let concurrent = opened.composition.clone();
    provider.set_responses(vec![FauxResponseStep::Factory(Box::new(
        move |_, context| {
            let sent = serde_json::to_string(&context.messages).unwrap();
            assert!(sent.contains("old context"));
            assert!(!sent.contains("held outside summary"));
            assert!(!sent.contains("protected suffix"));
            concurrent
                .submit_idle_control(RunControl::FollowUp(user("new while summarizing")))
                .unwrap();
            faux_assistant_message(vec![faux_text("stale summary")], StopReason::Stop)
        },
    ))]);
    assert!(compact()
        .unwrap_err()
        .to_string()
        .contains("session changed while compacting"));
    let after = opened.composition.held_inputs().unwrap();
    assert_eq!(after.ids, held.ids);
    assert_eq!(after.checkpoint.messages, held.checkpoint.messages);
    assert_eq!(after.checkpoint.context, held.checkpoint.context);
    assert_eq!(
        after.checkpoint.controls.len(),
        held.checkpoint.controls.len() + 1
    );
    drop(opened);
    let restored = open_session();
    assert_eq!(restored.composition.held_inputs().unwrap().ids.len(), 2);
    assert_eq!(
        restored
            .composition
            .held_inputs()
            .unwrap()
            .checkpoint
            .context,
        held.checkpoint.context
    );
    provider.set_responses(vec![faux_assistant_message(
        vec![faux_text("accepted summary")],
        StopReason::Stop,
    )
    .into()]);
    assert!(block_on(
        restored
            .composition
            .compact_idle(provider.get_model(), &config, None)
    )
    .unwrap()
    .is_some());
    let path = &restored.location.as_ref().unwrap().path;
    let bytes = fs::read(path).unwrap();
    let profile =
        crate::runtime_profile::SawyerProfile::new("test:chat".into(), Default::default());
    let position = sawyer_runtime::repository::file_codec::decode(&bytes, &profile)
        .unwrap()
        .position;
    assert_eq!(
        position.snapshot_bytes, position.valid_bytes,
        "manual compaction must install a snapshot"
    );
    assert!(block_on(
        restored
            .composition
            .compact_idle(provider.get_model(), &config, None)
    )
    .unwrap()
    .is_none());
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn session_tree_shows_each_imported_entry_once_and_separates_archived_input_from_messages() {
    use crate::native_admission::RunControl;
    use sawyer_ai::{UserContent, UserMessage};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sessions");
    let source = temp.path().join("tree.jsonl");
    legacy(&source, "tree");
    let mut text = fs::read_to_string(&source).unwrap();
    for (id, parent) in [
        ("root", None),
        ("left", Some("root")),
        ("right", Some("root")),
    ] {
        let entry = json!({"type":"message", "id":id,"parentId":parent,"timestamp":"t",
            "message":{"role":"user","content":id,"timestamp":1}});
        text.push_str(&format!("{entry}\n"));
    }
    fs::write(&source, text).unwrap();
    let session = run(
        &root,
        temp.path(),
        SessionMode::Open(source.to_string_lossy().into()),
    )
    .unwrap();
    let view = &session.composition;
    let original = view.session_tree().unwrap();
    assert_eq!(original.len(), 1);
    assert_eq!(
        original[0]
            .rows
            .iter()
            .map(|r| (r.preview.as_str(), r.parent, r.head))
            .collect::<Vec<_>>(),
        [
            ("root", None, false),
            ("left", Some(0), false),
            ("right", Some(0), true)
        ]
    );
    view.submit_idle_control(RunControl::FollowUp(UserMessage {
        content: UserContent::Text("λ".repeat(58)),
        timestamp: 2,
    }))
    .unwrap();
    view.clear_history().unwrap();
    view.write_thinking_level_change("high").unwrap();
    let path = session.location.as_ref().unwrap().path.clone();
    let before = fs::read(&path).unwrap();
    let sections = view.session_tree().unwrap();
    assert_eq!(sections.len(), 2);
    let kept = &sections[0];
    assert!(kept.kept && kept.rows.iter().all(|r| !r.head));
    assert_eq!(
        kept.rows
            .iter()
            .map(|r| r.preview.as_str())
            .collect::<Vec<_>>(),
        ["root", "left", "right"]
    );
    assert_eq!(kept.queued, [format!("{}…", "λ".repeat(56))]);
    let active = &sections[1];
    assert!(!active.kept && active.queued.is_empty());
    assert_eq!(active.rows.len(), 1);
    assert_eq!(
        (
            active.rows[0].tag,
            active.rows[0].parent,
            active.rows[0].head
        ),
        ("think", None, true)
    );
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn child_report_survives_disk_reopen_once_with_or_without_a_held_user() {
    use crate::composition::StartOutcome;
    use crate::native_admission::{start_native, HeldAction, RunControl};
    use crate::test_support::host;
    use futures::StreamExt;
    use sawyer_ai::{UserContent, UserMessage};
    use std::sync::Arc;

    let prompt = |text: &str| UserMessage {
        content: UserContent::Text(text.into()),
        timestamp: 17,
    };
    for (with_user, choice) in [
        (false, HeldAction::Refuse),
        (true, HeldAction::Send),
        (true, HeldAction::Drop),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sessions");
        let open_parent = || {
            run(&root, temp.path(), SessionMode::Resume("parent".into()))
                .unwrap()
                .composition
        };
        let parent = open_parent();
        parent.register_background_child("member").unwrap();
        if with_user {
            parent
                .submit_idle_control(RunControl::Steer(prompt("captured user")))
                .unwrap();
        }
        parent
            .deliver_background_children(&["member"], |_| "durable child report".into())
            .unwrap();
        drop(parent);

        let parent = open_parent();
        let provider = Arc::new(host::Provider::default());
        assert_eq!(
            parent.held_listing().unwrap().count(),
            usize::from(with_user)
        );
        assert!(!parent
            .deliver_background_children(&["member"], |_| panic!("redelivery"))
            .unwrap());
        assert!(parent
            .start_after_child(host::configuration(provider.clone()))
            .unwrap()
            .is_none());
        assert!(provider.requests.lock().unwrap().is_empty());
        let StartOutcome::Started { stream, .. } = start_native(
            &parent,
            prompt("explicit prompt"),
            choice,
            host::configuration(provider.clone()),
        )
        .unwrap() else {
            panic!("explicit start");
        };
        let events = block_on(stream.collect::<Vec<_>>());
        let child_events: Vec<_> = events
            .iter()
            .filter_map(|event| {
                let (kind, message) = match event {
                    crate::AgentEvent::MessageStart { message } => ("start", message),
                    crate::AgentEvent::MessageEnd { message } => ("end", message),
                    _ => return None,
                };
                serde_json::to_string(message)
                    .unwrap()
                    .contains("durable child report")
                    .then_some(kind)
            })
            .collect();
        assert_eq!(child_events, ["start", "end"]);
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let messages = serde_json::to_string(&requests[0].messages).unwrap();
        let child = messages.find("durable child report").unwrap();
        assert!(child < messages.find("explicit prompt").unwrap());
        assert_eq!(messages.matches("durable child report").count(), 1);
        if with_user && matches!(choice, HeldAction::Send) {
            assert!(messages.find("captured user").unwrap() < child);
        } else {
            assert!(!messages.contains("captured user"));
        }
        drop(parent);
        let reopened = open_parent();
        assert!(!reopened
            .deliver_background_children(&["member"], |_| panic!("already delivered"))
            .unwrap());
    }
}

#[test]
fn canonical_child_owns_its_identity_and_keeps_parent_header_on_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    let root = temp.path().join("sessions");
    let parent_path = "/foreign/project/.runtime/parent.session";
    let child = block_on(create_child(
        Some(&root),
        &cwd,
        "child",
        Some("parent"),
        Some(parent_path),
        None,
        &settings(),
    ))
    .unwrap();
    let header = child.composition.session_metadata().unwrap().0;
    assert_eq!(header.id, "child");
    assert_eq!(header.parent_id.as_deref(), Some("parent"));
    assert_eq!(header.parent_session_path.as_deref(), Some(parent_path));
    let path = child.location.as_ref().unwrap().path.clone();
    assert_eq!(
        path,
        root.join(location::cwd_segment(&cwd))
            .join("subagents/.runtime/child.session")
    );
    assert!(block_on(open_path(&root, &cwd, &path, &settings())).is_err());
    drop(child);
    assert!(block_on(create_child(
        Some(&root),
        &cwd,
        "child",
        None,
        None,
        None,
        &settings()
    ))
    .is_err());
    let reopened = block_on(open_path(&root, &cwd, &path, &settings())).unwrap();
    assert_eq!(reopened.composition.session_metadata().unwrap().0, header);
    let absent = temp.path().join("absent");
    let ephemeral = block_on(create_child(
        None,
        &absent,
        "volatile",
        None,
        None,
        None,
        &settings(),
    ))
    .unwrap();
    assert_eq!(
        ephemeral.composition.session_metadata().unwrap().0.id,
        "volatile"
    );
    assert!(ephemeral.location.is_none() && !absent.exists());
}

#[test]
fn clear_archives_a_grouped_child_report_and_transfers_only_unrelated_mail() {
    use crate::composition::StartOutcome;
    use crate::native_admission::{start_native, HeldAction};
    use crate::test_support::host;
    use futures::StreamExt;
    use sawyer_runtime::{
        input,
        protocol::{ControlKind, Id},
    };
    use std::sync::Arc;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("sessions");
    let open = || {
        run(&root, temp.path(), SessionMode::Resume("parent".into()))
            .unwrap()
            .composition
    };
    let parent = open();
    for child in ["first", "second", "late"] {
        parent.register_background_child(child).unwrap();
    }
    parent
        .deliver_background_children(&["first", "second"], |_| "ending branch report".into())
        .unwrap();
    parent
        .admit_idle_control(
            Id("mail".into()),
            ControlKind::Observation(
                input::external(
                    Id("mail-message".into()),
                    "another agent".into(),
                    "surviving mail".into(),
                )
                .into(),
            ),
        )
        .unwrap();
    parent.clear_history().unwrap();
    let tree = parent.session_tree().unwrap();
    let kept: Vec<_> = tree
        .iter()
        .filter(|section| section.kept)
        .flat_map(|s| &s.queued)
        .collect();
    assert_eq!(kept, ["ending branch report"]);
    assert!(!parent
        .deliver_background_children(&["first", "second", "late"], |_| panic!("older branch"))
        .unwrap());
    let provider = Arc::new(host::Provider::default());
    assert!(parent
        .start_after_child(host::configuration(provider.clone()))
        .unwrap()
        .is_none());
    let StartOutcome::Started { stream, .. } = start_native(
        &parent,
        sawyer_ai::UserMessage {
            content: sawyer_ai::UserContent::Text("new conversation".into()),
            timestamp: 1,
        },
        HeldAction::Refuse,
        host::configuration(provider.clone()),
    )
    .unwrap() else {
        panic!("start")
    };
    block_on(stream.collect::<Vec<_>>());
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let messages = serde_json::to_string(&requests[0].messages).unwrap();
    assert!(messages.contains("surviving mail") && messages.contains("new conversation"));
    assert!(!messages.contains("ending branch report"));
    drop(parent);
    let reopened = open();
    reopened.clear_history().unwrap();
    let tree = reopened.session_tree().unwrap();
    assert_eq!(
        tree.iter()
            .flat_map(|s| &s.queued)
            .filter(|s| s.as_str() == "ending branch report")
            .count(),
        1
    );
}

#[test]
fn owning_open_recovers_only_its_finished_children_once_without_waking_the_parent() {
    use crate::composition::{Completion, StartOutcome};
    use crate::native_admission::{start_native, HeldAction};
    use crate::test_support::host;
    use futures::StreamExt;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sessions");
    let cwd = dir.path().join("parent-project");
    let open_parent = || run(&root, &cwd, SessionMode::Resume("parent".into())).unwrap();
    let parent = open_parent();
    let location = parent.location.clone().unwrap();
    let create = |id, parent_id| {
        block_on(create_child(
            Some(&root),
            &dir.path().join("different-cwd"),
            id,
            Some(parent_id),
            location.path.to_str(),
            Some(&location.folder),
            &settings(),
        ))
        .unwrap()
    };
    let execute = |session: &OpenedSession, text: &str, provider: &Arc<host::Provider>| {
        let StartOutcome::Started {
            stream, completion, ..
        } = start_native(
            &session.composition,
            sawyer_ai::UserMessage {
                content: sawyer_ai::UserContent::Text(text.to_owned()),
                timestamp: 1,
            },
            HeldAction::Refuse,
            host::configuration(provider.clone()),
        )
        .unwrap()
        else {
            panic!("expected a started run")
        };
        block_on(stream.collect::<Vec<_>>());
        assert_eq!(completion.read(), Completion::CompletedStored);
    };
    let provider = Arc::new(host::Provider::default());
    let first = "eeeeeeeeeeee";
    let second = "aaaaaaaaaaaa";
    let busy = "bbbbbbbbbbbb";
    let foreign = "cccccccccccc";
    let interrupted = "dddddddddddd";
    let missing = "ffffffffffff";
    for id in [first, second, busy, foreign, interrupted, missing] {
        parent
            .composition
            .register_named_child(id, "Scout", "Explore", id, None)
            .unwrap();
    }
    for (id, actual_parent) in [
        (first, "parent"),
        (second, "parent"),
        (foreign, "another-parent"),
    ] {
        let session = create(id, actual_parent);
        execute(&session, "task", &provider);
        if id == first {
            session
                .composition
                .record_child_worktree_note("saved on the child branch")
                .unwrap();
        }
    }
    drop(create(interrupted, "parent"));
    let busy_child = create(busy, "parent");
    execute(&busy_child, "busy task", &provider);
    drop(parent);
    let untouched = fs::read(&location.path).unwrap();
    // A listing or read-only history cannot admit a report.
    ChildHistory::Stored(location.clone()).history().unwrap();
    assert_eq!(fs::read(&location.path).unwrap(), untouched);
    let parent = open_parent();
    assert_eq!(parent.recovery.pending_child_result_count, 1);
    assert_eq!(parent.composition.held_listing().unwrap().count(), 0);
    assert!(!parent
        .composition
        .expects_background_child(interrupted)
        .unwrap());
    assert!(parent.composition.expects_background_child(busy).unwrap());
    assert!(parent
        .composition
        .expects_background_child(missing)
        .unwrap());
    let history = parent.composition.idle_history().unwrap();
    let text = history.pending_child_reports().next().unwrap();
    assert!(text.contains("2 background sub-agents have finished."));
    assert!(text.contains("agent: Scout (Explore)"));
    assert!(text.find(first).unwrap() < text.find(second).unwrap());
    assert_eq!(text.matches("result:\ndone\n").count(), 2);
    assert!(text.contains("done\n\nsaved on the child branch"));
    assert!(!text.contains(foreign) && !text.contains(busy));
    assert!(parent
        .composition
        .start_after_child(host::configuration(provider.clone()))
        .unwrap()
        .is_none());
    let after_first = fs::read(&location.path).unwrap();
    assert_ne!(after_first, untouched);
    let mtime = fs::metadata(&location.path).unwrap().modified().unwrap();
    drop(parent);
    let parent = open_parent();
    assert_eq!(parent.recovery.pending_child_result_count, 1);
    assert_eq!(fs::read(&location.path).unwrap(), after_first);
    assert_eq!(
        fs::metadata(&location.path).unwrap().modified().unwrap(),
        mtime
    );
    drop(parent);
    drop(busy_child);
    let parent = open_parent();
    assert_eq!(parent.recovery.pending_child_result_count, 2);
    assert_eq!(provider.requests.lock().unwrap().len(), 4);
    execute(&parent, "person starts the parent", &provider);
    let req = provider.requests.lock().unwrap();
    let messages = serde_json::to_string(&req.last().unwrap().messages).unwrap();
    assert_eq!(messages.matches("<task-notification>").count(), 2);
    assert!(messages.find(busy).unwrap() < messages.find("person starts the parent").unwrap());
    drop(parent);
    assert_eq!(open_parent().recovery.pending_child_result_count, 0);
}
