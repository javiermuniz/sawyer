//! Native caller oracle before U5.4a switches modes. Request fixtures come from
//! PROVIDER_BASELINE_V2. Check the generated cache key, date and cwd separately.
//! Wire EOF is a provider Transport Error, not J177's missing host final event.
use serde_json::{json, Value};
use std::{path::Path, process::Stdio, time::Duration};

#[path = "support/headless_provider.rs"]
mod server;

// Unix getcwd resolves temp-directory symlinks. Windows GetCurrentDirectory
// uses the ordinary drive path passed to the child, without a verbatim prefix.
fn fixture_cwd(temp: &tempfile::TempDir) -> std::path::PathBuf {
    if cfg!(windows) {
        temp.path().to_owned()
    } else {
        temp.path().canonicalize().expect("resolve test cwd")
    }
}

fn system_pointer(wire: &str) -> &str {
    match wire {
        "anthropic-messages" => "/system/0/text",
        "openai-completions" => "/messages/0/content",
        "openai-responses" => "/input/0/content",
        _ => unreachable!(),
    }
}

fn normalize_environment(body: &mut Value, wire: &str, cwd: &Path, replacement: &str) {
    let system = body
        .pointer_mut(system_pointer(wire))
        .expect("system field exists");
    let text = system.as_str().expect("one system text");
    let prompt_cwd = cwd.to_string_lossy().replace('\\', "/");
    let date = text
        .strip_prefix("SYNTHETIC SYSTEM\nCurrent date: ")
        .expect("synthetic system prefix")
        .strip_suffix(&format!("\nCurrent working directory: {prompt_cwd}"))
        .expect("actual cwd suffix");
    assert_eq!(date.len(), 10);
    assert!(date.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 {
        b == b'-'
    } else {
        b.is_ascii_digit()
    }));
    *system = json!(replacement);
}

fn no_transcript_files(root: &Path) {
    for entry in std::fs::read_dir(root).expect("read isolated home") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            no_transcript_files(&path);
        } else {
            assert!(
                !path
                    .extension()
                    .is_some_and(|e| e == "session" || e == "jsonl"),
                "unexpected transcript {}",
                path.display()
            );
        }
    }
}

async fn case(wire: &'static str, complete: bool, mode: &str) {
    let error = match wire {
        "anthropic-messages" => "stream ended before message_stop",
        "openai-completions" => "stream ended without finish_reason",
        "openai-responses" => "Responses stream ended before response.completed",
        _ => unreachable!(),
    };
    let fixtures: Value = serde_json::from_str(include_str!("fixtures/headless_requests.json"))
        .expect("request fixtures parse");
    let fake = server::Server::new(wire, complete);
    let temp = tempfile::tempdir().expect("isolated home");
    let cwd = fixture_cwd(&temp);
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_sawyer"));
    command
        .env_clear()
        .env("HOME", &cwd)
        .env("USERPROFILE", &cwd)
        .env("SAWYER_CONFIG_DIR", cwd.join("config"))
        .current_dir(&cwd)
        .args([
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", fake.url()),
            "--mode",
            mode,
            "--no-session",
            "--no-tools",
            "--no-skills",
            "--no-context-files",
            "--system-prompt",
            "SYNTHETIC SYSTEM",
            "--thinking",
            "off",
            "SYNTHETIC INPUT",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in ["PATH", "SystemRoot"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    // Normal EOF retry backoff is 2+4+8 seconds. The timeout only detects
    // a stuck process; it never establishes a response or a passing row.
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("CLI did not terminate")
        .expect("spawn and collect CLI");
    assert_eq!(
        output.status.code(),
        Some(if complete { 0 } else { 1 }),
        "{wire}/{mode}: {output:?}"
    );
    let expected_count = if complete { 1 } else { 4 };
    {
        let requests = fake.requests.lock().expect("lock requests");
        assert_eq!(requests.len(), expected_count, "{wire}/{mode}");
        let mut first_key = None;
        for request in requests.iter() {
            assert_eq!(
                request.path,
                fixtures[wire]["path"]
                    .as_str()
                    .expect("expected route string")
            );
            let mut body = request.body.clone();
            normalize_environment(
                &mut body,
                wire,
                &cwd,
                "SYNTHETIC SYSTEM\nCurrent date: {DATE}\nCurrent working directory: {CWD}",
            );
            if matches!(wire, "openai-completions" | "openai-responses") {
                let key = server::take_cache_key(&mut body);
                assert_eq!(first_key.get_or_insert_with(|| key.clone()), &key);
            }
            assert_eq!(body, fixtures[wire]["body"], "{wire}/{mode}");
            // A temporary cache key must not add transport headers.
            for name in [
                "x-sawyer-session-id",
                "x-sawyer-parent-session-id",
                "x-sawyer-responses-session",
                "x-session-affinity",
            ] {
                assert!(!request.headers.iter().any(|(key, _)| key == name));
            }
        }
    }
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 stderr");
    if mode == "print" {
        assert_eq!(
            stdout,
            format!("{}\n", "visible partial".repeat(expected_count))
        );
        assert_eq!(
            stderr.matches(&format!("[error] {error}")).count(),
            if complete { 0 } else { 4 }
        );
    } else {
        let events: Vec<Value> = stdout
            .lines()
            .map(|s| serde_json::from_str(s).expect("JSON event line"))
            .collect();
        let retries: Vec<_> = events
            .iter()
            .filter(|e| e["type"] == "retry")
            .cloned()
            .collect();
        let expected_retries = if complete {
            Vec::new()
        } else {
            (1..=3).map(|attempt|json!({"type":"retry","attempt":attempt,"maxAttempts":3,"delayMs":2000*(1<<(attempt-1)),"errorMessage":error})).collect()
        };
        assert_eq!(retries, expected_retries);
        assert_eq!(
            events.iter().filter(|e| e["type"] == "agent_end").count(),
            1
        );
        assert!(!events.iter().any(|e| e["type"] == "run_error"));
        let end = events.last().expect("final event exists");
        assert_eq!(end["type"], "agent_end");
        let last = end["messages"]
            .as_array()
            .expect("AgentEnd messages array")
            .last()
            .expect("final assistant exists");
        assert_eq!(last["role"], "assistant");
        assert_eq!(
            last["content"],
            json!([{"type":"text","text":"visible partial"}])
        );
        assert_eq!(last["stopReason"], if complete { "stop" } else { "error" });
        if !complete {
            assert_eq!(last["failure"], json!({"class":"transport"}));
            assert_eq!(last["errorMessage"], error);
        }
    }
    no_transcript_files(&cwd);
}

async fn cases(wire: &'static str, complete: bool) {
    // Each mode owns its server and home. Share only elapsed backoff time.
    tokio::join!(case(wire, complete, "print"), case(wire, complete, "json"));
}

#[tokio::test]
async fn platform_anthropic_complete_requests() {
    cases("anthropic-messages", true).await;
}
#[tokio::test]
async fn platform_completions_complete_requests() {
    cases("openai-completions", true).await;
}
#[tokio::test]
async fn platform_responses_complete_requests() {
    cases("openai-responses", true).await;
}
#[tokio::test]
async fn platform_anthropic_wire_eof_retries() {
    cases("anthropic-messages", false).await;
}
#[tokio::test]
async fn platform_completions_wire_eof_retries() {
    cases("openai-completions", false).await;
}
#[tokio::test]
async fn platform_responses_wire_eof_retries() {
    cases("openai-responses", false).await;
}

#[path = "support/legacy_guard.rs"]
mod legacy_guard;

#[tokio::test]
async fn platform_reasoning_precedence_reaches_the_provider_from_a_legacy_session() {
    use std::fs;

    let server = server::Server::with_model("openai-responses", "gpt-5.5", |_| true);
    for mode in ["print", "json"] {
        for (stored, configured, flag, expected) in [
            (Some("high"), Some("low"), None, Some("high")),
            (Some("high"), Some("low"), Some("minimal"), Some("minimal")),
            (Some("high"), Some("low"), Some("off"), None),
            (None, Some("low"), None, Some("low")),
            (None, None, None, Some("medium")),
        ] {
            let home = tempfile::tempdir().expect("isolated session");
            let cwd = home.path();
            let config = cwd.join("config");
            fs::create_dir(&config).unwrap();
            fs::write(
                config.join("settings.json"),
                json!({"defaultThinkingLevel":configured}).to_string(),
            )
            .unwrap();
            let source = cwd.join("source.jsonl");
            let header = json!({"type":"session","version":3,"id":"reasoning-fixture","timestamp":"then","cwd":cwd});
            let mut history = format!("{header}\n");
            if let Some(level) = stored {
                let change = json!({"type":"thinking_level_change","id":"t","parentId":null,"timestamp":"then","thinkingLevel":level});
                history.push_str(&format!("{change}\n"));
            }
            fs::write(&source, history).unwrap();
            let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_sawyer"));
            cmd.env_clear()
                .env("HOME", cwd)
                .env("USERPROFILE", cwd)
                .env("SAWYER_CONFIG_DIR", &config)
                .current_dir(cwd)
                .args([
                    "--model-catalog-url",
                    &format!("{}/agent/model-catalog", server.url()),
                    "--mode",
                    mode,
                    "--session",
                ])
                .arg(&source)
                .args(["--no-tools", "--no-skills", "--no-context-files"])
                .stdin(Stdio::null())
                .kill_on_drop(true);
            for key in ["PATH", "SystemRoot"] {
                if let Some(value) = std::env::var_os(key) {
                    cmd.env(key, value);
                }
            }
            if let Some(level) = flag {
                cmd.args(["--thinking", level]);
            }
            let output =
                tokio::time::timeout(Duration::from_secs(12), cmd.arg("SYNTHETIC INPUT").output())
                    .await
                    .expect("CLI must finish its single model request")
                    .unwrap();
            assert!(output.status.success(), "{mode}: {output:?}");
            let mut requests = server.requests.lock().unwrap();
            assert_eq!(
                requests.len(),
                1,
                "{mode}/{stored:?}/{configured:?}/{flag:?}"
            );
            let request = requests.pop().unwrap();
            assert_eq!(request.path, "/v1/responses");
            assert_eq!(request.body["model"], "gpt-5.5");
            assert_eq!(
                request.body.get("reasoning").cloned(),
                expected.map(|effort| json!({"effort":effort,"summary":"auto"}))
            );
        }
    }
}

#[path = "support/model_settings.rs"]
mod model_settings;

#[tokio::test]
async fn platform_configured_request_uses_only_the_selected_session_identity() {
    for wire in [
        "anthropic-messages",
        "openai-completions",
        "openai-responses",
    ] {
        let server = server::Server::new(wire, true);
        for mode in ["print", "json"] {
            for case in ["ephemeral", "child"] {
                let temp = tempfile::tempdir().unwrap();
                let cwd = fixture_cwd(&temp);
                let config = cwd.join("config");
                std::fs::create_dir(&config).unwrap();
                std::fs::write(
                    config.join("settings.json"),
                    r#"{"temperature":0.375,"maxTokens":149}"#,
                )
                .unwrap();
                let sessions = cwd.join("sessions");
                let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_sawyer"));
                cmd.env_clear()
                    .env("HOME", &cwd)
                    .env("USERPROFILE", &cwd)
                    .env("SAWYER_CONFIG_DIR", &config)
                    .current_dir(&cwd)
                    .args([
                        "--model-catalog-url",
                        &format!("{}/agent/model-catalog", server.url()),
                        "--mode",
                        mode,
                        "--session-dir",
                    ])
                    .arg(&sessions)
                    .args([
                        "--no-skills",
                        "--no-tools",
                        "--no-context-files",
                        "--system-prompt",
                        "SYNTHETIC SYSTEM",
                        "--thinking",
                        "off",
                    ])
                    .stdin(Stdio::null())
                    .kill_on_drop(true);
                for key in ["PATH", "SystemRoot"] {
                    if let Some(value) = std::env::var_os(key) {
                        cmd.env(key, value);
                    }
                }
                if case == "child" {
                    let folder = sessions.join("--former-project--").join("subagents");
                    std::fs::create_dir_all(&folder).unwrap();
                    let child = folder.join("earlier.jsonl");
                    std::fs::write(&child, concat!(r#"{"type":"session","version":3,"id":"selected-child","cwd":"/former/project","timestamp":"2026-01-02T00:00:00Z","parentSession":"/older/parent.jsonl"}"#, "\n")).unwrap();
                    cmd.arg("--session")
                        .arg(child)
                        .args(["--temperature", "0.75"]);
                } else {
                    cmd.arg("--no-session");
                }
                let result = tokio::time::timeout(
                    Duration::from_secs(12),
                    cmd.arg("SYNTHETIC INPUT").output(),
                )
                .await
                .expect("model request must finish")
                .unwrap();
                assert!(result.status.success(), "{wire}/{mode}/{case}: {result:?}");
                let mut requests = server.requests.lock().unwrap();
                assert_eq!(requests.len(), 1);
                let mut request = requests.pop().unwrap();
                normalize_environment(&mut request.body, wire, &cwd, "SYNTHETIC SYSTEM");
                model_settings::assert_request(
                    wire,
                    case,
                    &request.path,
                    &request.body,
                    &request.headers,
                );
            }
        }
    }
}

#[tokio::test]
async fn platform_incompatible_session_refuses_before_any_request_or_write() {
    let server = server::Server::new("openai-completions", true);
    let rules = "this session uses execution rules that this version of Sawyer cannot run. Another version of Sawyer or another program made it.";
    let reset = "this session holds an interrupted answer that this version of Sawyer cannot continue. Another version of Sawyer or another program made it.";
    for (image, text) in [
        (
            include_bytes!("fixtures/compatibility/policy.session").as_slice(),
            rules,
        ),
        (
            include_bytes!("fixtures/compatibility/reset.session").as_slice(),
            reset,
        ),
        (
            include_bytes!("fixtures/compatibility/context-missing.session").as_slice(),
            rules,
        ),
        (
            include_bytes!("fixtures/compatibility/retry.session").as_slice(),
            rules,
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let cwd = fixture_cwd(&temp);
        let root = cwd.join("sessions");
        let folder = root.join(sawyer_runtime_session::location::cwd_segment(&cwd));
        let path = sawyer_runtime_session::location::image_path(&folder, "composition");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, image).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        for mode in ["print", "json"] {
            let result = tokio::process::Command::new(env!("CARGO_BIN_EXE_sawyer"))
                .env("SAWYER_CONFIG_DIR", cwd.join("config"))
                .current_dir(&cwd)
                .args([
                    "--model-catalog-url",
                    &format!("{}/agent/model-catalog", server.url()),
                    "--mode",
                    mode,
                    "--session-dir",
                ])
                .arg(&root)
                .args([
                    "--resume",
                    "composition",
                    "--no-skills",
                    "--no-tools",
                    "prompt",
                ])
                .stdin(Stdio::null())
                .output()
                .await
                .unwrap();
            assert_eq!(result.status.code(), Some(2));
            if mode == "print" {
                assert!(result.stdout.is_empty());
                assert_eq!(result.stderr, format!("sawyer: {text}\n").as_bytes());
            } else {
                assert!(result.stderr.is_empty());
                assert_eq!(
                    result.stdout,
                    format!(
                        "{{\"type\":\"run_error\",\"error\":{}}}\n",
                        serde_json::to_string(text).unwrap()
                    )
                    .as_bytes()
                );
            }
            assert_eq!(std::fs::read(&path).unwrap(), image);
            assert_eq!(
                std::fs::metadata(&path).unwrap().modified().unwrap(),
                modified
            );
            assert!(server.requests.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn platform_recovered_history_reaches_every_provider_wire_in_both_modes() {
    let recovered: Value =
        serde_json::from_str(include_str!("fixtures/recovered_provider_requests.json")).unwrap();
    let partial: Value =
        serde_json::from_str(include_str!("fixtures/kept_partial_requests.json")).unwrap();
    for wire in [
        "anthropic-messages",
        "openai-completions",
        "openai-responses",
    ] {
        for mode in ["print", "json"] {
            for (image, expected, prompt, held) in [
                (
                    include_bytes!("fixtures/held/unknown-held.session").as_slice(),
                    &recovered[wire],
                    "SYNTHETIC INPUT",
                    true,
                ),
                (
                    include_bytes!("fixtures/stopped_partial.session").as_slice(),
                    &partial[wire]["successor"],
                    "NEW USER PROMPT",
                    false,
                ),
            ] {
                let fake = server::Server::new(wire, true);
                let tmp = tempfile::tempdir().unwrap();
                let cwd = fixture_cwd(&tmp);
                let root = cwd.join("sessions");
                let folder = root.join(sawyer_runtime_session::location::cwd_segment(&cwd));
                let path = sawyer_runtime_session::location::image_path(&folder, "composition");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, image).unwrap();
                let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_sawyer"));
                cmd.current_dir(&cwd)
                    .env("SAWYER_CONFIG_DIR", cwd.join("config"))
                    .args([
                        "--model-catalog-url",
                        &format!("{}/agent/model-catalog", fake.url()),
                        "--mode",
                        mode,
                        "--session-dir",
                    ])
                    .arg(&root)
                    .args([
                        "--resume",
                        "composition",
                        "--no-skills",
                        "--no-tools",
                        "--no-context-files",
                        "--system-prompt",
                        "SYNTHETIC SYSTEM",
                        "--thinking",
                        "off",
                    ])
                    .stdin(Stdio::null())
                    .kill_on_drop(true);
                if held {
                    cmd.arg("--send-held");
                }
                let output =
                    tokio::time::timeout(Duration::from_secs(30), cmd.arg(prompt).output())
                        .await
                        .unwrap()
                        .unwrap();
                assert!(output.status.success(), "{wire}/{mode}: {output:?}");
                let mut requests = fake.requests.lock().unwrap();
                assert_eq!(requests.len(), 1);
                let mut body = requests.pop().unwrap().body;
                normalize_environment(&mut body, wire, &cwd, "SYNTHETIC SYSTEM");
                assert_eq!(&body, expected, "{wire}/{mode}");
                // Print mode gives its list the label of the full tools. The
                // stored session had a revision with no label.
                let stored = sawyer_runtime_session::read_only::read_canonical(
                    &path,
                    "composition",
                    &sawyer_runtime_session::runtime_profile::SawyerProfile::new(
                        String::new(),
                        Default::default(),
                    ),
                )
                .expect("read the stored session");
                let revision = &stored.checkpoint.policy_revision;
                assert!(
                    revision.ends_with("#tools:build:0"),
                    "{wire}/{mode}: {revision}"
                );
                if mode == "json" {
                    let events: Vec<Value> = String::from_utf8(output.stdout)
                        .unwrap()
                        .lines()
                        .map(|line| serde_json::from_str(line).unwrap())
                        .collect();
                    let ids: Vec<_> = events
                        .iter()
                        .filter(|e| e["type"] == "tool_recovery_required")
                        .map(|e| e["toolCallId"].as_str().unwrap())
                        .collect();
                    if held {
                        assert_eq!(ids, ["unknown"]);
                        assert_eq!(events[0]["type"], "tool_recovery_required");
                        assert_eq!(events[1]["type"], "agent_start");
                    } else {
                        assert!(ids.is_empty());
                    }
                } else {
                    let stderr = String::from_utf8(output.stderr).unwrap();
                    assert_eq!(stderr.matches("[recovery] echo: the previous run has no confirmed result for this call.").count(), usize::from(held));
                }
            }
        }
    }
}

#[tokio::test]
async fn platform_closed_stderr_keeps_startup_refusals_and_successful_runs_distinct() {
    let fake = server::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    for mode in ["print", "json"] {
        for (args, status, calls) in [
            ([].as_slice(), 2, 0),
            (["@missing-fixture-file"].as_slice(), 2, 0),
            (["--not-an-option"].as_slice(), 2, 0),
            (["--expertise", "expert", "hello"].as_slice(), 2, 0),
            (["--thinking", "invalid", "hello"].as_slice(), 0, 1),
        ] {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_sawyer"))
                .current_dir(home.path())
                .env("SAWYER_CONFIG_DIR", home.path().join("config"))
                .args([
                    "--model-catalog-url",
                    &format!("{}/agent/model-catalog", fake.url()),
                    "--mode",
                    mode,
                    "--no-session",
                    "--no-context-files",
                    "--no-tools",
                    "--no-skills",
                ])
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::from(writer))
                .spawn()
                .unwrap()
                .wait_with_output()
                .await
                .unwrap();
            assert_eq!(output.status.code(), Some(status), "{mode} {args:?}");
            let mut requests = fake.requests.lock().unwrap();
            assert_eq!(requests.len(), calls);
            requests.clear();
        }
    }
}

#[tokio::test]
async fn platform_double_dash_delivers_literal_prompt_to_provider() {
    let fake = server::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let cwd = fixture_cwd(&home);
    let prompt = "- Summarize the changes\n";
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_sawyer"));
    command
        .env_clear()
        .env("HOME", &cwd)
        .env("USERPROFILE", &cwd)
        .env("SAWYER_CONFIG_DIR", cwd.join("config"))
        .current_dir(&cwd)
        .args([
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", fake.url()),
            "--mode",
            "json",
            "--no-session",
            "--no-tools",
            "--no-skills",
            "--no-context-files",
            "--system-prompt",
            "SYNTHETIC SYSTEM",
            "--thinking",
            "off",
            "--",
        ])
        .arg(prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in ["PATH", "SystemRoot"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("CLI did not terminate")
        .expect("spawn and collect CLI");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let requests = fake.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["messages"][1]["content"], json!(prompt));
}

#[tokio::test]
async fn platform_closed_stderr_allows_compaction_and_subagent_configuration_warnings() {
    let fake = server::Server::new("openai-completions", true);
    for mode in ["print", "json"] {
        for warning in ["threshold", "models", "ext:"] {
            let home = tempfile::tempdir().unwrap();
            let config = home.path().join("config");
            std::fs::create_dir_all(config.join("agents")).unwrap();
            let expected = match warning {
                "threshold" => "SAWYER_AUTO_COMPACT_THRESHOLD_PERCENT must be an integer",
                "models" => {
                    std::fs::write(config.join("settings.json"), r#"{"enabledModels":[" "]}"#)
                        .unwrap();
                    "enabledModels"
                }
                _ => {
                    std::fs::write(config.join("agents/example.md"), "---\nname: example\ndescription: Fixture\ntools: ext:example\n---\nchild prompt\n").unwrap();
                    "`ext:` tool selectors are ignored"
                }
            };
            for closed in [false, true] {
                let mut cli = tokio::process::Command::new(env!("CARGO_BIN_EXE_sawyer"));
                cli.current_dir(home.path())
                    .env("SAWYER_CONFIG_DIR", &config)
                    .args([
                        "--model-catalog-url",
                        &format!("{}/agent/model-catalog", fake.url()),
                        "--mode",
                        mode,
                        "--no-session",
                        "--no-context-files",
                        "--no-skills",
                        "--tools",
                        "Agent",
                        "hello",
                    ])
                    .stdin(Stdio::null());
                if warning == "threshold" {
                    cli.env("SAWYER_AUTO_COMPACT_THRESHOLD_PERCENT", "bad");
                }
                cli.stdout(Stdio::piped()).stderr(Stdio::piped());
                if closed {
                    let (reader, writer) = std::io::pipe().unwrap();
                    drop(reader);
                    cli.stderr(Stdio::from(writer));
                }
                let output = cli.spawn().unwrap().wait_with_output().await.unwrap();
                assert!(
                    output.status.success(),
                    "{mode}/{warning}/{closed}: {output:?}"
                );
                if !closed {
                    assert!(String::from_utf8(output.stderr).unwrap().contains(expected));
                }
                let mut reqs = fake.requests.lock().unwrap();
                assert_eq!(reqs.len(), 1);
                reqs.clear();
            }
        }
    }
}
