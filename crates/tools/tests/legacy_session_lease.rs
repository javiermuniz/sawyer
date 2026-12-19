use sawyer_agent::{ReadOnlySession, Session};
use sawyer_tools::{env::LegacySessionEnv, ExecutionEnv, NativeEnv};
use std::io::Read;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

fn child(path: &Path, mode: &str) -> std::process::Child {
    std::process::Command::new(std::env::current_exe().expect("lease test executable"))
        .args(["--exact", "platform_writer_child", "--nocapture"])
        .env("SAWYER_LEASE_TEST_PATH", path)
        .env("SAWYER_LEASE_TEST_MODE", mode)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("spawn lease test process")
}

#[tokio::test]
async fn platform_writer_child() {
    let Some(path) = std::env::var_os("SAWYER_LEASE_TEST_PATH").map(PathBuf::from) else {
        return;
    };
    let env = Arc::new(NativeEnv::new(path.parent().unwrap()));
    let mode = std::env::var("SAWYER_LEASE_TEST_MODE").unwrap();
    let result = Session::open(env, &path).await;
    if mode == "blocked" {
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("open in another process"));
    } else {
        let _session = result.unwrap();
        if mode == "hold" {
            std::fs::write(path.with_extension("ready"), b"ready").unwrap();
            let _ = std::io::stdin().read(&mut [0]);
        }
    }
}

#[tokio::test]
async fn platform_writer_lease_blocks_other_processes_but_not_previews_and_survives_crash() {
    let dir = tempfile::tempdir().unwrap();
    let env = Arc::new(NativeEnv::new(dir.path()));
    let path = dir.path().join("session.jsonl");
    let mut writer = Session::create(env.clone(), &path, ".", "lease", None)
        .await
        .unwrap();
    writer.append_session_name("kept").await.unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(child(&path, "blocked").wait().unwrap().success());
    assert!(Session::create(env.clone(), &path, ".", "overwrite", None)
        .await
        .is_err());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let preview = ReadOnlySession::open(env.clone(), &path).await.unwrap();
    assert_eq!(preview.session_name(), Some("kept"));
    drop(writer);
    assert!(child(&path, "open").wait().unwrap().success());
    // Read-only snapshots hold no lease and cannot be promoted to a writer.
    let mut holder = child(&path, "hold");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !path.with_extension("ready").exists() {
        assert!(
            holder.try_wait().unwrap().is_none(),
            "child exited before locking"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "child failed to acquire lease"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(Session::open(env.clone(), &path).await.is_err());
    holder.kill().unwrap();
    holder.wait().unwrap();
    let mut recovered = Session::open(env, &path).await.unwrap();
    recovered.append_session_name("after crash").await.unwrap();
    assert_eq!(recovered.entries().len(), 2);
    assert!(dir.path().join("session.jsonl.owner.lock").exists());
    assert_eq!(preview.session_name(), Some("kept"));
}

#[tokio::test]
async fn platform_recovery_leases_destination_before_copy_and_releases_the_source_after_success() {
    let dir = tempfile::tempdir().unwrap();
    let env = Arc::new(NativeEnv::new(dir.path()));
    let path = dir.path().join("source.jsonl");
    let source = Session::create(env.clone(), &path, ".", "torn", None)
        .await
        .unwrap();
    drop(source);
    env.append_file(&path, b"{\"type\":").await.unwrap();
    let original = std::fs::read(&path).unwrap();
    let mut source = Session::open(env.clone(), &path).await.unwrap();
    let destination = dir.path().join("recovered.jsonl");
    let competing = env.lease_session(&destination).await.unwrap();
    assert!(source.recover_to(&destination).await.is_err());
    assert!(!destination.exists());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    drop(competing);
    source.recover_to(&destination).await.unwrap();
    assert!(Session::open(env.clone(), &destination).await.is_err());
    assert!(Session::open(env, &path).await.is_ok());
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[cfg(unix)]
#[tokio::test]
async fn platform_directory_and_file_symlinks_share_the_writer_lease() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, dir.path().join("alias")).unwrap();
    let env = Arc::new(NativeEnv::new(dir.path()));
    let writer = Session::create(env.clone(), real.join("s.jsonl"), ".", "aliases", None)
        .await
        .unwrap();
    std::os::unix::fs::symlink(real.join("s.jsonl"), dir.path().join("file.jsonl")).unwrap();
    for path in ["alias/s.jsonl", "file.jsonl", "real/../real/s.jsonl"] {
        assert!(Session::open(env.clone(), path).await.is_err(), "{path}");
    }
    drop(writer);
    assert!(Session::open(env, "alias/s.jsonl").await.is_ok());
}

#[tokio::test]
async fn platform_binding_sync_preserves_live_preview_and_session_file_identity() {
    let directory = tempfile::tempdir().unwrap();
    let env = Arc::new(NativeEnv::new(directory.path()));
    let path = directory.path().join("nested").join("session.jsonl");
    let mut session = Session::create(env.clone(), &path, ".", "binding", None)
        .await
        .unwrap();
    session.set_leaf_id(None).await.unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE, deliberately no delete sharing.
        options.share_mode(0x0000_0003);
    }
    let mut preview = options.open(&path).unwrap();
    #[cfg(unix)]
    let before = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&path).unwrap().ino()
    };
    session.sync_binding(directory.path()).await.unwrap();
    let mut seen = vec![];
    preview.read_to_end(&mut seen).unwrap();
    assert_eq!(seen, bytes);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), before);
    }
    drop(preview);
    drop(session);
    let mut reopened = Session::open(env, &path).await.unwrap();
    reopened.sync_binding(directory.path()).await.unwrap();
}

#[tokio::test]
async fn platform_failed_binding_sync_fences_until_reopen_and_recovery_keeps_source() {
    let directory = tempfile::tempdir().unwrap();
    let env = Arc::new(NativeEnv::new(directory.path()));
    let path = directory.path().join("session.jsonl");
    let mut session = Session::create(env.clone(), &path, ".", "binding", None)
        .await
        .unwrap();
    let moved = directory.path().join("temporarily-moved.jsonl");
    std::fs::rename(&path, &moved).unwrap();
    assert!(session.sync_binding(directory.path()).await.is_err());
    std::fs::rename(&moved, &path).unwrap();
    assert!(session.append_session_name("must refuse").await.is_err());
    assert!(session.sync_binding(directory.path()).await.is_err());
    drop(session);
    env.append_file(&path, b"{\"type\":").await.unwrap();
    let original = std::fs::read(&path).unwrap();
    let mut recovered = Session::open(env, &path).await.unwrap();
    assert!(recovered.sync_binding(directory.path()).await.is_err());
    let copy = directory.path().join("recovered.jsonl");
    recovered.recover_to(&copy).await.unwrap();
    recovered.sync_binding(directory.path()).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(recovered.metadata().id, "binding");
    assert!(std::fs::read(&copy).unwrap().ends_with(b"\n"));
}

#[cfg(unix)]
#[tokio::test]
async fn platform_new_session_chain_sync_failure_fences_binding_until_reopen() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let env = Arc::new(NativeEnv::new(root.path()));
    let path = root.path().join("new/inner/session.jsonl");
    let mut session = Session::create(env.clone(), &path, ".", "new-chain", None)
        .await
        .unwrap();
    let intermediate = root.path().join("new");
    let permissions = std::fs::metadata(&intermediate).unwrap().permissions();
    std::fs::set_permissions(&intermediate, std::fs::Permissions::from_mode(0o311)).unwrap();
    // A root test process can bypass permission bits; the directory-sync seam
    // in the shared crate supplies the deterministic fault on every platform.
    let inaccessible = std::fs::File::open(&intermediate).is_err();
    let result = session.sync_binding(root.path()).await;
    std::fs::set_permissions(&intermediate, permissions).unwrap();
    if inaccessible {
        assert!(result.is_err());
        assert!(session.sync_binding(root.path()).await.is_err());
        assert!(session.append_session_name("must refuse").await.is_err());
    }
    drop(session);
    let mut session = Session::open(env, &path).await.unwrap();
    session.sync_binding(root.path()).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn platform_session_sync_accepts_internal_aliases_and_refuses_escape_from_anchor() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("inside")).unwrap();
    symlink(root.path().join("inside"), root.path().join("alias")).unwrap();
    let env = Arc::new(NativeEnv::new(root.path()));
    let mut inside = Session::create(
        env.clone(),
        root.path().join("alias/session.jsonl"),
        ".",
        "inside",
        None,
    )
    .await
    .unwrap();
    inside.sync_binding(root.path()).await.unwrap();
    symlink(outside.path(), root.path().join("escape")).unwrap();
    let mut escaped = Session::create(
        env,
        root.path().join("escape/session.jsonl"),
        ".",
        "outside",
        None,
    )
    .await
    .unwrap();
    assert!(escaped.sync_binding(root.path()).await.is_err());
    assert!(escaped.append_session_name("must refuse").await.is_err());
}
