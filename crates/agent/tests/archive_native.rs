#![allow(clippy::unwrap_used, clippy::expect_used)]
use sawyer_agent::{runtime_adapter::encode, runtime_archive as archive};
use sawyer_runtime::{
    checkpoint::{Checkpoint, Effect},
    context::ViewKind,
    delta::CheckpointDelta,
    protocol::*,
    repository::{
        envelope::{Body, Envelope, Live, SCHEMA},
        Mode,
    },
};
use serde_json::json;
#[path = "support/archive_fixture.rs"]
mod fixture;
use fixture::Profile;

fn message(id: &str) -> Message {
    encode(
        Id(id.into()),
        &serde_json::from_value(
            json!({"role":"user","timestamp":0,"content":format!("body {id}")}),
        )
        .unwrap(),
    )
    .unwrap()
}
fn initial() -> Checkpoint {
    Checkpoint::new_closed(
        Id("lane".into()),
        "test:chat".into(),
        vec![],
        Limits::default(),
    )
}
fn input(id: &str) -> AdmittedControl {
    AdmittedControl {
        id: Id(id.into()),
        lane: Id("lane".into()),
        scope: "test:chat".into(),
        principal: "operator".into(),
        kind: ControlKind::FollowUp(message(id).into()),
    }
}
fn clear(repo: &sawyer_runtime::repository::Repository, rt: &sawyer_runtime::store::Runtime) {
    repo.edit_prepared(rt, |cp| Ok(archive::prepare(cp, "operator")?))
        .unwrap();
}

#[test]
fn platform_prompts_survive_reopen_without_reactivation_and_old_archives_leave_deltas() {
    let dir = tempfile::tempdir().unwrap();
    let repo = fixture::create(dir.path(), initial());
    let runtime = repo.runtime().unwrap();
    runtime.admit(input("one")).unwrap();
    clear(&repo, &runtime);
    let first = runtime.snapshot().unwrap();
    runtime.admit(input("two")).unwrap();
    clear(&repo, &runtime);
    let second = runtime.snapshot().unwrap();
    let keys = archive::index(&second).unwrap().branches;
    assert_eq!(keys.len(), 2);
    let old = &keys[0].namespace;
    assert!(first.host.as_object().unwrap().records()[old]
        .ptr_eq(&second.host.as_object().unwrap().records()[old]));
    let delta = serde_json::to_value(CheckpointDelta::between(&first, &second).unwrap()).unwrap();
    assert_delta_omits(&delta, old);
    for (entry, id) in keys.iter().zip(["one", "two"]) {
        let b = archive::Branch::decode(&second.host.read_text(&entry.namespace).unwrap().unwrap())
            .unwrap();
        assert!(b.messages.is_empty());
        assert_eq!(b.pending_inputs.len(), 1);
        assert_eq!(b.pending_inputs[0].message, message(id));
    }
    drop(runtime);
    drop(repo);
    let repo = fixture::open(dir.path()).unwrap();
    let runtime = repo.runtime().unwrap();
    assert_eq!(runtime.snapshot().unwrap().host, second.host);
    let reopened = runtime.snapshot().unwrap();
    runtime.admit(input("one")).unwrap();
    runtime.admit(input("two")).unwrap();
    let mut owner = runtime.claim().unwrap();
    assert!(!owner.start_successor().unwrap());
    runtime.admit(input("three")).unwrap();
    assert!(owner.start_successor().unwrap());
    assert!(matches!(owner.advance().unwrap(), Effect::Model { .. }));
    let after = runtime.snapshot().unwrap();
    assert_eq!(after.model_context().to_vec(), vec![message("three")]);
    assert!(reopened.host.as_object().unwrap().records()[old]
        .ptr_eq(&after.host.as_object().unwrap().records()[old]));
    let delta = serde_json::to_value(CheckpointDelta::between(&second, &after).unwrap()).unwrap();
    for entry in &keys {
        assert_delta_omits(&delta, &entry.namespace);
    }
    assert_eq!(archive::index(&after).unwrap().branches, keys);
}

#[test]
fn platform_profile_rejects_damaged_metadata_before_runtime_with_no_write_or_fallback() {
    let mut bads = vec![];
    for value in [
        json!({"records":[],"parents":{"0":null},"timestamps":{}}),
        json!({"records":[],"parents":{},"timestamps":{"0":"bad"}}),
        json!({"records":"wrong","parents":{},"timestamps":{}}),
    ] {
        let mut cp = initial();
        *cp.host.inline_mut(archive::TREE).unwrap() = value;
        bads.push(cp);
    }
    let mut cp = initial();
    *cp.host
        .inline_mut(&archive::namespace(&cp.lane, cp.epoch))
        .unwrap() = json!("collision");
    bads.push(cp);
    for cp in bads {
        let dir = tempfile::tempdir().unwrap();
        let unchecked = fixture::ArchiveProfile {
            validate_archives: false,
        };
        let image = Envelope {
            changed_secs: 0,
            schema: SCHEMA,
            profile: unchecked.format(),
            identity: "chat".into(),
            revision: 1,
            body: Body::Live(Box::new(Live {
                checkpoint: cp.into(),
                display: json!({"id":"chat"}),
            })),
        };
        let bytes = image.encode(&unchecked).unwrap();
        std::fs::create_dir(dir.path().join(".runtime")).unwrap();
        let path = dir.path().join(".runtime/chat.session");
        std::fs::write(&path, &bytes).unwrap();
        // A legacy-looking source must never turn InvalidImage into import.
        let source = dir.path().join("chat.jsonl");
        std::fs::write(&source, b"legacy canary").unwrap();
        assert!(fixture::open(dir.path()).is_err());
        // Inspect the failed image through the explicit-delete entry point,
        // without issuing Delete or granting a Runtime.
        let repo = sawyer_runtime::repository::native::open_for_delete(
            dir.path(),
            std::path::Path::new(""),
            "chat",
            std::sync::Arc::new(fixture::ArchiveProfile {
                validate_archives: true,
            }),
        )
        .unwrap();
        assert_eq!(repo.mode().unwrap(), Mode::InvalidImage);
        assert!(repo.runtime().is_err());
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        assert_eq!(std::fs::read(source).unwrap(), b"legacy canary");
    }
}

#[test]
fn platform_reopen_discards_transient_cache_but_preserve_keeps_durable_context() {
    let dir = tempfile::tempdir().unwrap();
    let mut cp = initial();
    cp.messages = vec![message("old"), message("kept")].into();
    cp.configure_context(vec![message("pinned")], 1).unwrap();
    let c = cp.context.as_mut().unwrap();
    c.frontier = 2;
    c.durable.cut = 1;
    c.durable.summary = vec![message("summary")].into();
    c.view = c.durable.clone();
    c.view.cut = 2;
    c.view.kind = ViewKind::RequestOnly;
    c.prepared = true;
    c.model_request = vec![message("FORBIDDEN_CACHE")].into();
    let repo = fixture::create(dir.path(), cp);
    drop(repo);
    let repo = fixture::open(dir.path()).unwrap();
    let runtime = repo.runtime().unwrap();
    let before = runtime.snapshot().unwrap();
    clear(&repo, &runtime);
    let after = runtime.snapshot().unwrap();
    let entry = &archive::index(&after).unwrap().branches[0];
    let bytes = &after.host.read_text(&entry.namespace).unwrap().unwrap();
    assert!(!bytes.contains("FORBIDDEN_CACHE"));
    let b = archive::Branch::decode(bytes).unwrap();
    assert_eq!(
        b.durable_context().unwrap().to_vec(),
        vec![message("pinned"), message("summary"), message("kept")]
    );
    assert_eq!(b.context.unwrap().durable, before.context.unwrap().durable);
}

fn assert_delta_omits(delta: &serde_json::Value, namespace: &str) {
    // The small index legitimately mentions an older namespace. Only an actual
    // namespace replacement would repeat its payload in a delta.
    for pair in delta["host"]["Namespaces"].as_array().into_iter().flatten() {
        assert_ne!(pair[0].as_str(), Some(namespace));
    }
    assert!(delta["host"].get("Replace").is_none());
}

#[test]
fn platform_review42_invalid_tree_commit_refuses_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let repo = fixture::create(dir.path(), initial());
    let runtime = repo.runtime().unwrap();
    let before = runtime.snapshot().unwrap();
    let path = dir.path().join(".runtime/chat.session");
    let bytes = std::fs::read(&path).unwrap();
    let result = runtime.transaction(|cp| {
        *cp.host.inline_mut(archive::TREE).unwrap() =
            json!({"records":[],"parents":{"0":null},"timestamps":{}});
        Ok(())
    });
    assert!(result.is_err(), "invalid TREE reached the store");
    assert!(
        runtime.fenced(),
        "a failed store commit retires this Runtime"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    drop(runtime);
    drop(repo);
    let repo = fixture::open(dir.path()).unwrap();
    let runtime = repo.runtime().unwrap();
    assert_eq!(runtime.snapshot().unwrap(), before);
    runtime.admit(input("still-usable")).unwrap();
}

fn reject_archive_change(drop_branch: bool) {
    let dir = tempfile::tempdir().unwrap();
    let repo = fixture::create(dir.path(), initial());
    let runtime = repo.runtime().unwrap();
    runtime.admit(input("kept")).unwrap();
    clear(&repo, &runtime);
    let before = runtime.snapshot().unwrap();
    let path = dir.path().join(".runtime/chat.session");
    let bytes = std::fs::read(&path).unwrap();
    let result = runtime.transaction(|cp| {
        let mut index = archive::index(cp).unwrap();
        let key = index.branches[0].namespace.clone();
        if drop_branch {
            index.branches.clear();
            cp.host.as_object_mut().unwrap().remove(&key);
            *cp.host.inline_mut(archive::INDEX).unwrap() = serde_json::to_value(index).unwrap();
        } else {
            cp.host
                .as_object_mut()
                .unwrap()
                .insert(key, json!("replaced kept branch"));
        }
        Ok(())
    });
    assert!(result.is_err(), "kept branch was changed by a host commit");
    assert!(runtime.fenced());
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    drop(runtime);
    drop(repo);
    let repo = fixture::open(dir.path()).unwrap();
    assert_eq!(repo.runtime().unwrap().snapshot().unwrap(), before);
}

#[test]
fn platform_review44_drop_kept_branch_refuses() {
    reject_archive_change(true);
}
#[test]
fn platform_review44_replace_kept_branch_refuses() {
    reject_archive_change(false);
}
