//! `--mcp-config`: the tools of host-named MCP servers join the run.
#[allow(dead_code)]
#[path = "support/mcp_http.rs"]
mod mcp_http;
use mcp_http::{http as fixture, Server};
use serde_json::{json, Value};
use std::{path::Path, process::Output};

fn tool_call(name: &str) -> String {
    let call = json!({"index":0,"id":"invoke","type":"function","function":{"name":name,"arguments":"{}"}});
    let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

fn run(home: &Path, model: &str, config: &Value, extra: &[&str]) -> Output {
    mcp_http::headless(home, model, config)
        .arg("--json")
        .args(extra)
        .arg("hello")
        .output()
        .expect("MCP fixture")
}

#[path = "support/acp.rs"]
mod acp;

#[tokio::test]
async fn platform_acp_session_http_mcp_binds_only_selected_tools() {
    let server = Server::start(&["http_selected", "http_excluded"]);
    let model = fixture::Server::with_sse("openai-completions", "fixture", |n| {
        Some(if n == 1 {
            tool_call("http_selected")
        } else {
            fixture::response("openai-completions", true)
        })
    });
    let home = tempfile::tempdir().unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.env_clear()
        .envs(std::env::var_os("SystemRoot").map(|v| ("SystemRoot", v)))
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("SAWYER_CONFIG_DIR", home.path())
        .current_dir(home.path())
        .args([
            "acp",
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", model.url()),
            "--no-skills",
            "--no-context-files",
            "--tools",
            "http_selected",
            "--allow-tools",
            "http_selected",
        ]);
    let (_child, mut c, _) = acp::Client::initialize(&mut cmd, home.path(), json!({})).await;
    let session=c.call("session/new",json!({"cwd":home.path(),"mcpServers":[{"type":"http","name":"remote","url":server.url,"headers":[{"name":"Authorization","value":"Bearer fixture"}]}]})).await;
    c.session = session["sessionId"].clone();
    c.prompt(json!(1), "call the selected tool", None).await;
    assert_eq!(
        c.response(json!(1)).await["result"]["stopReason"],
        "end_turn"
    );
    c.session = c
        .call("session/new", json!({"cwd":home.path(),"mcpServers":[]}))
        .await["sessionId"]
        .clone();
    c.prompt(json!(2), "check the other session", None).await;
    assert_eq!(
        c.response(json!(2)).await["result"]["stopReason"],
        "end_turn"
    );
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let tools = requests[0].body["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["function"]["name"], "http_selected");
    assert!(requests[1].body["messages"]
        .to_string()
        .contains("host says hello"));
    assert!(requests[2].body["tools"]
        .as_array()
        .is_none_or(Vec::is_empty));
    assert_eq!(
        server.methods(),
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call"
        ]
    );
    for (_, auth, _) in server.seen.lock().unwrap().iter() {
        assert_eq!(auth.as_deref(), Some("Bearer fixture"));
    }
}

fn config(url: &str) -> Value {
    json!({"mcpServers":{"host":{
        "url": url,
        "headers": {"Authorization": "Bearer ${HOST_TOKEN}"},
        "callTimeoutSeconds": 3600
    }}})
}

#[test]
fn platform_configured_tools_replace_the_builtins_and_answer_calls() {
    let server = Server::start(&["host_echo", "host_other"]);
    let model = fixture::Server::with_sse("openai-completions", "fixture", |round| {
        Some(match round {
            1 => tool_call("host_echo"),
            _ => fixture::response("openai-completions", true),
        })
    });
    let home = tempfile::tempdir().unwrap();
    let output = run(
        home.path(),
        &model.url(),
        &config(&server.url),
        &["--no-builtin-tools"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    // No built-in tool acts, so no warning about shell commands.
    assert!(!stderr.contains("shell commands"), "{stderr}");

    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let offered: Vec<_> = requests[0].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(offered, ["host_echo", "host_other"]);
    let result = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("a tool result");
    assert!(result.to_string().contains("host says hello"), "{result}");

    assert_eq!(
        server.methods(),
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call"
        ]
    );
    for (method, auth, params) in server.seen.lock().unwrap().iter() {
        assert_eq!(
            auth.as_deref(),
            Some("Bearer from-the-environment"),
            "{method}"
        );
        if method == "tools/call" {
            assert_eq!(params["name"], "host_echo");
        }
    }
}

#[cfg(unix)]
#[test]
fn platform_plan_mode_calls_only_the_tool_granted_by_its_launcher() {
    let launch = Server::start(&["lookup", "change"]);
    let file = Server::start(&["other"]);
    let model = fixture::Server::with_sse("openai-completions", "fixture", |round| {
        let answer =
            |text| fixture::response("openai-completions", true).replace("visible partial", text);
        Some(match round {
            1 => answer("catalog-ready"),
            2 => tool_call("change"),
            3 => tool_call("lookup"),
            _ => answer("lookup-finished"),
        })
    });
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("file.json"), config(&file.url).to_string()).unwrap();
    let launcher = json!({
        "mcpServers":{"workspace":{"url":launch.url}},
        "policies":{"workspace":{"planTools":["lookup", "other"]}}
    });
    let output = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/plan_mcp.py"
        ))
        .arg(env!("CARGO_BIN_EXE_sawyer"))
        .args([
            "-i",
            "--no-session",
            "--no-skills",
            "--no-context-files",
            "--no-builtin-tools",
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", model.url()),
            "--mcp-config",
            "file.json",
            "ready",
        ])
        .current_dir(home.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("TERM", "xterm-256color")
        .env("LANG", "C.UTF-8")
        .env("HOME", home.path())
        .env("SAWYER_CONFIG_DIR", home.path())
        .env("HOST_TOKEN", mcp_http::HOST_TOKEN)
        .env("SAWYER_MCP_CONFIG", launcher.to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = model.requests.lock().unwrap();
    let names = |i: usize| {
        requests[i].body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(requests.len(), 4);
    assert_eq!(names(0), ["other", "lookup", "change"]);
    for i in 1..4 {
        assert_eq!(names(i), ["lookup", "present_plan"]);
    }
    assert!(requests[3].body["messages"]
        .to_string()
        .contains("host says hello"));
    assert_eq!(
        launch.methods(),
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call"
        ]
    );
    assert_eq!(
        launch.seen.lock().unwrap().last().unwrap().2["name"],
        "lookup"
    );
    assert!(!file.methods().iter().any(|m| m == "tools/call"));
}

#[test]
fn platform_a_used_name_or_a_missing_secret_stops_the_run() {
    let home = tempfile::tempdir().unwrap();
    let model = fixture::Server::new("openai-completions", true);

    let server = Server::start(&["read"]);
    let output = run(home.path(), &model.url(), &config(&server.url), &[]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("sawyer: --mcp-config: server host: tool read is already used"),
        "{stderr}"
    );

    let mut missing = config(&server.url);
    missing["mcpServers"]["host"]["headers"]["Authorization"] = json!("Bearer ${UNSET_TOKEN}");
    let output = run(home.path(), &model.url(), &missing, &[]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("environment variable UNSET_TOKEN is not set"),
        "{stderr}"
    );
    assert!(model.requests.lock().unwrap().is_empty());
}
