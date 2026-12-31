//! The first real provider request observes only the completed launch catalogs.
#[allow(dead_code)]
#[path = "support/headless_provider.rs"]
mod fixture;
use serde_json::{json, Value};
use std::{
    io::Write,
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn reply(socket: &mut TcpStream, status: &str, body: &str) {
    write!(socket,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).expect("reply to fixture request");
}
fn server(url: &str) -> Value {
    json!({"type":"http", "url":url, "headers":{"Authorization":"Bearer ${FIXTURE_MCP_GRANT}"}})
}

fn catalog_endpoint(
    name: &'static str,
    call: bool,
    extra: &'static [&'static str],
) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture listener");
    let address = format!(
        "http://{}/mcp",
        listener.local_addr().expect("read fixture address")
    );
    listener
        .set_nonblocking(true)
        .expect("bound discovery wait");
    let task = std::thread::spawn(move || {
        let discovery_deadline = Instant::now() + Duration::from_secs(5);
        for method in ["initialize", "notifications/initialized", "tools/list"]
            .into_iter()
            .chain(call.then_some("tools/call"))
        {
            // A tool call follows provider turns and can require a Git worktree.
            // Its fixture watchdog begins after discovery has finished.
            let deadline = if method == "tools/call" {
                Instant::now() + Duration::from_secs(30)
            } else {
                discovery_deadline
            };
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("expected discovery request {method}: {e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .expect("set fixture timeout");
            let req = fixture::read(&mut socket);
            assert_eq!(req.body["method"], method);
            assert!(req
                .headers
                .iter()
                .any(|(k, v)| k == "authorization" && v == "Bearer synthetic-launch"));
            assert!(!req
                .headers
                .iter()
                .any(|(key, _)| key.ends_with("-mcp-view") || key.ends_with("-launch-tools")));
            if method == "notifications/initialized" {
                reply(&mut socket, "202 Accepted", "");
                continue;
            }
            let result = if method == "initialize" {
                json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}})
            } else if method == "tools/call" {
                assert_eq!(req.body["params"]["name"], name);
                assert_eq!(
                    req.body["params"]["arguments"],
                    if name == "brief_update" {
                        json!({"goal":"bound child"})
                    } else {
                        json!({"topic":"bound child"})
                    }
                );
                assert!(req.body["params"]["_meta"]["progressToken"].is_string());
                if name == "research" {
                    // This call starts after discovery and must outlive its one-second budget.
                    std::thread::sleep(Duration::from_millis(1100));
                }
                json!({"content":[{"type":"text","text":"bound child result"}],"isError":false,
                    "_meta":{"sawyer/surface":{"version":1,"event":{"kind":"canvas","path":"fixture.html"}}}})
            } else {
                let tools: Vec<_> = std::iter::once(name).chain(extra.iter().copied())
                    .map(|name| json!({"name":name,"description":"Discovered remote definition","inputSchema":{"type":"object"}})).collect();
                json!({"tools":tools})
            };
            reply(
                &mut socket,
                "200 OK",
                &json!({"jsonrpc":"2.0","id":req.body["id"],"result":result}).to_string(),
            );
        }
    });
    (address, task)
}

fn command(home: &Path, url: &str, selected: Option<&str>) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.env_clear()
        // The fixture uses Winsock for the catalog and Git for child worktrees.
        .envs(
            ["SystemRoot", "PATH"]
                .into_iter()
                .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
        )
        .env("SAWYER_MCP_TOKEN_ENV", "FIXTURE_MCP_GRANT")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", home)
        .current_dir(home)
        .stdin(Stdio::null())
        .args([
            "--model-catalog-url",
            &format!("{url}/agent/model-catalog"),
            "--no-session",
            "--no-context-files",
            "--no-skills",
            "--json",
        ]);
    if let Some(names) = selected {
        cmd.args(["--tools", names]);
    }
    cmd.arg("hello");
    cmd
}

#[test]
fn platform_headless_mcp_discovery_keeps_successful_branches_and_local_work() {
    for scenario in [
        "both",
        "refused",
        "silent",
        "absent",
        "both-refused",
        "both-silent",
        "unbound",
    ] {
        let home = tempfile::tempdir().unwrap();
        let provider = fixture::Server::new("openai-completions", true);
        let mut cmd = command(
            home.path(),
            &provider.url(),
            Some("read,mcp_search,research"),
        );
        let mut tasks = Vec::new();
        // Keep the silent listener and its accepted socket alive through process exit.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let silent_url = format!("http://{}/mcp", silent.local_addr().unwrap());
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let refused = format!("http://{}/mcp", closed.local_addr().unwrap());
        drop(closed);
        if scenario != "unbound" {
            cmd.env("FIXTURE_MCP_GRANT", "synthetic-launch");
        } else {
            cmd.env("TEST_UNUSED_MCP_TOKEN", "unused-legacy-token");
        }
        let mut servers = json!({});
        if matches!(scenario, "both" | "refused" | "silent" | "absent") {
            let (url, task) = catalog_endpoint("mcp_search", false, &[]);
            servers["one"] = server(&url);
            tasks.push(task);
        } else if scenario == "both-silent" {
            servers["one"] = server(&format!("{silent_url}/one"));
        } else if scenario == "both-refused" {
            servers["one"] = server(&refused);
        }
        match scenario {
            "both" => {
                let (url, task) = catalog_endpoint("research", false, &[]);
                servers["two"] = server(&url);
                tasks.push(task);
            }
            "silent" | "both-silent" => servers["two"] = server(&silent_url),
            "absent" | "unbound" => {}
            _ => servers["two"] = server(&refused),
        }
        cmd.env(
            "SAWYER_MCP_CONFIG",
            json!({"mcpServers":servers}).to_string(),
        );
        let result = cmd.output().unwrap();
        assert!(
            result.status.success(),
            "{scenario}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("visible partial"));
        for task in tasks {
            task.join().unwrap();
        }
        silent.set_nonblocking(true).unwrap();
        // A timed-out handshake can send a cancellation before the client exits.
        // Count discovery requests, not TCP connections. Unbound endpoints must receive neither.
        let mut initialized = Vec::new();
        let mut cancelled = Vec::new();
        loop {
            let mut socket = match silent.accept() {
                Ok((socket, _)) => socket,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("{scenario}: accept discovery connection: {e}"),
            };
            assert!(
                matches!(scenario, "silent" | "both-silent"),
                "unexpected connection in {scenario}"
            );
            socket.set_nonblocking(false).unwrap();
            // The client can exit after connecting but before writing its cleanup notification.
            if socket.peek(&mut [0]).unwrap() == 0 {
                continue;
            }
            let req = fixture::read(&mut socket);
            let connector = req.path.ends_with("/one");
            match req.body["method"].as_str() {
                Some("initialize") => initialized.push((connector, req.body["id"].clone())),
                Some("notifications/cancelled") => {
                    cancelled.push((connector, req.body["params"]["requestId"].clone()))
                }
                _ => panic!("{scenario}: unexpected request: {}", req.body),
            }
        }
        let mut branches: Vec<_> = initialized
            .iter()
            .map(|(connector, _)| *connector)
            .collect();
        branches.sort_unstable();
        let expected: &[bool] = match scenario {
            "silent" => &[false],
            "both-silent" => &[false, true],
            _ => &[],
        };
        assert_eq!(branches, expected, "{scenario}");
        for ticket in cancelled {
            let position = initialized
                .iter()
                .position(|t| *t == ticket)
                .expect("cancellation must match one discovery request");
            initialized.swap_remove(position);
        }
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let definitions = requests[0].body["tools"].as_array().unwrap();
        let names: Vec<_> = definitions
            .iter()
            .map(|v| v["function"]["name"].as_str().unwrap())
            .collect();
        let mut expected = vec!["read"];
        if !matches!(scenario, "both-refused" | "both-silent" | "unbound") {
            expected.push("mcp_search");
        }
        if scenario == "both" {
            expected.push("research");
        }
        assert_eq!(names, expected, "{scenario}");
        for remote in &definitions[1..] {
            assert_eq!(
                remote["function"]["description"],
                Value::from("Discovered remote definition")
            );
        }
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(!stderr.contains("Unavailable tools:"));
        let expected = match scenario {
            "both-refused" | "both-silent" => 2,
            "refused" | "silent" => 1,
            _ => 0,
        };
        assert_eq!(
            stderr.matches("sawyer: MCP server").count(),
            expected,
            "{stderr}"
        );
    }
}

#[test]
fn platform_a_model_catalog_does_not_select_tools_or_contact_legacy_endpoints() {
    let home = tempfile::tempdir().unwrap();
    let provider = fixture::Server::new("openai-completions", true);
    let absent = TcpListener::bind("127.0.0.1:0").unwrap();
    absent.set_nonblocking(true).unwrap();
    let url = format!("http://{}/mcp", absent.local_addr().unwrap());
    for (selection, missing) in [
        (
            None,
            "canvas_show, mcp_search, mcp_call, brief_update, research, fetch_url",
        ),
        (Some("canvas_show,read,mcp_call"), "canvas_show, mcp_call"),
        (Some("read"), ""),
    ] {
        let output = command(home.path(), &provider.url(), selection)
            .env("SAWYER_CANVAS_OSC", "1")
            .env("SAWYER_CONNECTOR_MCP_URL", &url)
            .env("SAWYER_SURFACE_MCP_URL", &url)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        let notices: Vec<_> = stderr
            .lines()
            .filter(|s| s.contains("Unavailable tools:"))
            .collect();
        assert!(notices.is_empty());
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains("Unavailable tools:"));
        let requests = provider.requests.lock().unwrap();
        let offered = requests.last().unwrap().body["tools"].as_array().unwrap();
        assert!(offered.iter().any(|t| t["function"]["name"] == "read"));
        for name in missing.split(", ").filter(|name| !name.is_empty()) {
            assert!(offered.iter().all(|t| t["function"]["name"] != name));
        }
    }
    assert_eq!(provider.requests.lock().unwrap().len(), 3);
    assert_eq!(
        absent.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn platform_only_the_granted_server_can_send_a_surface() {
    for trusted in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let provider = fixture::Server::with_sse("openai-completions", "fixture", |round| {
            if round != 1 {
                return Some(fixture::response("openai-completions", true));
            }
            let args = json!({"topic":"bound child"});
            let call = json!({"index":0,"id":"show","type":"function","function":{"name":"preview","arguments":args.to_string()}});
            let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
            Some(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        });
        let (url, task) = catalog_endpoint("preview", true, &[]);
        let (other, other_task) = catalog_endpoint("lookup", false, &[]);
        let grant = if trusted { "one" } else { "two" };
        let config = json!({"mcpServers":{"one":server(&url),"two":server(&other)},
            "policies":{(grant):{"surfaceTools":["preview"]}}});
        let result = command(home.path(), &provider.url(), Some("preview"))
            .env("SAWYER_CANVAS_OSC", "1")
            .env("FIXTURE_MCP_GRANT", "synthetic-launch")
            .env("SAWYER_MCP_CONFIG", config.to_string())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        task.join().unwrap();
        other_task.join().unwrap();
        let stdout = String::from_utf8(result.stdout).unwrap();
        assert_eq!(
            stdout.matches("\x1b]5379;canvas;").count(),
            usize::from(trusted)
        );
    }
}

#[test]
fn platform_launcher_collision_names_the_configuration_source() {
    let home = tempfile::tempdir().unwrap();
    let provider = fixture::Server::new("openai-completions", true);
    let (url, task) = catalog_endpoint("read", false, &[]);
    let output = command(home.path(), &provider.url(), None)
        .env("FIXTURE_MCP_GRANT", "synthetic-launch")
        .env(
            "SAWYER_MCP_CONFIG",
            json!({"mcpServers":{"fixture":server(&url)}}).to_string(),
        )
        .output()
        .unwrap();
    task.join().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("SAWYER_MCP_CONFIG: server fixture: tool read is already used"),
        "{stderr}"
    );
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[test]
fn platform_implicit_children_inherit_only_default_grants() {
    let home = tempfile::tempdir().unwrap();
    let (url, task) = catalog_endpoint("lookup", false, &["index", "ungranted"]);
    let provider = fixture::Server::with_sse("openai-completions", "fixture", |round| {
        Some(if round == 1 {
            fixture::tool_call_sse(
                "launch",
                "agent",
                json!({
                    "description":"lookup", "subagent_type":"general-purpose", "prompt":"find topic"
                }),
            )
        } else {
            fixture::response("openai-completions", true)
        })
    });
    let config = json!({"mcpServers":{"fixture":server(&url)},"policies":{"fixture":{
        "childTools":["lookup"], "explicitChildTools":["index"]
    }}});
    let output = command(home.path(), &provider.url(), Some("agent"))
        .env("FIXTURE_MCP_GRANT", "synthetic-launch")
        .env("SAWYER_MCP_CONFIG", config.to_string())
        .output()
        .unwrap();
    task.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = provider.requests.lock().unwrap();
    assert!(requests.len() >= 3, "requests: {}", requests.len());
    let child_req = requests
        .iter()
        .find(|r| !r.body["tools"].to_string().contains("\"name\":\"agent\""))
        .expect("child request");
    let tools = child_req.body["tools"].as_array().unwrap();
    let has = |name: &str| tools.iter().any(|t| t["function"]["name"] == name);
    assert!(has("lookup"));
    assert!(!has("index"));
    assert!(!has("ungranted"));
}

#[test]
fn platform_child_selects_its_own_bound_tools_and_never_uses_a_native_fallback() {
    for (name, selection, bound) in [
        ("research", "agent", true),
        ("brief_update", "agent", true),
        ("brief_update", "agent", false),
        ("code_map", "agent", true),
        ("code_map", "agent,read", false),
        ("ungranted", "agent", false),
    ] {
        let home = tempfile::tempdir().unwrap();
        let agents = home.path().join("agents");
        std::fs::create_dir(&agents).unwrap();
        let isolation = if name == "brief_update" && bound {
            sawyer_gitdir::fixture::seed_repository(home.path()).expect("seed worktree repository");
            "isolation: worktree\n"
        } else {
            ""
        };
        std::fs::write(agents.join("lookup.md"), format!("---\ntools: {name}, mcp_call, hidden, read\ndisallowed_tools: mcp_call\n{isolation}---\nLook up a topic.")).unwrap();
        let provider = fixture::Server::with_request_sse(
            "openai-completions",
            "fixture",
            move |round, body| {
                let messages = body["messages"].to_string();
                let is_child = !body["tools"].to_string().contains("\"name\":\"agent\"");
                let already_invoked = messages.contains("\"tool_call_id\":\"invoke\"");
                Some(if round == 1 {
                    fixture::tool_call_sse(
                        "launch",
                        "agent",
                        json!({"description":"lookup","subagent_type":"lookup","prompt":"find topic"}),
                    )
                } else if bound && is_child && !already_invoked {
                    fixture::tool_call_sse(
                        "invoke",
                        name,
                        if name == "brief_update" {
                            json!({"goal":"bound child"})
                        } else {
                            json!({"topic":"bound child"})
                        },
                    )
                } else {
                    fixture::response("openai-completions", true)
                })
            },
        );
        let worktree_temp = tempfile::tempdir().unwrap();
        let mut cmd = command(home.path(), &provider.url(), Some(selection));
        for variable in ["TEMP", "TMP", "TMPDIR"] {
            cmd.env(variable, worktree_temp.path());
        }
        let endpoint = (bound || name != "brief_update").then(|| {
            let (url, task) = catalog_endpoint(name, bound, &["mcp_call", "hidden"]);
            let config = json!({"mcpServers":{"fixture":server(&url)},"policies":{"fixture":{
                "childTools":["research", "brief_update", "mcp_call"],
                "explicitChildTools":["code_map", "hidden"], "excludeTools":["hidden"]
            }}});
            cmd.env("FIXTURE_MCP_GRANT", "synthetic-launch")
                .env("SAWYER_MCP_CONFIG", config.to_string());
            task
        });
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = provider.requests.lock().unwrap();
        assert!(
            requests.len() >= if bound { 4 } else { 3 },
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        if let Some(task) = endpoint {
            task.join().expect("bound child used its tool endpoint");
        }
        let names = |request: &fixture::Request| -> Vec<String> {
            request.body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
                .collect()
        };
        assert!(!names(&requests[0]).contains(&name.to_owned()));
        assert!(names(&requests[0]).contains(&"agent".to_owned()));
        let child_reqs: Vec<&fixture::Request> = requests
            .iter()
            .filter(|r| !r.body["tools"].to_string().contains("\"name\":\"agent\""))
            .collect();
        if bound {
            assert_eq!(names(child_reqs[0]), [name, "read"]);
            assert_eq!(
                child_reqs[0].body["tools"][0]["function"]["description"],
                "Discovered remote definition"
            );
            assert!(child_reqs[1].body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "tool"
                    && m["content"].to_string().contains("bound child result")));
        } else {
            assert_eq!(names(child_reqs[0]), ["read"]);
        }
    }
}

#[cfg(unix)]
#[test]
fn platform_branch_brief_refreshes_between_requests_and_on_resume() {
    let result = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/launch_context.py"
        ))
        .arg(env!("CARGO_BIN_EXE_sawyer"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn platform_unknown_tools_are_discovered_without_slots_and_filtered_by_selection() {
    let home = tempfile::tempdir().unwrap();
    let provider = fixture::Server::new("openai-completions", true);
    let (url, task) = catalog_endpoint("visible", false, &["unslotted", "private", "hidden"]);
    let config = json!({"mcpServers":{"fixture":server(&url)},"policies":{"fixture":{"excludeTools":["private"]}}});
    let output = command(
        home.path(),
        &provider.url(),
        Some("read,visible,absent,unslotted,private"),
    )
    .env("FIXTURE_MCP_GRANT", "synthetic-launch")
    .env("SAWYER_MCP_CONFIG", config.to_string())
    .output()
    .unwrap();
    task.join().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("Unavailable tools:"));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let body = &requests[0].body;
    let names: Vec<_> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["read", "visible", "unslotted"]);
    assert!(!body.to_string().contains("SAWYER_MCP_CONFIG"));
    assert!(!body.to_string().contains("synthetic-launch"));
}
