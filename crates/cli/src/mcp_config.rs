//! `--mcp-config <PATH>`: MCP servers that a host names for one run.
//!
//! The file has the common `mcpServers` form:
//!
//! ```json
//! {"mcpServers": {"host": {
//!     "url": "http://127.0.0.1:5288/mcp/chat",
//!     "headers": {"Authorization": "Bearer ${HOST_TOKEN}"},
//!     "callTimeoutSeconds": 3600
//! }}}
//! ```
//!
//! Only streamable HTTP servers are supported. A header value can name an
//! environment variable as `${NAME}`, so that no secret is in the file or on
//! the command line. Every tool that a server lists joins the run with its
//! own name. A name that is already used stops the run, because a silent
//! choice between two tools is never correct.
use std::collections::BTreeMap;

use sawyer_runtime_mcp::HeaderMap;
use serde::Deserialize;

/// The total time of one tool call when the config gives none.
pub const DEFAULT_CALL_SECONDS: u32 = 300;
/// The longest call a config can ask for: one day.
const MAX_CALL_SECONDS: u32 = 86_400;

/// One server, with its headers expanded.
#[derive(Debug)]
pub struct McpServer {
    pub name: String,
    pub url: String,
    pub headers: HeaderMap,
    pub call_seconds: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct File {
    mcp_servers: BTreeMap<String, Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    call_timeout_seconds: Option<u32>,
}

/// Read and check a config file. `env` reads one environment variable.
pub fn load(path: &str, env: impl Fn(&str) -> Option<String>) -> Result<Vec<McpServer>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    parse(&text, |name| {
        let value = env(name)?;
        sawyer_tools::native_env::exclude_tool_env(name);
        Some(value)
    })
    .map_err(|e| format!("{path}: {e}"))
}

fn parse(text: &str, env: impl Fn(&str) -> Option<String>) -> Result<Vec<McpServer>, String> {
    let file: File = serde_json::from_str(text).map_err(|e| e.to_string())?;
    file.mcp_servers
        .into_iter()
        .map(|(name, entry)| server(&name, entry, &env).map_err(|e| format!("server {name}: {e}")))
        .collect()
}

fn server(
    name: &str,
    entry: Entry,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<McpServer, String> {
    if name.trim().is_empty() {
        return Err("the name is empty".into());
    }
    if let Some(kind) = entry.kind.as_deref().filter(|kind| *kind != "http") {
        return Err(format!("type {kind} is not supported; use http"));
    }
    if !(entry.url.starts_with("http://") || entry.url.starts_with("https://")) {
        return Err("the url must start with http:// or https://".into());
    }
    let call_seconds = entry.call_timeout_seconds.unwrap_or(DEFAULT_CALL_SECONDS);
    if !(1..=MAX_CALL_SECONDS).contains(&call_seconds) {
        return Err(format!(
            "callTimeoutSeconds must be 1 to {MAX_CALL_SECONDS}"
        ));
    }
    let mut headers = HeaderMap::new();
    for (key, value) in entry.headers {
        let value = expand(&value, env)?;
        let header = reqwest::header::HeaderName::from_bytes(key.as_bytes())
            .map_err(|_| format!("header {key} has an invalid name"))?;
        let mut value = reqwest::header::HeaderValue::from_str(&value)
            .map_err(|_| format!("header {key} has an invalid value"))?;
        value.set_sensitive(true);
        headers.insert(header, value);
    }
    Ok(McpServer {
        name: name.to_owned(),
        url: entry.url,
        headers,
        call_seconds,
    })
}

/// Replace each `${NAME}` with the value of that environment variable. An
/// unset or empty variable is an error: a header with no secret would fail
/// later, with a less clear message.
fn expand(value: &str, env: &impl Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find('}')
            .ok_or_else(|| "a ${ has no closing }".to_owned())?;
        let name = &after[..end];
        let found = env(name)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("environment variable {name} is not set"))?;
        out.push_str(&found);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        match name {
            "TOKEN" => Some("secret".into()),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
    }

    #[test]
    fn servers_expand_their_headers_and_keep_name_order() {
        let servers = parse(
            r#"{"mcpServers":{
                "b":{"url":"http://127.0.0.1:1/mcp","headers":{"Authorization":"Bearer ${TOKEN}"},"callTimeoutSeconds":3600},
                "a":{"type":"http","url":"https://example.invalid/mcp"}
            }}"#,
            env,
        )
        .unwrap();
        let names: Vec<_> = servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(servers[0].call_seconds, DEFAULT_CALL_SECONDS);
        assert!(servers[0].headers.is_empty());
        assert_eq!(servers[1].call_seconds, 3600);
        let auth = &servers[1].headers["authorization"];
        assert_eq!(auth.to_str().unwrap(), "Bearer secret");
        assert!(auth.is_sensitive());
    }

    #[test]
    fn invalid_servers_name_the_server_and_the_fault() {
        for (text, fault) in [
            (
                r#"{"mcpServers":{"s":{"url":"ftp://x"}}}"#,
                "server s: the url must start",
            ),
            (
                r#"{"mcpServers":{"s":{"type":"stdio","url":"http://x"}}}"#,
                "server s: type stdio",
            ),
            (
                r#"{"mcpServers":{"s":{"url":"http://x","callTimeoutSeconds":0}}}"#,
                "server s: callTimeoutSeconds",
            ),
            (
                r#"{"mcpServers":{"s":{"url":"http://x","headers":{"A":"${MISSING}"}}}}"#,
                "server s: environment variable MISSING",
            ),
            (
                r#"{"mcpServers":{"s":{"url":"http://x","headers":{"A":"${EMPTY}"}}}}"#,
                "server s: environment variable EMPTY",
            ),
            (
                r#"{"mcpServers":{"s":{"url":"http://x","headers":{"A":"${TOKEN"}}}}"#,
                "server s: a ${ has no closing }",
            ),
            (
                r#"{"mcpServers":{"s":{"url":"http://x","command":"run"}}}"#,
                "unknown field `command`",
            ),
            (r#"{"servers":{}}"#, "unknown field `servers`"),
        ] {
            let error = parse(text, env).unwrap_err();
            assert!(error.contains(fault), "{text}: {error}");
        }
    }

    #[test]
    fn expansion_keeps_the_text_around_each_variable() {
        assert_eq!(
            expand("a ${TOKEN} b ${TOKEN}", &env).unwrap(),
            "a secret b secret"
        );
        assert_eq!(expand("no variable", &env).unwrap(), "no variable");
    }
}
