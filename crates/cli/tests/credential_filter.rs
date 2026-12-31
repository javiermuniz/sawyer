//! Check header expansion and shell inheritance in the same run.
#[allow(dead_code)]
#[path = "support/mcp_http.rs"]
mod mcp_http;

use mcp_http::{http, Server};
use serde_json::json;

#[test]
fn platform_shell_does_not_inherit_mcp_or_provider_credentials() {
    let first = Server::start(&["first_tool"]);
    let second = Server::start(&["second_tool"]);
    let third = Server::start(&["third_tool"]);
    let model = http::Server::with_sse("openai-completions", "fixture", |round| {
        if round != 1 {
            return Some(http::response("openai-completions", true));
        }
        let command = if cfg!(windows) {
            "set"
        } else {
            "env && sh -c env"
        };
        let args = json!({"command":command,"description":"Check inherited variables"});
        let call = json!({"index":0,"id":"probe","type":"function","function":{"name":"bash","arguments":args.to_string()}});
        let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
        Some(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    });
    let home = tempfile::tempdir().unwrap();
    let config = json!({"mcpServers":{"one":{"url":first.url,"headers":{
        "Authorization":"Bearer ${HOST_TOKEN}:${PART}:${PART}"
    }}}});
    let extra = home.path().join("extra.json");
    std::fs::write(
        &extra,
        json!({"mcpServers":{"two":{"url":second.url,"headers":{
            "Authorization":"Bearer ${SECOND_TOKEN}"
        }}}})
        .to_string(),
    )
    .unwrap();
    let output = mcp_http::headless(home.path(), &model.url(), &config)
        .env("PART", "private-part")
        .env("SECOND_TOKEN", "private-second")
        .env("THIRD_TOKEN", "private-third")
        .env("SAWYER_MCP_CONFIG", json!({"mcpServers":{"three":{"url":third.url,"headers":{"Authorization":"Bearer ${THIRD_TOKEN}"}}}}).to_string())
        .env("SAWYER_MCP_TOKEN_ENV", "LAUNCH_GRANT")
        .env("LAUNCH_GRANT", "private-grant")
        .env("OPENAI_API_KEY", "private-openai")
        .env("OPENROUTER_API_KEY", "private-openrouter")
        .env("ANTHROPIC_API_KEY", "private-anthropic")
        .env("XAI_API_KEY", "private-xai")
        .env("KEEP_ME", "visible-marker")
        .arg("--mcp-config")
        .arg(extra)
        .args(["--tools", "bash", "--json", "hello"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for (server, expected) in [
        (
            &first,
            "Bearer from-the-environment:private-part:private-part",
        ),
        (&second, "Bearer private-second"),
        (&third, "Bearer private-third"),
    ] {
        let seen = server.seen.lock().unwrap();
        assert!(!seen.is_empty());
        assert!(seen
            .iter()
            .all(|(_, auth, _)| auth.as_deref() == Some(expected)));
    }
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].body["messages"]
        .to_string()
        .contains("KEEP_ME=visible-marker"));
    for request in requests.iter() {
        let payload = format!("{:?} {}", request.headers, request.body);
        assert!(!payload.contains(mcp_http::HOST_TOKEN));
        assert!(!payload.contains("private-"));
        assert!(!payload.contains("SAWYER_MCP_CONFIG="));
    }
}
