//! Check the lifecycle operations that do not depend on an editor UI.
#[path = "support/acp.rs"]
mod acp;
#[allow(dead_code)]
#[path = "support/headless_provider.rs"]
mod provider;
use serde_json::{json, Value};
use tokio::process::Command;

#[tokio::test]
async fn platform_fork_is_active_and_logout_requires_authentication() {
    let home = tempfile::tempdir().unwrap();
    let cwd = home.path();
    let fake = provider::Server::new("openai-completions", true);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.current_dir(cwd)
        .env("SAWYER_CONFIG_DIR", cwd)
        .env("SAWYER_SESSION_DIR", cwd.join("sessions"))
        .args([
            "acp",
            "--no-tools",
            "--no-skills",
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", fake.url()),
        ]);
    let (_child, mut c) = acp::Client::start(&mut cmd, cwd, true).await;
    let source = c.session.clone();
    c.prompt(json!(1), "source prompt", None).await;
    c.finish(json!(1), "end_turn").await;
    let fork = c
        .call(
            "session/fork",
            json!({"sessionId":source,"cwd":cwd,"mcpServers":[]}),
        )
        .await["sessionId"]
        .clone();
    assert!(fork.is_string());
    assert_ne!(fork, source);
    c.session = fork;
    c.prompt(json!(2), "fork prompt", None).await;
    c.finish(json!(2), "end_turn").await;
    for (id, count) in [(&c.session, 4), (&source, 2)] {
        let id = id.as_str().unwrap();
        // ACP uses the workspace path from the request, including any alias.
        let file = sawyer_runtime_session::transcript::session_file(&cwd.join("sessions"), cwd, id);
        let history = sawyer_runtime_session::transcript::read(&file, id)
            .unwrap_or_else(|err| panic!("read session {}: {err:?}", file.display()));
        assert_eq!(history.visible.messages.len(), count);
    }
    c.call("logout", json!({})).await;
    c.send(json!(3), "session/new", json!({"cwd":cwd,"mcpServers":[]}))
        .await;
    assert_eq!(c.response(json!(3)).await["error"]["code"], -32000);
    c.call("authenticate", json!({"methodId":"provider"})).await;
    assert_eq!(
        c.call("session/list", json!({"cwd":cwd})).await["sessions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn platform_recovery_names_unknown_outcome_before_any_provider_request() {
    let home = tempfile::tempdir().unwrap();
    let cwd = home.path().canonicalize().unwrap();
    let root = cwd.join("sessions");
    let image = sawyer_runtime_session::location::image_path(
        &root.join(sawyer_runtime_session::location::cwd_segment(&cwd)),
        "composition",
    );
    std::fs::create_dir_all(image.parent().unwrap()).unwrap();
    std::fs::write(&image, include_bytes!("fixtures/held/unknown-held.session")).unwrap();
    let fake = provider::Server::new("openai-completions", true);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.current_dir(&cwd)
        .env("SAWYER_CONFIG_DIR", &cwd)
        .env("SAWYER_SESSION_DIR", root)
        .args([
            "acp",
            "--no-tools",
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", fake.url()),
        ]);
    let (_child, mut c, _) =
        acp::Client::initialize(&mut cmd, &cwd, json!({"_meta":{"dev.sawyer/host":1}})).await;
    c.open("session/resume", Some(json!("composition"))).await;
    loop {
        let v = c.read().await;
        if v["method"] == "_dev.sawyer/event"
            && v["params"]["event"]["type"] == "tool_recovery_required"
        {
            assert_eq!(v["params"]["event"]["toolCallId"], "unknown");
            assert_eq!(v["params"]["runId"], Value::Null);
            break;
        }
    }
    c.prompt(json!(4), "do not retry", Some(json!("drop")))
        .await;
    assert!(c.response(json!(4)).await["error"]["message"]
        .as_str()
        .unwrap()
        .contains("unknown"));
    assert!(fake.requests.lock().unwrap().is_empty());
}
