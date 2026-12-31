//! Direct-provider fixtures exercise the executable with an isolated environment.
#[allow(dead_code)]
#[path = "support/mcp_http.rs"]
mod mcp_http;
use mcp_http::http as fixture;

use serde_json::{json, Value};
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

#[path = "support/acp.rs"]
mod acp;

async fn idle_acp(mut cmd: Command, cwd: &Path) {
    let (mut child, c) = acp::Client::start(&mut cmd, cwd, true).await;
    drop(c);
    assert!(tokio::time::timeout(Duration::from_secs(15), child.wait())
        .await
        .expect("ACP exit deadline")
        .expect("wait for ACP exit")
        .success());
}

const KEY_NAME: &str = "SAWYER_TEST_PROVIDER_KEY";
const KEY: &str = "synthetic-direct-credential";

fn command(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.env_clear();
    for name in ["PATH", "SystemRoot", "COMSPEC", "PATHEXT", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd.current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", home.join("user"))
        .env("SAWYER_SESSION_DIR", home.join("sessions"))
        .env("SAWYER_TEST_SENTINEL", "inherited-marker")
        .env(KEY_NAME, KEY)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    cmd
}

fn profile(address: &str) -> Value {
    json!({"api":"openai-completions","model":"fixture","baseUrl":address,
           "contextWindow":32768,"maxTokens":512,"apiKeyEnv":KEY_NAME})
}

fn settings(root: &Path, profile: Value) {
    std::fs::create_dir_all(root).expect("create user settings folder");
    std::fs::write(
        root.join("settings.json"),
        json!({"providerProfile":profile}).to_string(),
    )
    .expect("write user settings");
}

async fn invoke(cmd: &mut Command) -> (i32, String, String) {
    let out = tokio::time::timeout(Duration::from_secs(25), cmd.output())
        .await
        .expect("direct CLI timed out")
        .expect("run direct CLI");
    (
        out.status.code().expect("CLI exited without a signal"),
        String::from_utf8(out.stdout).expect("stdout is UTF-8"),
        String::from_utf8(out.stderr).expect("stderr is UTF-8"),
    )
}

#[tokio::test]
async fn platform_responses_cache_key_follows_the_conversation_across_tool_calls() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    std::fs::write(home.join("input.txt"), "fixture data").unwrap();
    let provider = fixture::Server::with_sse("openai-responses", "fixture", |round| {
        if round == 2 {
            return Some(fixture::response("openai-responses", true));
        }
        let call = json!({"type":"function_call","id":"fc_1","call_id":"call_1",
            "name":"read","arguments":json!({"path":"input.txt"}).to_string(),"status":"completed"});
        let done = json!({"type":"response.output_item.done","output_index":0,"item":call});
        let end = json!({"type":"response.completed","response":{"id":"fixture",
            "status":"completed","model":"fixture","output":[call]}});
        Some(format!("data: {done}\n\ndata: {end}\n\n"))
    });
    let mut model = profile(&provider.url());
    model["api"] = json!("openai-responses");
    settings(&home.join("user"), model);
    let mut keys = std::collections::HashSet::new();
    let mut baseline = None;
    for stored in [false, false, true] {
        let mut cmd = command(home);
        if stored {
            cmd.args(["--resume", "stored"]);
        } else {
            cmd.arg("--no-session");
        }
        let result = invoke(cmd.args([
            "-p",
            "--no-skills",
            "--no-context-files",
            "--no-code-mode",
            "--tools",
            "read,ls",
            "Read input.txt",
        ]))
        .await;
        assert_eq!(result.0, 0, "{result:?}");
        let requests = std::mem::take(&mut *provider.requests.lock().unwrap());
        assert_eq!(requests.len(), 2);
        let mut first = requests[0].body.clone();
        let key = fixture::take_cache_key(&mut first);
        assert!(keys.insert(key.clone()));
        if let Some(expected) = &baseline {
            assert_eq!(&first, expected);
        } else {
            baseline = Some(first);
        }
        assert_eq!(requests[1].body["prompt_cache_key"], key);
        assert_eq!(requests[0].body["tools"], requests[1].body["tools"]);
        assert!(requests[1].body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| {
                item["type"] == "function_call_output"
                    && item["output"].to_string().contains("fixture data")
            }));
        for request in &requests {
            assert_eq!(request.body["store"], false);
            let system = request.body["input"][0]["content"].as_str().unwrap();
            assert_eq!(
                system
                    .matches(sawyer_ai::call_description::guidance())
                    .count(),
                1
            );
            let tools = request.body["tools"].as_array().unwrap();
            assert_eq!(tools.len(), 2);
            for tool in tools {
                let params = &tool["parameters"];
                let key = sawyer_ai::call_description::CALL_DESCRIPTION;
                assert_eq!(params["properties"][key], json!({"type": "string"}));
                assert!(params["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|name| name == key));
            }
        }
        if stored {
            assert_eq!(key, "stored");
        } else {
            assert!(!home.join("sessions").exists());
        }
    }
}

#[tokio::test]
async fn platform_only_a_user_profile_can_select_a_direct_provider() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let model = profile("http://127.0.0.1:1");
    settings(&home.join(".sawyer"), model.clone());
    let absent = invoke(command(home).args(["--direct-provider", "--list-models"])).await;
    assert_eq!(
        absent,
        (
            2,
            String::new(),
            "sawyer: --direct-provider requires providerProfile in your user settings.\n".into()
        )
    );
    settings(&home.join("user"), model);
    let mut explicit = command(home);
    explicit
        .env_remove(KEY_NAME)
        .env("SAWYER_MODEL_CATALOG_URL", "invalid");
    assert_eq!(
        invoke(explicit.args(["--list-models", "--direct-provider"])).await,
        (0, "fixture\tfixture\n".into(), String::new())
    );
    assert_eq!(
        invoke(
            command(home)
                .arg("--list-models")
                .env("SAWYER_MODEL_CATALOG_URL", "invalid")
        )
        .await
        .0,
        2
    );
    assert_eq!(
        invoke(command(home).arg("--list-models").env_remove(KEY_NAME))
            .await
            .0,
        0
    );
    let missing = invoke(command(home).args(["-p", "hello"]).env_remove(KEY_NAME)).await;
    assert_eq!(
        missing,
        (
            2,
            String::new(),
            "sawyer: providerProfile.apiKeyEnv names an unset or empty environment variable.\n"
                .into()
        )
    );
}

fn reply(stream: &mut TcpStream, status: u16, body: &str) {
    write!(stream,"HTTP/1.1 {status} Fixture\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).expect("write fixture reply");
}

fn sessions_contain_no_key(path: &Path) -> usize {
    let mut count = 0;
    for entry in std::fs::read_dir(path).expect("read saved sessions folder") {
        let path = entry.expect("saved session entry").path();
        if path.is_dir() {
            count += sessions_contain_no_key(&path);
        } else {
            let bytes = std::fs::read(&path).expect("read saved session file");
            assert!(!bytes.windows(KEY.len()).any(|s| s == KEY.as_bytes()));
            count += usize::from(path.extension().is_some_and(|ext| ext == "session"));
        }
    }
    count
}

#[tokio::test]
async fn platform_direct_provider_shell_keeps_the_credential_out_of_history() {
    for mode in ["print", "json"] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let provider = TcpListener::bind("127.0.0.1:0").unwrap();
        let daemon = TcpListener::bind("127.0.0.1:0").unwrap();
        let daemon_url = format!("http://{}", daemon.local_addr().unwrap());
        let mcp = mcp_http::Server::start(&["independent_lookup"]);
        let config = json!({"mcpServers":{"one":{"url":mcp.url}}});
        settings(
            &home.join("user"),
            profile(&format!(
                "http://{}/relay/a%2Fb/v1/",
                provider.local_addr().unwrap()
            )),
        );
        let server = std::thread::spawn(move || {
            for round in 0..2 {
                let (mut socket, _) = provider.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let req = fixture::read(&mut socket);
                assert_eq!(req.path, "/relay/a%2Fb/v1/chat/completions");
                assert!(req
                    .headers
                    .iter()
                    .any(|(name, value)| name == "authorization"
                        && value == &format!("Bearer {KEY}")));
                let body = req.body.to_string();
                assert!(!body.contains(KEY));
                assert_eq!(req.body["model"], "fixture");
                assert_eq!(req.body["messages"][0]["role"], "system");
                let tools = req.body["tools"].as_array().unwrap();
                assert!(tools.iter().any(|t| t["function"]["name"] == "bash"));
                assert!(!tools.iter().any(|t| t["function"]["name"] == "fetch_url"));
                assert!(tools
                    .iter()
                    .any(|t| t["function"]["name"] == "independent_lookup"));
                if round == 0 {
                    let command = if cfg!(windows) {
                        "set && cmd /D /C set"
                    } else {
                        "env && sh -c env"
                    };
                    let args = json!({"command":command,"description":"Check child process environment inheritance"});
                    let call = json!({"index":0,"id":"probe","type":"function","function":{"name":"bash","arguments":args.to_string()}});
                    let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
                    reply(
                        &mut socket,
                        200,
                        &format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                    );
                } else {
                    let result = req.body["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|m| m["role"] == "tool")
                        .unwrap()
                        .to_string();
                    assert!(
                        result
                            .matches("SAWYER_TEST_SENTINEL=inherited-marker")
                            .count()
                            >= 2
                    );
                    assert!(!result.contains(KEY_NAME));
                    reply(
                        &mut socket,
                        200,
                        &fixture::response("openai-completions", true),
                    );
                }
            }
        });
        let result = invoke(
            command(home)
                .args([
                    "--direct-provider",
                    "--mode",
                    mode,
                    "--tools",
                    "bash,fetch_url,independent_lookup",
                    "hello",
                ])
                .env("SAWYER_MCP_CONFIG", config.to_string())
                .env("TEST_DAEMON_URL", &daemon_url)
                .env(
                    "SAWYER_MODEL_CATALOG_URL",
                    format!("{daemon_url}/agent/model-catalog"),
                ),
        )
        .await;
        assert!(!result.1.contains(KEY) && !result.2.contains(KEY));
        assert_eq!(result.0, 0, "{}", result.2);
        assert!(result.1.contains("visible partial"));
        assert!(!result.2.contains("Unavailable tools:"));
        server.join().unwrap();
        daemon.set_nonblocking(true).unwrap();
        assert_eq!(
            daemon.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(sessions_contain_no_key(&home.join("sessions")) > 0);
    }
}

#[tokio::test]
async fn platform_acp_agent_bash_excludes_the_direct_provider_key() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let provider = fixture::Server::with_sse("openai-completions", "fixture", |round| {
        if round != 1 {
            return Some(fixture::response("openai-completions", true));
        }
        let list_env = if cfg!(windows) { "set" } else { "env" };
        let args = json!({"command":list_env,"description":"Check the tool environment"});
        let call = json!({"index":0,"id":"check-env","type":"function","function":{"name":"bash","arguments":args.to_string()}});
        let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
        Some(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    });
    settings(&home.join("user"), profile(&provider.url()));
    let mut cmd = command(home);
    cmd.args([
        "acp",
        "--direct-provider",
        "--tools",
        "bash",
        "--allow-tools",
        "bash",
    ])
    .stderr(Stdio::piped());
    let (child, mut c) = acp::Client::start(&mut cmd, home, true).await;
    c.prompt(json!("p"), "check the environment", None).await;
    let events = c.finish(json!("p"), "end_turn").await;
    let tool = events
        .iter()
        .find(|e| e["type"] == "tool_execution_end")
        .unwrap();
    assert_eq!(tool["toolCallId"], "check-env");
    assert_eq!(tool["isError"], false);
    let stdout = json!(events).to_string();
    assert!(!stdout.contains(KEY));
    assert!(!stdout.contains(KEY_NAME));
    assert!(stdout.contains("SAWYER_TEST_SENTINEL=inherited-marker"));
    drop(c);
    let out = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains(KEY));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let result = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()
        .to_string();
    assert!(result.contains("SAWYER_TEST_SENTINEL=inherited-marker"));
    assert!(!result.contains(KEY_NAME) && !result.contains(KEY));
    assert!(sessions_contain_no_key(&home.join("sessions")) > 0);
}

#[cfg(target_os = "linux")]
fn install_checkout_canary(home: &Path) {
    use std::os::unix::fs::PermissionsExt;
    sawyer_gitdir::fixture::seed_repository(home).expect("seed the checkout fixture");
    let hooks = home.join(".git/hooks");
    std::fs::create_dir_all(&hooks).expect("create hooks directory");
    let hook = hooks.join("post-checkout");
    std::fs::write(
        &hook,
        concat!(
            "#!/bin/sh\nset -eu\n",
            "test \"${SAWYER_TEST_PROVIDER_KEY+x}\" != x\n",
            "test \"$SAWYER_TEST_SENTINEL\" = inherited-marker\n",
            "printf checked > \"$HOME/checkout-canary\"\n",
        ),
    )
    .expect("write the checkout hook");
    std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o755))
        .expect("make the checkout hook executable");
}

#[tokio::test]
async fn platform_direct_subagent_shell_excludes_the_provider_key() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    #[cfg(target_os = "linux")]
    install_checkout_canary(home);
    std::fs::create_dir_all(home.join("user/agents")).unwrap();
    std::fs::write(
        home.join("user/agents/probe.md"),
        "---\ntools: bash\n---\nCheck the environment.",
    )
    .unwrap();
    let provider = fixture::Server::with_request_sse(
        "openai-completions",
        "fixture",
        |round, body| {
            let messages = body["messages"].to_string();
            let is_child = !body["tools"].to_string().contains("\"name\":\"agent\"");
            let (name, args) = if round == 1 {
                let mut args = json!({"description":"check","subagent_type":"probe","prompt":"check inheritance"});
                if cfg!(target_os = "linux") {
                    args["isolation"] = json!("worktree");
                }
                ("agent", args)
            } else if is_child && !messages.contains("SAWYER_TEST_SENTINEL") {
                (
                    "bash",
                    json!({"description":"inspect environment","command":if cfg!(windows) { "set" } else { "env" }}),
                )
            } else {
                return Some(fixture::response("openai-completions", true));
            };
            let call = json!({"index":0,"id":name,"type":"function","function":{"name":name,"arguments":args.to_string()}});
            let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
            Some(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        },
    );
    settings(&home.join("user"), profile(&provider.url()));
    let (status, stdout, stderr) = invoke(command(home).args([
        "--direct-provider",
        "--json",
        "--tools",
        "agent",
        "launch the probe",
    ]))
    .await;
    #[cfg(target_os = "linux")]
    assert_eq!(
        std::fs::read_to_string(home.join("checkout-canary")).unwrap(),
        "checked"
    );
    assert_eq!(status, 0, "{stderr}");
    assert!(!stdout.contains(KEY) && !stderr.contains(KEY));
    let requests = provider.requests.lock().unwrap();
    assert!(requests.len() >= 4, "requests: {}", requests.len());
    for request in requests.iter() {
        assert!(request
            .headers
            .iter()
            .any(|(key, value)| key == "authorization" && value == &format!("Bearer {KEY}")));
        assert!(!request.body.to_string().contains(KEY));
    }
    let bash_result = requests
        .iter()
        .find_map(|req| {
            req.body["messages"]
                .as_array()
                .and_then(|msgs| msgs.iter().find(|m| m["tool_call_id"] == "bash"))
        })
        .expect("child bash tool result request");
    let content = bash_result["content"].to_string();
    assert!(content.contains("SAWYER_TEST_SENTINEL=inherited-marker"));
    assert!(!content.contains(KEY_NAME));
    assert!(sessions_contain_no_key(&home.join("sessions")) >= 2);
}

#[tokio::test]
async fn platform_invalid_profile_refuses_without_contacting_the_provider() {
    let home = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    for (field,value,text) in [
        ("baseUrl",json!(format!("{address}/v1/chat/completions")),"invalid providerProfile.baseUrl. Use an HTTP or HTTPS base URL, optionally ending in /v1."),
        ("api",json!("unknown"),"providerProfile.api must be openai-completions, openai-responses, or anthropic-messages."),
        ("model",Value::Null,"invalid providerProfile in your user settings. Check the profile field names and types."),
        ("extra",json!("x"),"invalid providerProfile in your user settings. Check the profile field names and types."),
        ("contextWindow",json!(0),"providerProfile.contextWindow and providerProfile.maxTokens must both be greater than zero."),
        ("maxTokens",json!(40000),"providerProfile.maxTokens must not exceed providerProfile.contextWindow."),
    ] {
        let mut model = profile(&address);
        model[field] = value;
        settings(&home.path().join("user"), model);
        for mode in ["print","json"] {
            assert_eq!(invoke(command(home.path()).args(["--mode",mode,"hello"])).await,
                (2,String::new(),format!("sawyer: {text}\n")));
        }
    }
    settings(&home.path().join("user"), profile(&address));
    for mode in ["print", "json"] {
        let empty = invoke(
            command(home.path())
                .env(KEY_NAME, "")
                .args(["--mode", mode, "hello"]),
        )
        .await;
        assert_eq!(
            empty,
            (
                2,
                String::new(),
                "sawyer: providerProfile.apiKeyEnv names an unset or empty environment variable.\n"
                    .into()
            )
        );
        let conflicting = invoke(command(home.path()).args([
            "--mode",
            mode,
            "--direct-provider",
            "--model-catalog-url",
            &format!("{address}/agent/model-catalog"),
            "hello",
        ]))
        .await;
        assert_eq!(conflicting, (2, String::new(),
            "sawyer: --direct-provider and --model-catalog-url cannot be used together.\nRun `sawyer --help`.\n".into()));
    }
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn platform_direct_http_errors_hide_the_body_and_do_not_follow_redirects() {
    for status in [401, 307] {
        let dir = tempfile::tempdir().unwrap();
        let provider = TcpListener::bind("127.0.0.1:0").unwrap();
        let redirected = TcpListener::bind("127.0.0.1:0").unwrap();
        let location = format!("http://{}/other", redirected.local_addr().unwrap());
        settings(
            &dir.path().join("user"),
            profile(&format!("http://{}", provider.local_addr().unwrap())),
        );
        let server = std::thread::spawn(move || {
            let (mut socket, _) = provider.accept().unwrap();
            let req = fixture::read(&mut socket);
            assert!(req
                .headers
                .iter()
                .any(|(name, value)| name == "authorization" && value == &format!("Bearer {KEY}")));
            write!(socket,"HTTP/1.1 {status} Fixture\r\nLocation: {location}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{KEY}",KEY.len()).unwrap();
        });
        let (code, stdout, stderr) =
            invoke(command(dir.path()).args(["--json", "--no-tools", "hello"])).await;
        assert_eq!(code, 1);
        assert!(stdout.contains(&format!("HTTP {status}")));
        assert!(!stdout.contains(KEY) && !stderr.contains(KEY));
        assert!(sessions_contain_no_key(&dir.path().join("sessions")) > 0);
        server.join().unwrap();
        redirected.set_nonblocking(true).unwrap();
        assert_eq!(
            redirected.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[tokio::test]
async fn platform_direct_overflow_compacts_and_retries_without_exposing_the_error_body() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut model = profile(&format!("http://{}", listener.local_addr().unwrap()));
    model["contextWindow"] = json!(1_000_000);
    settings(&home.join("user"), model);

    // A completed answer and enough earlier history for a real compaction.
    let stamp = "2026-01-01T00:00:00Z";
    let seed = home.join("stamp_fixture.jsonl");
    let mut file = std::fs::File::create(&seed).unwrap();
    writeln!(
        file,
        "{}",
        json!({"type":"session","id":"fixture","version":3,"timestamp":stamp,"cwd":home})
    )
    .unwrap();
    for i in 0..6 {
        let text = format!("Prior message {i} {}", "x".repeat(18432));
        let message = if i == 5 {
            json!({"role":"assistant","content":[{"type":"text","text":text}],"api":"openai-completions","provider":"openai","model":"fixture","stopReason":"stop","timestamp":0,"usage":sawyer_ai::Usage {input:24000, output:3000,total_tokens:27000,..Default::default()}})
        } else {
            json!({"role":"user","content":text,"timestamp":0})
        };
        writeln!(file, "{}", json!({"type":"message","id":format!("e{i}"),"parentId":(i>0).then(||format!("e{}",i-1)),"timestamp":stamp,"message":message})).unwrap();
    }
    drop(file);
    let server = std::thread::spawn(move || {
        for step in 0..3 {
            let (mut socket, _) = listener.accept().unwrap();
            let req = fixture::read(&mut socket);
            assert_eq!(req.path, "/v1/chat/completions");
            assert!(req
                .headers
                .iter()
                .any(|(k, v)| k == "authorization" && v == &format!("Bearer {KEY}")));
            let messages = &req.body["messages"];
            assert!(!messages.to_string().contains(KEY));
            let main = messages
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["content"] == "NEW REQUEST");
            assert_eq!(main, step != 1, "expected main, summary, main");
            if step == 0 {
                reply(
                    &mut socket,
                    400,
                    &json!({"error":{"message":format!("Maximum context length exceeded. {KEY}")}})
                        .to_string(),
                );
            } else {
                if step == 2 {
                    assert!(messages.to_string().contains("visible partial"));
                }
                reply(
                    &mut socket,
                    200,
                    &fixture::response("openai-completions", true),
                );
            }
        }
    });
    let (code, stdout, stderr) = invoke(
        command(home)
            .arg("--session")
            .arg(seed)
            .args(["--json", "NEW REQUEST"]),
    )
    .await;
    assert_eq!(code, 0, "{stderr}");
    assert!(!stderr.contains("no host tool binding"));
    assert!(stdout.contains("visible partial"));
    assert!(!stdout.contains(KEY) && !stderr.contains(KEY));
    assert!(sessions_contain_no_key(&home.join("sessions")) > 0);
    server.join().unwrap();
}

#[tokio::test]
async fn platform_fresh_direct_run_with_default_tools_prints_no_host_notice() {
    for mode in ["print", "json"] {
        let home = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        settings(
            &home.path().join("user"),
            profile(&format!("http://{}", listener.local_addr().unwrap())),
        );
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let body = fixture::read(&mut socket).body;
            let tools = body["tools"].as_array().unwrap();
            assert!(tools.iter().any(|tool| tool["function"]["name"] == "read"));
            assert!(!tools
                .iter()
                .any(|tool| tool["function"]["name"] == "fetch_url"));
            reply(
                &mut socket,
                200,
                &fixture::response("openai-completions", true),
            );
        });
        let (code, stdout, stderr) =
            invoke(command(home.path()).args(["--mode", mode, "hello"])).await;
        assert_eq!(code, 0, "{stderr}");
        assert!(stdout.contains("visible partial"));
        assert!(!stderr.contains("no host tool binding"));
        server.join().unwrap();
    }
}

#[tokio::test]
async fn platform_acp_exit_preserves_another_commands_checkout_and_reclaims_it_after_a_crash() {
    for crash in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let temp = home.join("tmp");
        std::fs::create_dir(&temp).unwrap();
        sawyer_gitdir::fixture::seed_repository(home).unwrap();
        let waiting = std::sync::Arc::new(tokio::sync::Notify::new());
        let reached = waiting.clone();
        let (finish, release) = std::sync::mpsc::channel();
        let provider = fixture::Server::with_request_sse(
            "openai-completions",
            "fixture",
            move |round, body| {
                if round == 1 {
                    let args = json!({"description":"probe", "subagent_type":"general-purpose",
                                      "prompt":"hold the child", "isolation":"worktree"});
                    let call = json!({"index":0,"id":"launch","type":"function",
                                      "function":{"name":"agent","arguments":args.to_string()}});
                    let chunk = json!({"id":"fixture","choices":[{"index":0,
                        "delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
                    return Some(format!("data: {chunk}\n\ndata: [DONE]\n\n"));
                }
                if !body["tools"].to_string().contains("\"name\":\"agent\"") {
                    reached.notify_one();
                    release.recv_timeout(Duration::from_secs(25)).unwrap();
                    if crash {
                        return None;
                    }
                }
                Some(fixture::response("openai-completions", true))
            },
        );
        settings(&home.join("user"), profile(&provider.url()));
        let make_command = |acp: bool| {
            let mut cmd = command(home);
            if acp {
                cmd.arg("acp");
            }
            cmd.env("TMPDIR", &temp)
                .env("TEMP", &temp)
                .env("TMP", &temp)
                .args(["--direct-provider", "--no-session", "--tools", "agent"]);
            cmd
        };
        let mut parent = make_command(false)
            .args(["-p", "launch the child"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(15), waiting.notified())
            .await
            .unwrap();
        let admin = std::fs::read_dir(home.join(".git/worktrees"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let gitfile = std::fs::read_to_string(admin.path().join("gitdir")).unwrap();
        let gitfile = Path::new(gitfile.trim_end());
        assert!(gitfile.is_file());
        idle_acp(make_command(true), home).await;
        assert!(
            gitfile.is_file(),
            "an unrelated command removed the running child's checkout"
        );
        if crash {
            parent.kill().await.unwrap();
        }
        finish.send(()).unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(15), parent.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        if crash {
            assert!(!ended.status.success());
            assert!(gitfile.is_file());
            idle_acp(make_command(true), home).await;
        } else {
            assert!(
                ended.status.success(),
                "{}",
                String::from_utf8_lossy(&ended.stderr)
            );
        }
        assert!(!gitfile.exists());
    }
}
