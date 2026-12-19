//! Both modes use the selected canonical authority. A damaged image never
//! falls back to a legacy copy or causes a provider request.
use super::server;
use sawyer_runtime_session::location;
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;
#[path = "acp.rs"]
mod acp;

fn session_files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).expect("list session directory") {
            let path = entry.expect("read directory entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext != "lock") {
                let bytes = fs::read(&path).expect("read session file");
                found.insert(path, bytes);
            }
        }
    }
    found
}

fn cli(home: &Path, root: &Path, url: &str, mode: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    if mode == "acp" {
        cmd.arg(mode);
    } else {
        cmd.args(["--mode", mode]);
    }
    cmd.current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", home.join("config"))
        .args([
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", url),
            "--session-dir",
        ])
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in ["PATH", "SystemRoot"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

#[tokio::test]
async fn platform_interactive_refuses_the_selected_authority_before_a_write() {
    let server = server::Server::new("openai-responses", true);
    let home = tempfile::tempdir().unwrap();
    let cwd = super::fixture_cwd(&home);
    let root = cwd.join("sessions");
    let folder = root.join(location::cwd_segment(&cwd));
    let image = location::image_path(&folder, "shared-id");
    fs::create_dir_all(image.parent().unwrap()).unwrap();
    fs::write(&image, b"damaged canonical authority").unwrap();
    // The native filename resolver sees "alias"; the header names shared-id.
    let copy = folder.join("stamp_alias.jsonl");
    fs::write(&copy, b"{\"type\":\"session\",\"version\":3,\"id\":\"shared-id\",\"timestamp\":\"now\",\"cwd\":\".\"}\n").unwrap();
    let other = location::image_path(&root.join("--other--"), "other-id");
    fs::create_dir_all(other.parent().unwrap()).unwrap();
    fs::write(&other, b"also damaged").unwrap();
    let before = session_files(&root);
    let mode = "interactive";
    for selection in [
        vec!["--resume", "shared-id"],
        vec!["--continue"],
        vec!["--session", "shared-"],
        vec!["--session", "other-"],
        vec!["--session", image.to_str().unwrap()],
        vec!["--session", copy.to_str().unwrap()],
    ] {
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            cli(&cwd, &root, &server.url(), mode)
                .args(&selection)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            result.status.code(),
            Some(2),
            "{mode}/{selection:?}: {result:?}"
        );
        assert!(result.stdout.is_empty(), "{mode}/{selection:?}");
        let err = String::from_utf8(result.stderr).unwrap();
        let expected = if selection.contains(&copy.to_str().unwrap()) {
            // The service reports the resolved image. Windows expands the
            // runner's short temp path and quotes the verbatim path for use.
            sawyer_runtime_session::owned::ServiceError::AlreadyImported {
                identity: "shared-id".into(),
                path: image.canonicalize().unwrap(),
            }
            .to_string()
        } else {
            let id = if selection.contains(&"other-") {
                "other-id"
            } else {
                "shared-id"
            };
            format!("invalid session image {id}: stale or invalid operation: unsupported session envelope format")
        };
        assert!(
            err.lines()
                .any(|line| line == format!("sawyer: session: {expected}")),
            "{mode}/{selection:?}: {err}"
        );
        assert_eq!(session_files(&root), before);
    }
    // An exact resume selects the header id. "alias" occurs only in a legacy
    // filename, so this creates a new canonical session with the requested id.
    for id in ["alias", "fresh-id"] {
        let fresh = tokio::time::timeout(
            Duration::from_secs(15),
            cli(&cwd, &root, &server.url(), "interactive")
                .args(["--resume", id])
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(fresh.status.code(), Some(2));
        assert!(String::from_utf8(fresh.stderr)
            .unwrap()
            .contains("interactive mode requires a terminal"));
        assert!(location::image_path(&folder, id).is_file());
        assert_eq!(fs::read(&image).unwrap(), b"damaged canonical authority");
        assert_eq!(fs::read(&copy).unwrap(), before[&copy]);
        assert_eq!(
            session_files(&root)
                .keys()
                .filter(|p| p.extension().is_some_and(|ext| ext == "jsonl"))
                .count(),
            1
        );
    }
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn platform_acp_load_refusal_keeps_current_writable_session() {
    let server = server::Server::new("openai-responses", true);
    let home = tempfile::tempdir().unwrap();
    let cwd = super::fixture_cwd(&home);
    let root = cwd.join("sessions");
    let folder = root.join(location::cwd_segment(&cwd));
    let image = location::image_path(&folder, "other");
    fs::create_dir_all(image.parent().unwrap()).unwrap();
    fs::write(&image, b"canonical authority").unwrap();
    let mut cmd = cli(&cwd, &root, &server.url(), "acp");
    cmd.args(["--resume", "native-id"]);
    let (mut child, mut c) = acp::Client::start(&mut cmd, &cwd, true).await;
    assert_eq!(c.session, "native-id");
    c.send(
        json!("switch"),
        "session/load",
        json!({"sessionId":"other","cwd":cwd,"mcpServers":[]}),
    )
    .await;
    let refusal = c.response(json!("switch")).await;
    assert_eq!(
        refusal["error"]["message"],
        "invalid session image other: unsupported session envelope format"
    );
    c.call(
        "session/set_config_option",
        json!({"sessionId":"native-id","configId":"thinking","value":"high"}),
    )
    .await;
    let loaded = c.open("session/load", Some(json!("native-id"))).await;
    let thinking = loaded["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == "thinking")
        .unwrap();
    assert_eq!(thinking["currentValue"], "high");
    drop(c);
    assert!(tokio::time::timeout(Duration::from_secs(15), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert_eq!(fs::read(image).unwrap(), b"canonical authority");
    assert!(server.requests.lock().unwrap().is_empty());
}
