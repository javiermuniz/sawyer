//! Exercise the public JSON-lines protocol while the provider holds the first turn.
#[allow(dead_code)]
#[path = "support/headless_provider.rs"]
mod provider;

use serde_json::{json, Value};
use std::{process::Stdio, sync::mpsc, time::Duration};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(10);

#[path = "support/acp.rs"]
mod acp;
use acp::Client;
async fn crash_fixture(child: &mut Child) {
    let id = child.id().expect("fixture PID");
    #[cfg(unix)]
    {
        // The test starts this fixture in its own process group.
        assert_eq!(unsafe { libc::kill(-(id as i32), libc::SIGKILL) }, 0);
    }
    #[cfg(windows)]
    assert!(Command::new("taskkill")
        .args(["/T", "/F", "/PID", &id.to_string()])
        .status()
        .await
        .expect("run taskkill on the fixture process tree")
        .success());
    assert!(!child
        .wait()
        .await
        .expect("wait for fixture crash")
        .success());
}

async fn start_acp(home: &std::path::Path, url: &str) -> (Child, Client) {
    start_acp_with(home, url, &[]).await
}

async fn start_acp_with(home: &std::path::Path, url: &str, extra: &[&str]) -> (Child, Client) {
    let mut args = vec!["--no-tools"];
    args.extend_from_slice(extra);
    start_acp_tools(home, url, &args).await
}

/// Start with no tool option of its own: `extra` selects the tools.
async fn start_acp_tools(home: &std::path::Path, url: &str, extra: &[&str]) -> (Child, Client) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    command
        .env_clear()
        // Winsock needs the system directory in an otherwise clean environment.
        .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", home)
        .env("SAWYER_SESSION_DIR", home.join("sessions"))
        .current_dir(home)
        .args([
            "acp",
            "--model-catalog-url",
            &format!("{url}/agent/model-catalog"),
            "--no-context-files",
            "--no-skills",
        ])
        .args(extra);
    #[cfg(unix)]
    command.process_group(0);
    Client::start(&mut command, home, true).await
}

fn user_turns(requests: &[provider::Request]) -> Vec<Vec<&str>> {
    requests
        .iter()
        .map(|request| {
            request.body["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .filter(|m| m["role"] == "user")
                .map(|m| {
                    let content = &m["content"];
                    content
                        .as_str()
                        .or_else(|| content[0]["text"].as_str())
                        .expect("user text")
                })
                .collect()
        })
        .collect()
}

#[tokio::test]
async fn platform_acp_accepts_live_controls_and_orders_their_provider_messages() {
    let (entered, mut at_provider) = tokio::sync::mpsc::unbounded_channel();
    let (release, held) = mpsc::channel();
    let provider = provider::Server::with_completion("openai-completions", move |round| {
        if round == 1 {
            entered.send(()).expect("report first request");
            held.recv_timeout(WAIT).expect("release first answer");
        }
        true
    });
    let home = tempfile::tempdir().expect("create isolated home");
    let (mut child, mut c) = start_acp(home.path(), &provider.url()).await;
    c.prompt(json!("p"), "first", None).await;
    timeout(WAIT, at_provider.recv()).await.unwrap().unwrap();
    let first = loop {
        let row = c.read().await;
        if row["method"] == "_dev.sawyer/event" {
            assert_eq!(row["params"]["event"]["type"], "agent_start");
            break row["params"]["runId"].clone();
        }
    };
    for (name, params) in [
        ("steer_current", json!({"message":"steering","runId":first})),
        ("follow_up", json!({"message":"follow-up"})),
    ] {
        c.host_send(json!(name), name, params).await;
        loop {
            let row = c.next_host_row(&json!("p")).await;
            if row.get("id").is_some() {
                assert_eq!(row["id"], name);
                assert_eq!(row["result"], json!({}), "{row}");
                break;
            }
            assert_ne!(row["type"], "agent_end");
        }
    }
    release.send(()).unwrap();
    let events = c.finish(json!("p"), "end_turn").await;
    assert!(events.iter().any(|e| e["type"] == "message_update"));
    assert_eq!(
        events.iter().filter(|e| e["type"] == "message_end").count(),
        3
    );
    assert!(events.iter().any(|e| e["type"] == "agent_end"));
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .expect("ACP exit deadline")
        .expect("ACP exit")
        .success());

    let requests = provider.requests.lock().expect("provider requests");
    assert_eq!(
        user_turns(&requests),
        [
            vec!["first"],
            vec!["first", "steering"],
            vec!["first", "steering", "follow-up"],
        ]
    );
}

#[tokio::test]
async fn platform_idle_acp_inputs_wait_for_an_explicit_prompt() {
    let provider = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let (mut child, mut c) = start_acp(home.path(), &provider.url()).await;
    c.host_send(
        json!("late"),
        "steer_current",
        json!({"runId":"old","message":"stale"}),
    )
    .await;
    assert!(c.response(json!("late")).await["error"].is_object());
    c.host("follow_up", json!({"message":"idle follow-up"}))
        .await;
    c.cancel().await;
    c.call("session/list", json!({"cwd":home.path()})).await;
    assert!(provider.requests.lock().unwrap().is_empty());
    c.prompt(json!("go"), "new prompt", None).await;
    c.finish(json!("go"), "end_turn").await;
    assert_eq!(
        user_turns(&provider.requests.lock().unwrap()),
        [vec!["new prompt"], vec!["new prompt", "idle follow-up"]]
    );
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

#[tokio::test]
async fn platform_acp_temporary_conversations_have_separate_cache_keys_and_no_history() {
    let provider = provider::Server::new("openai-responses", true);
    let home = tempfile::tempdir().unwrap();
    let (mut child, mut c) = start_acp_with(home.path(), &provider.url(), &["--no-session"]).await;
    for i in 0..3 {
        if i == 2 {
            c.open("session/new", None).await;
        }
        c.prompt(json!(i), "hello", None).await;
        c.finish(json!(i), "end_turn").await;
        assert!(!native_path(home.path(), &c.session).exists());
    }
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    let requests = provider.requests.lock().unwrap();
    let keys: Vec<_> = requests
        .iter()
        .map(|r| r.body["prompt_cache_key"].as_str().unwrap())
        .collect();
    assert_eq!(keys.len(), 3);
    assert!(keys.iter().all(|key| !key.is_empty()));
    assert_eq!(keys[0], keys[1]);
    assert_ne!(keys[0], keys[2]);
}

#[tokio::test]
async fn platform_acp_exact_resume_overrides_temporary_mode_only_for_the_selected_session() {
    let provider = provider::Server::new("openai-responses", true);
    let home = tempfile::tempdir().unwrap();
    let (mut child, mut c) = start_acp_with(
        home.path(),
        &provider.url(),
        &["--no-session", "--resume", "selected"],
    )
    .await;
    assert_eq!(c.session, "selected");
    assert!(native_path(home.path(), &c.session).exists());
    c.open("session/new", None).await;
    assert_ne!(c.session, "selected");
    assert!(!native_path(home.path(), &c.session).exists());
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

#[tokio::test]
async fn platform_acp_switch_restores_session_choices_without_overwriting_global_settings() {
    let provider = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let global = home.path().join("settings.json");
    let preferences = br#"{"defaultThinkingLevel":"low","defaultModel":"fixture"}"#;
    std::fs::write(&global, preferences).unwrap();
    let (mut child, mut c) = start_acp(home.path(), &provider.url()).await;
    let first = c.session.clone();
    let path = native_path(home.path(), &first);
    for (config, value) in [("model", "fixture"), ("thinking", "high")] {
        c.call(
            "session/set_config_option",
            json!({"sessionId":c.session,"configId":config,"value":value}),
        )
        .await;
    }
    c.open("session/new", None).await;
    c.call(
        "session/set_config_option",
        json!({"sessionId":c.session,"configId":"thinking","value":"off"}),
    )
    .await;
    let before = std::fs::read(&path).unwrap();
    assert_eq!(std::fs::read(&global).unwrap(), preferences);
    let loaded = c.open("session/load", Some(first)).await;
    for (id, value) in [("model", "fixture"), ("thinking", "high")] {
        let option = loaded["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["id"] == id)
            .unwrap();
        assert_eq!(option["currentValue"], value);
    }
    assert_eq!(std::fs::read(global).unwrap(), preferences);
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert!(provider.requests.lock().unwrap().is_empty());
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

fn seed_path(home: &std::path::Path, id: &str) -> std::path::PathBuf {
    let dir = home
        .join("sessions")
        .join(sawyer_runtime_session::location::cwd_segment(home));
    std::fs::create_dir_all(&dir).expect("create fixture directory");
    dir.join(format!("{id}.jsonl"))
}
fn native_path(cwd: &std::path::Path, id: &Value) -> std::path::PathBuf {
    sawyer_runtime_session::transcript::session_file(
        &cwd.join("sessions"),
        cwd,
        id.as_str().expect("session ID"),
    )
}

fn history(cwd: &std::path::Path, id: &Value) -> sawyer_runtime_session::transcript::Visible {
    sawyer_runtime_session::transcript::read(
        &native_path(cwd, id),
        id.as_str().expect("session ID"),
    )
    .expect("read stored conversation")
    .visible
}

fn seed_compaction(home: &std::path::Path) {
    let timestamp = "2026-01-01T00:00:00Z";
    let path = seed_path(home, "tracked");
    let header =
        json!({"type":"session","version":3,"id":"tracked","timestamp":timestamp,"cwd":home});
    let calls = [("read", "/original.rs"), ("edit", "/modified.rs")];
    let blocks: Vec<_> = calls.iter().map(|(name, path)| {
        json!({"type":"toolCall","id":name,"name":name,"arguments":{"path":path}})
    }).collect();
    let mut messages = vec![
        json!({"role":"user","content":"old material ".repeat(2000),"timestamp":1}),
        json!({"role":"assistant","api":"openai-completions","provider":"openai","model":"fixture",
            "content":blocks, "usage":sawyer_ai::Usage::default(), "stopReason":"toolUse","timestamp":2}),
    ];
    for (name, _) in calls {
        messages.push(
            json!({"role":"toolResult","toolCallId":name,"toolName":name,
            "content":[{"type":"text","text":"done"}],"isError":false,"timestamp":3}),
        );
    }
    messages.push(json!({"role":"assistant","api":"openai-completions","provider":"openai",
        "model":"fixture","content":[{"type":"text","text":"retained answer ".repeat(6000)}],"usage":sawyer_ai::Usage {total_tokens:60002, ..Default::default()},"stopReason":"stop","timestamp":4}));
    let mut seed = format!("{header}\n");
    for (i, message) in messages.into_iter().enumerate() {
        let entry = json!({"type":"message","id":i.to_string(),"parentId":i.checked_sub(1).map(|n| n.to_string()),"timestamp":timestamp,"message":message});
        seed.push_str(&format!("{entry}\n"));
    }
    std::fs::write(&path, seed).expect("write imported history");
}

#[tokio::test]
async fn platform_editor_compact_prompt_preserves_summary_after_reopen() {
    let home = tempfile::tempdir().unwrap();
    seed_compaction(home.path());
    let provider = provider::Server::new("openai-completions", true);
    let (_child, mut c) = start_acp(home.path(), &provider.url()).await;
    let id = json!("tracked");
    c.open("session/load", Some(id.clone())).await;
    c.prompt(json!(1), "/compact Keep the file names.", None)
        .await;
    assert_eq!(
        c.response(json!(1)).await["result"]["stopReason"],
        "end_turn"
    );
    c.open("session/load", Some(id.clone())).await;
    let stored = history(home.path(), &id);
    assert!(json!(stored.summary)
        .to_string()
        .contains("visible partial"));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].body["messages"]
        .to_string()
        .contains("Keep the file names."));
}

#[tokio::test]
async fn platform_acp_crash_during_auto_compaction_keeps_history_and_follow_up() {
    let home = tempfile::tempdir().unwrap();
    seed_compaction(home.path());
    let (entered, mut at_summary) = tokio::sync::mpsc::unbounded_channel();
    let (release, held) = mpsc::channel();
    let provider = provider::Server::with_reply("openai-completions", "fixture", move |round| {
        if round == 1 {
            entered.send(()).unwrap();
            held.recv_timeout(WAIT).unwrap();
            // The crash closed this socket. Keep the provider available for the reopened worker.
            None
        } else {
            Some(true)
        }
    });
    let id = json!("tracked");
    let (mut child, mut c) = start_acp(home.path(), &provider.url()).await;
    c.open("session/load", Some(id.clone())).await;
    let old = json!(history(home.path(), &id).messages);
    c.host("follow_up", json!({"message":"queued at crash"}))
        .await;
    c.prompt(json!(1), "interrupted prompt", None).await;
    timeout(WAIT, at_summary.recv()).await.unwrap().unwrap();
    crash_fixture(&mut child).await;
    release.send(()).unwrap();
    let (_child, mut c) = start_acp(home.path(), &provider.url()).await;
    c.open("session/load", Some(id.clone())).await;
    let reopened = history(home.path(), &id);
    assert!(reopened.summary.is_empty());
    assert!(json!(reopened.messages)
        .as_array()
        .unwrap()
        .starts_with(old.as_array().unwrap()));
    c.prompt(json!(2), "must refuse", None).await;
    assert!(c.response(json!(2)).await["error"]["message"]
        .as_str()
        .unwrap()
        .contains("heldInputs"));
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    c.host("set_auto_compaction", json!({"enabled":false}))
        .await;
    c.prompt(json!(3), "continue", Some(json!("send"))).await;
    c.finish(json!(3), "end_turn").await;
    assert!(user_turns(&provider.requests.lock().unwrap()[1..])
        .last()
        .unwrap()
        .contains(&"queued at crash"));
}

#[tokio::test]
async fn platform_acp_auto_compaction_keeps_file_operations_across_a_second_summary_and_reopen() {
    let provider = provider::Server::with_sse("openai-completions", "fixture", |_| {
        let chunk = json!({"id":"usage","choices":[{"index":0,"delta":{"content":"visible partial"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":60000,"completion_tokens":2,"total_tokens":60002}});
        Some(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    });
    let home = tempfile::tempdir().unwrap();
    seed_compaction(home.path());
    let id = json!("tracked");
    let mut after = None;
    for turn in 0..=2 {
        let (mut child, mut c) = start_acp(home.path(), &provider.url()).await;
        c.open("session/load", Some(id.clone())).await;
        if let Some(previous) = &after {
            assert_eq!(&json!(history(home.path(), &id).summary), previous);
        }
        c.host("set_auto_compaction", json!({"enabled":turn < 2}))
            .await;
        if turn < 2 {
            let text = format!("turn-{turn} {}", "long question ".repeat(3000));
            c.prompt(json!("turn"), &text, None).await;
            let mut compactions = Vec::new();
            for event in c.finish(json!("turn"), "end_turn").await {
                match event["type"].as_str() {
                    Some("compaction_start") => {
                        assert_eq!(event["overflow"], false);
                        compactions.push("start");
                    }
                    Some("compaction") => compactions.push("done"),
                    Some("run_error" | "compaction_failed") => panic!("{event}"),
                    _ => {}
                }
            }
            assert_eq!(
                compactions,
                ["start", "done"],
                "compaction events in turn {turn}"
            );
            let stored = json!(history(home.path(), &id).summary);
            let summary = stored[0]["content"].as_str().expect("summary");
            assert!(
                summary.contains("<read-files>\n/original.rs\n</read-files>"),
                "{summary}"
            );
            assert!(
                summary.contains("<modified-files>\n/modified.rs\n</modified-files>"),
                "{summary}"
            );
            after = Some(stored);
        } else {
            c.prompt(json!("disabled"), "no compaction", None).await;
            let events = c.finish(json!("disabled"), "end_turn").await;
            assert!(!events.iter().any(|e| matches!(
                e["type"].as_str(),
                Some("compaction_start" | "compaction" | "compaction_failed")
            )));
        }
        drop(c);
        assert!(timeout(WAIT, child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
    }
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 5, "two summaries and three prompts");
    let repeated = requests[2].body["messages"].to_string();
    assert!(repeated.contains("<previous-summary>") && repeated.contains("/original.rs"));
}

#[tokio::test]
async fn platform_acp_acknowledged_follow_up_stays_with_its_session_after_switch_and_restart() {
    let provider = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let (mut child, mut c) = start_acp(home.path(), &provider.url()).await;
    c.open("session/new", None).await;
    let original = c.session.clone();
    c.host("follow_up", json!({"message":"queued on original"}))
        .await;
    c.open("session/new", None).await;
    let second = c.session.clone();
    assert_ne!(second, original);
    c.host("follow_up", json!({"message":"queued on second"}))
        .await;
    c.open("session/load", Some(original.clone())).await;
    crash_fixture(&mut child).await;
    let (mut child, mut c) = start_acp(home.path(), &provider.url()).await;
    for (id, expected) in [
        (second, "queued on second"),
        (original, "queued on original"),
    ] {
        c.open("session/resume", Some(id)).await;
        let before = provider.requests.lock().unwrap().len();
        c.prompt(json!("plain"), "do not start", None).await;
        assert!(c.response(json!("plain")).await["error"]["message"]
            .as_str()
            .unwrap()
            .contains("heldInputs"));
        assert_eq!(provider.requests.lock().unwrap().len(), before);
        c.prompt(json!("release"), "go", Some(json!("send"))).await;
        c.finish(json!("release"), "end_turn").await;
        assert_eq!(
            user_turns(&provider.requests.lock().unwrap()[before..]),
            [vec![expected, "go"]]
        );
    }
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

#[tokio::test]
async fn platform_acp_held_choice_releases_only_inputs_from_the_reopened_session() {
    let provider = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let (mut child, mut c) = start_acp(home.path(), &provider.url()).await;
    for choice in ["send", "drop"] {
        c.open("session/new", None).await;
        let id = c.session.clone();
        c.host(
            "follow_up",
            json!({"message":"held follow","images":[
                {"mimeType":"image/png","data":"cG5n"},
                {"mimeType":"image/jpeg","data":"anBlZw=="}
            ]}),
        )
        .await;
        c.open("session/new", None).await;
        c.open("session/load", Some(id)).await;
        c.host("follow_up", json!({"message":"later follow"})).await;
        let count = provider.requests.lock().unwrap().len();
        let file = native_path(home.path(), &c.session);
        let before = std::fs::read(&file).unwrap();
        for invalid in [json!("invalid"), Value::Null] {
            c.prompt(json!("invalid"), "never admitted", Some(invalid))
                .await;
            assert!(c.response(json!("invalid")).await["error"].is_object());
        }
        c.prompt(json!("refused"), "never admitted", None).await;
        assert!(c.response(json!("refused")).await["error"]["message"]
            .as_str()
            .unwrap()
            .contains("heldInputs"));
        assert_eq!(provider.requests.lock().unwrap().len(), count);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        c.prompt(json!("prompt"), "new prompt", Some(json!(choice)))
            .await;
        c.finish(json!("prompt"), "end_turn").await;
        {
            let requests = provider.requests.lock().unwrap();
            let turns = user_turns(&requests[count..]);
            let mut first = if choice == "send" {
                vec!["held follow"]
            } else {
                Vec::new()
            };
            first.push("new prompt");
            let mut second = first.clone();
            second.push("later follow");
            assert_eq!(turns, vec![first, second]);
            let image_parts: Vec<_> = requests[count].body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| m["content"].as_array())
                .flatten()
                .filter_map(|part| part["image_url"]["url"].as_str())
                .collect();
            if choice == "send" {
                assert_eq!(
                    image_parts,
                    [
                        "data:image/png;base64,cG5n",
                        "data:image/jpeg;base64,anBlZw=="
                    ]
                );
            } else {
                assert!(image_parts.is_empty());
            }
        }
        c.prompt(json!("prompt"), "empty held list", Some(json!(choice)))
            .await;
        c.finish(json!("prompt"), "end_turn").await;
        assert_eq!(provider.requests.lock().unwrap().len(), count + 3);
    }
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

#[cfg(target_os = "linux")]
#[test]
fn platform_acp_write_failures_distinguish_saved_prompt_bound_stream_and_owner_release() {
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let output = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/acp_write_failure.py"
        ))
        .arg(env!("CARGO_BIN_EXE_sawyer"))
        .arg(temp.path())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn texts(messages: &Value) -> Vec<String> {
    messages
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| {
            let content = &m["content"];
            let text = content.as_str().map(str::to_owned).unwrap_or_else(|| {
                content
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block["text"].as_str())
                    .collect()
            });
            format!("{}: {text}", m["role"].as_str().unwrap_or("?"))
        })
        .collect()
}

#[tokio::test]
async fn platform_acp_regenerate_and_clear_context_keep_the_session_valid_across_reopen() {
    let provider = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let sessions = home.path().join("sessions");
    // The host names the working folder, so it finds the session file
    // under the same name. Without `--cwd`, the system's name can differ.
    let cwd = home.path().to_str().unwrap();
    let args = [
        "--cwd",
        cwd,
        "--session-dir",
        sessions.to_str().unwrap(),
        "--resume",
        "11111111-2222-4333-8444-555555555555",
    ];
    let (mut child, mut c) = start_acp_with(home.path(), &provider.url(), &args).await;

    // Nothing to answer again in an empty session.
    c.host_send(json!("early"), "regenerate", json!({})).await;
    assert!(c.response(json!("early")).await["error"].is_object());
    c.prompt(json!("p"), "question", None).await;
    assert!(c
        .finish(json!("p"), "end_turn")
        .await
        .iter()
        .any(|e| e["type"] == "message_update"));
    c.host_send(json!("r"), "regenerate", json!({})).await;
    c.finish(json!("r"), "end_turn").await;
    assert_eq!(
        texts(&json!(history(home.path(), &c.session).messages)),
        ["user: question", "assistant: visible partial"]
    );

    let cleared = c.host("clear_context", json!({})).await;
    assert_eq!(cleared["messageCount"], 0);
    assert!(texts(&json!(history(home.path(), &c.session).messages)).is_empty());

    c.prompt(json!("q"), "after", None).await;
    c.finish(json!("q"), "end_turn").await;
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());

    {
        let requests = provider.requests.lock().unwrap();
        let roles = |request: &provider::Request| -> Vec<String> {
            request.body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] != "system")
                .map(|m| m["role"].as_str().unwrap().to_owned())
                .collect()
        };
        let models: Vec<_> = requests
            .iter()
            .filter(|r| r.path.ends_with("/chat/completions"))
            .collect();
        assert_eq!(models.len(), 3);
        // The regenerate asks with the question only: the old answer is gone.
        assert_eq!(roles(models[1]), ["user"]);
        assert_eq!(
            user_turns(std::slice::from_ref(models[1])),
            [vec!["question"]]
        );
        // After the clear, the model sees only the new input.
        assert_eq!(user_turns(std::slice::from_ref(models[2])), [vec!["after"]]);
    }

    // A host reads the same file with no process: the current branch, and
    // the two branches that the edits kept, oldest first.
    {
        use sawyer_runtime_session::transcript::{self, Message};
        let file = transcript::session_file(
            &sessions,
            home.path(),
            "11111111-2222-4333-8444-555555555555",
        );
        let read = transcript::read(&file, "11111111-2222-4333-8444-555555555555").unwrap();
        let roles = |messages: &[Message]| -> Vec<&'static str> {
            messages
                .iter()
                .map(|message| match message {
                    Message::User(_) => "user",
                    Message::Assistant(_) => "assistant",
                    Message::ToolResult(_) => "tool",
                    _ => "other",
                })
                .collect()
        };
        assert_eq!(read.id, "11111111-2222-4333-8444-555555555555");
        assert_eq!(roles(&read.visible.messages), ["user", "assistant"]);
        assert!(read.visible.summary.is_empty());
        assert_eq!(read.kept.len(), 2);
        assert!(read.kept[0].epoch < read.kept[1].epoch);
        assert!(read.kept[1].epoch < read.epoch);
        for branch in &read.kept {
            assert_eq!(roles(&branch.visible.messages), ["user", "assistant"]);
        }
        let missing = transcript::read(&file.with_extension("none"), "x");
        assert!(matches!(missing, Err(transcript::TranscriptError::Absent)));
    }

    // The session file holds both edits and opens again.
    let (_child, c) = start_acp_with(home.path(), &provider.url(), &args).await;
    assert_eq!(
        texts(&json!(history(home.path(), &c.session).messages)),
        ["user: after", "assistant: visible partial"]
    );
}

fn bash_call(id: &str, command: &str) -> String {
    let arguments = json!({ "command": command, "description": "write a file" }).to_string();
    let call = json!({"index":0,"id":id,"type":"function","function":{"name":"bash","arguments":arguments}});
    let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

#[tokio::test]
async fn platform_acp_standard_permissions_and_cancellation() {
    let server = provider::Server::with_sse("openai-completions", "fixture", |round| {
        Some(match round {
            1 => bash_call("denied", "echo denied > denied.txt"),
            3 => bash_call("allowed", "echo allowed > allowed.txt"),
            5 => bash_call("aborted", "echo aborted > aborted.txt"),
            _ => provider::response("openai-completions", true),
        })
    });
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    command
        .env_clear()
        .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("SAWYER_CONFIG_DIR", home.path())
        .args([
            "acp",
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", server.url()),
            "--tools",
            "bash",
            "--no-context-files",
            "--no-skills",
        ]);
    let (mut child, mut c) = Client::start(&mut command, home.path(), false).await;
    for (index, name, kind) in [
        (1, "denied", "reject_once"),
        (2, "allowed", "allow_once"),
        (3, "aborted", "cancelled"),
    ] {
        c.prompt(json!(index), "go", None).await;
        let asked = loop {
            let row = c.read().await;
            assert_eq!(row["params"]["sessionId"], c.session, "{row}");
            match row["method"].as_str() {
                Some("session/request_permission") => break row,
                Some("session/update") => {}
                _ => panic!("unexpected ACP message: {row}"),
            }
        };
        let call = &asked["params"]["toolCall"];
        assert_eq!(call["toolCallId"], name);
        assert_eq!(
            call["rawInput"]["command"],
            format!("echo {name} > {name}.txt")
        );
        let path = home.path().join(format!("{name}.txt"));
        assert!(!path.exists());
        let options = asked["params"]["options"].as_array().unwrap();
        let option = |kind| options.iter().find(|o| o["kind"] == kind).unwrap()["optionId"].clone();
        let reply = |id: Value, kind| json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"selected","optionId":option(kind)}}});
        if kind == "cancelled" {
            c.cancel().await;
        } else {
            if name == "denied" {
                c.write(reply(json!("unrelated-permission"), "allow_once"))
                    .await;
            }
            c.write(reply(asked["id"].clone(), kind)).await;
        }
        let mut text = String::new();
        loop {
            let row = c.read().await;
            if row.get("id").is_some() {
                assert_eq!(row["id"], index);
                assert_eq!(
                    row["result"]["stopReason"],
                    if kind == "cancelled" {
                        "cancelled"
                    } else {
                        "end_turn"
                    },
                    "{row}"
                );
                break;
            }
            assert_eq!(row["method"], "session/update", "{row}");
            assert_eq!(row["params"]["sessionId"], c.session);
            let update = &row["params"]["update"];
            if update["sessionUpdate"] == "agent_message_chunk" {
                text.push_str(update["content"]["text"].as_str().unwrap());
            }
        }
        if kind != "cancelled" {
            assert_eq!(text, "visible partial");
        } else {
            c.write(reply(asked["id"].clone(), "allow_once")).await;
            c.call("session/list", json!({"cwd":home.path()})).await;
        }
        if name == "allowed" {
            assert_eq!(std::fs::read_to_string(path).unwrap().trim(), "allowed");
        } else {
            assert!(!path.exists());
        }
    }
    let refused = server.requests.lock().unwrap()[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()
        .to_string()
        .to_lowercase();
    assert!(
        refused.contains("denied") || refused.contains("reject"),
        "{refused}"
    );
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

#[tokio::test]
async fn platform_acp_plain_client_answers_a_question_in_chat() {
    let provider = provider::Server::with_sse("openai-completions", "fixture", |round| {
        if round != 1 {
            return Some(provider::response("openai-completions", true));
        }
        let args = json!({"questions":[{"id":"scope","kind":"single","prompt":"Choose a scope","options":[{"value":"one","label":"One"},{"value":"all","label":"All"}]}]});
        let call = json!({"index":0,"id":"which-scope","type":"function","function":{"name":"ask_user","arguments":args.to_string()}});
        let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
        Some(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    });
    let home = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.env_clear()
        .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("SAWYER_CONFIG_DIR", home.path())
        .current_dir(home.path())
        .args([
            "acp",
            "--no-context-files",
            "--no-skills",
            "--tools",
            "ask_user",
            "--allow-tools",
            "ask_user",
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", provider.url()),
        ]);
    let (mut child, mut c) = Client::start(&mut cmd, home.path(), false).await;
    c.prompt(json!(1), "ask about scope", None).await;
    let mut chat = String::new();
    loop {
        let row = c.read().await;
        assert_eq!(row["method"], "session/update", "{row}");
        let u = &row["params"]["update"];
        if u["sessionUpdate"] == "agent_message_chunk" {
            chat.push_str(u["content"]["text"].as_str().unwrap());
            if chat.contains("Choose a scope") {
                break;
            }
        }
    }
    c.prompt(json!(2), "one", None).await;
    let mut ids = Vec::new();
    while ids.len() < 2 {
        let row = c.read().await;
        if row.get("id").is_some() {
            assert_eq!(row["result"]["stopReason"], "end_turn", "{row}");
            ids.push(row["id"].as_i64().unwrap());
        } else {
            assert_eq!(row["method"], "session/update");
        }
    }
    ids.sort();
    assert_eq!(ids, [1, 2]);
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let answer = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    assert!(
        answer["content"]
            .to_string()
            .contains("Choose a scope: One"),
        "{answer}"
    );
}

#[tokio::test]
async fn platform_acp_reopen_rejects_missing_ids_and_prefixes() {
    let provider = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let (_child, mut c) = start_acp_with(
        home.path(),
        &provider.url(),
        &["--resume", "established-id"],
    )
    .await;
    assert_eq!(c.session, "established-id");
    let listed = c.call("session/list", json!({"cwd":home.path()})).await;
    assert!(listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["sessionId"] == "established-id"));
    for method in ["session/load", "session/resume"] {
        for id in ["established", "unknown"] {
            c.send(
                json!(1),
                method,
                json!({"sessionId":id,"cwd":home.path(),"mcpServers":[]}),
            )
            .await;
            assert!(c.response(json!(1)).await["error"].is_object());
        }
    }
    let after = c.call("session/list", json!({"cwd":home.path()})).await;
    assert_eq!(after, listed);
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn platform_acp_session_mode_controls_tool_availability() {
    let provider = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let (_child, mut c) = start_acp_tools(home.path(), &provider.url(), &["--tools", "read"]).await;
    // Each mode gives its list a label, and the serial of the stored session
    // continues from one list to the next.
    for (mode, list) in [("chat", "#tools:chat:0"), ("agent", "#tools:build:1")] {
        c.call(
            "session/set_mode",
            json!({"sessionId":c.session,"modeId":mode}),
        )
        .await;
        c.prompt(json!(mode), "hello", None).await;
        c.finish(json!(mode), "end_turn").await;
        let stored = sawyer_runtime_session::read_only::read_canonical(
            &native_path(home.path(), &c.session),
            c.session.as_str().expect("session ID"),
            &sawyer_runtime_session::runtime_profile::SawyerProfile::new(
                String::new(),
                Default::default(),
            ),
        )
        .expect("read the stored session");
        let revision = &stored.checkpoint.policy_revision;
        assert!(revision.ends_with(list), "{mode}: {revision}");
    }
    let requests = provider.requests.lock().unwrap();
    assert!(requests[0].body["tools"]
        .as_array()
        .is_none_or(Vec::is_empty));
    assert!(requests[1].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["function"]["name"] == "read"));
}

#[tokio::test]
async fn platform_acp_stale_steer_cannot_reach_a_successor() {
    let (entered, mut at_provider) = tokio::sync::mpsc::unbounded_channel();
    let (release, hold) = mpsc::channel();
    let server = provider::Server::with_completion("openai-completions", move |round| {
        if round == 2 {
            entered.send(()).unwrap();
            hold.recv_timeout(WAIT).unwrap();
        }
        true
    });
    let home = tempfile::tempdir().unwrap();
    let (_child, mut c) = start_acp(home.path(), &server.url()).await;
    c.prompt(json!(7), "first", None).await;
    let old = loop {
        let row = c.read().await;
        if row["method"] == "_dev.sawyer/event" {
            break row["params"]["runId"].clone();
        }
    };
    c.finish(json!(7), "end_turn").await;
    c.prompt(json!(7), "next", None).await;
    timeout(WAIT, at_provider.recv()).await.unwrap().unwrap();
    c.host_send(
        json!("stale"),
        "steer_current",
        json!({"runId":old,"message":"stale"}),
    )
    .await;
    loop {
        let row = c.next_host_row(&json!(7)).await;
        if row.get("id").is_some() {
            assert_eq!(row["id"], "stale");
            assert!(row["error"].is_object());
            break;
        }
    }
    release.send(()).unwrap();
    c.finish(json!(7), "end_turn").await;
    assert_eq!(
        user_turns(&server.requests.lock().unwrap()),
        [vec!["first"], vec!["first", "next"]]
    );
}

#[tokio::test]
async fn platform_acp_rejects_host_shell_requests_even_with_bash_selected() {
    let provider = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let (_child, mut c) = start_acp_tools(
        home.path(),
        &provider.url(),
        &["--tools", "bash", "--allow-tools", "bash"],
    )
    .await;
    c.host_send(
        json!(1),
        "bash",
        json!({"command":"echo unexpected > shell.txt"}),
    )
    .await;
    let denied = c.response(json!(1)).await;
    assert_eq!(denied["error"]["code"], -32601, "{denied}");
    assert!(!home.path().join("shell.txt").exists());
    assert!(provider.requests.lock().unwrap().is_empty());
    let output = Command::new(env!("CARGO_BIN_EXE_sawyer"))
        .args(["acp", "--allow-host-shell"])
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--allow-host-shell"));
}

#[tokio::test]
async fn platform_acp_read_only_bash_rejects_writes_after_permission() {
    let provider = provider::Server::with_sse("openai-completions", "fixture", |round| {
        Some(if round == 1 {
            bash_call("review", "echo rejected > forbidden.txt")
        } else {
            provider::response("openai-completions", true)
        })
    });
    let home = tempfile::tempdir().unwrap();
    let (_child, mut c) = start_acp_tools(
        home.path(),
        &provider.url(),
        &["--tools", "bash", "--read-only-bash"],
    )
    .await;
    c.prompt(json!(1), "review this change", None).await;
    let permission = loop {
        let row = c.next_host_row(&json!(1)).await;
        if row["method"] == "session/request_permission" {
            break row;
        }
        assert!(row.get("id").is_none(), "{row}");
    };
    assert_eq!(
        permission["params"]["toolCall"]["rawInput"]["command"],
        "echo rejected > forbidden.txt"
    );
    let allow = permission["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == "allow_once")
        .unwrap();
    c.write(json!({"jsonrpc":"2.0","id":permission["id"],"result":{"outcome":{"outcome":"selected","optionId":allow["optionId"]}}})).await;
    let events = c.finish(json!(1), "end_turn").await;
    let tool = events
        .iter()
        .find(|e| e["type"] == "tool_execution_end")
        .unwrap();
    assert_eq!(tool["isError"], true, "{tool}");
    assert!(tool["result"].to_string().contains("read-only"));
    assert!(!home.path().join("forbidden.txt").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn platform_acp_sandbox_blocks_agent_bash_writes_outside_the_workspace() {
    // A CI host can disable unprivileged namespaces.
    if !std::process::Command::new("bwrap")
        .args(["--ro-bind", "/", "/", "--", "true"])
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("Skipping sandbox execution: bubblewrap cannot create a namespace");
        return;
    }
    let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let outside = root.path().join("outside.txt");
    std::fs::write(&outside, "protected").unwrap();
    let provider = provider::Server::with_sse("openai-completions", "fixture", move |round| {
        Some(match round {
            1 => bash_call("inside", "echo allowed > inside.txt"),
            2 => bash_call("outside", "echo forbidden > ../outside.txt"),
            _ => provider::response("openai-completions", true),
        })
    });
    let (_child, mut c) = start_acp_tools(
        &work,
        &provider.url(),
        &["--sandbox", "--tools", "bash", "--allow-tools", "bash"],
    )
    .await;
    c.prompt(json!(1), "check workspace restrictions", None)
        .await;
    let events = c.finish(json!(1), "end_turn").await;
    let results: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "tool_execution_end")
        .map(|e| (&e["toolCallId"], &e["isError"]))
        .collect();
    assert_eq!(
        results,
        vec![
            (&json!("inside"), &json!(false)),
            (&json!("outside"), &json!(true))
        ]
    );
    assert_eq!(
        std::fs::read_to_string(work.join("inside.txt"))
            .unwrap()
            .trim(),
        "allowed"
    );
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "protected");
}

#[test]
fn platform_rejects_obsolete_approval_flags() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_sawyer"))
            .env_clear()
            .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("SAWYER_CONFIG_DIR", home.path())
            .current_dir(home.path())
            .stdin(Stdio::null())
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&["--approve-tools", "bash", "hello"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--approve-tools"));

    let provider = provider::Server::new("openai-completions", true);
    let catalog = format!("{}/agent/model-catalog", provider.url());
    let output = run(&[
        "acp",
        "--model-catalog-url",
        &catalog,
        "--no-session",
        "--tools",
        "read",
        "--approve-tools",
        "bash",
    ]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--approve-tools"), "{stderr}");
}

/// A host moves a conversation that it kept itself into a session: it
/// places the history, and the first open imports it.
#[tokio::test]
async fn platform_acp_opens_a_session_with_a_history_that_a_host_placed() {
    use sawyer_runtime_session::transcript::{self, messages, Message};
    let provider = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let sessions = home.path().join("sessions");
    // The host gives Sawyer its own name of the working folder. On Unix
    // that name is a link here: the system would give the resolved name,
    // and the placed history would be in a folder that Sawyer does not read.
    #[cfg(unix)]
    let cwd = {
        let real = home.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = home.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        link
    };
    #[cfg(not(unix))]
    let cwd = home.path().to_path_buf();
    let id = "22222222-3333-4444-8555-666666666666";
    let user: Message = serde_json::from_value(
        json!({"role": "user", "content": "old question", "timestamp": 1_000_000}),
    )
    .unwrap();
    let mut answer = serde_json::to_value(messages::AssistantMessage::default()).unwrap();
    answer["role"] = json!("assistant");
    answer["content"] = json!([{"type": "text", "text": "old answer"}]);
    answer["model"] = json!("an-old-model");
    answer["timestamp"] = json!(1_002_000);
    let answer: Message = serde_json::from_value(answer).unwrap();
    transcript::place_history(&sessions, &cwd, id, &[user, answer]).unwrap();

    let args = [
        "--cwd",
        cwd.to_str().unwrap(),
        "--session-dir",
        sessions.to_str().unwrap(),
        "--resume",
        id,
    ];
    let (mut child, mut c) = start_acp_with(&cwd, &provider.url(), &args).await;
    let file = transcript::session_file(&sessions, &cwd, id);
    let imported = || {
        texts(&json!(
            transcript::read(&file, id).unwrap().visible.messages
        ))
    };
    assert_eq!(c.session, id);
    assert_eq!(imported(), ["user: old question", "assistant: old answer"]);
    // Load must use the same workspace spelling as creation, even through a symlink.
    c.open("session/load", Some(json!(id))).await;
    assert_eq!(imported(), ["user: old question", "assistant: old answer"]);
    c.prompt(json!("p"), "new question", None).await;
    c.finish(json!("p"), "end_turn").await;
    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());

    // The model got the old turns with the new one.
    let requests = provider.requests.lock().unwrap();
    let model: Vec<_> = requests
        .iter()
        .filter(|r| r.path.ends_with("/chat/completions"))
        .collect();
    assert_eq!(
        user_turns(std::slice::from_ref(model[0])),
        [vec!["old question", "new question"]]
    );
    drop(requests);

    // The host reads the new turn from the same native file.
    let read = transcript::read(&file, id).unwrap();
    assert_eq!(read.visible.messages.len(), 4);
    // A second placement is refused: the session exists.
    assert!(transcript::place_history(&sessions, &cwd, id, &[]).is_err());
}
