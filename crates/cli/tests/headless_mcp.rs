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
fn endpoint(
    name: &'static str,
    connector: bool,
    call: bool,
) -> (String, std::thread::JoinHandle<()>) {
    catalog_endpoint(name, connector, call, &[])
}

fn catalog_endpoint(
    name: &'static str,
    connector: bool,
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
            assert_eq!(
                req.headers
                    .iter()
                    .any(|(k, v)| k == "sawyer-mcp-view" && v == "sawyer-connectors-v1"),
                connector
            );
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
                json!({"content":[{"type":"text","text":"bound child result"}],"isError":false})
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
        if matches!(scenario, "both" | "refused" | "silent" | "absent") {
            let (url, task) = endpoint("mcp_search", true, false);
            cmd.env("SAWYER_CONNECTOR_MCP_URL", url);
            tasks.push(task);
        } else if matches!(scenario, "both-silent" | "unbound") {
            cmd.env("SAWYER_CONNECTOR_MCP_URL", &silent_url);
        } else {
            cmd.env("SAWYER_CONNECTOR_MCP_URL", &refused);
        }
        match scenario {
            "both" => {
                let (url, task) = endpoint("research", false, false);
                cmd.env("SAWYER_SURFACE_MCP_URL", url);
                tasks.push(task);
            }
            "silent" | "both-silent" | "unbound" => {
                cmd.env("SAWYER_SURFACE_MCP_URL", &silent_url);
            }
            "absent" => {}
            _ => {
                cmd.env("SAWYER_SURFACE_MCP_URL", &refused);
            }
        }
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
            let connector = req
                .headers
                .iter()
                .any(|(k, v)| k == "sawyer-mcp-view" && v == "sawyer-connectors-v1");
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
        if scenario == "unbound" {
            assert!(stderr.contains("no host tool binding for this run"));
        }
        let lost: Vec<_> = stderr
            .lines()
            .filter_map(|l| l.split_once("Unavailable tools: ").map(|(_, v)| v))
            .collect();
        match scenario {
            "both" => assert!(lost.is_empty()),
            "both-refused" | "both-silent" | "unbound" => {
                assert_eq!(lost, ["mcp_search, research"])
            }
            _ => assert_eq!(lost, ["research"]),
        }
    }
}

#[test]
fn platform_unbound_catalog_warns_for_the_selected_tools_without_contacting_tool_endpoints() {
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
        if missing.is_empty() {
            assert!(notices.is_empty());
        } else {
            assert_eq!(
                notices,
                [format!(
                    "sawyer: no host tool binding for this run. Unavailable tools: {missing}"
                )]
            );
        }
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
fn platform_child_selects_its_own_bound_tools_and_never_uses_a_native_fallback() {
    fn tool_call(name: &str, arguments: Value) -> String {
        let call = json!({"index":0,"id":"invoke","type":"function","function":{"name":name,"arguments":arguments.to_string()}});
        let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
        format!("data: {chunk}\n\ndata: [DONE]\n\n")
    }

    for (name, bound) in [
        ("research", true),
        ("brief_update", true),
        ("brief_update", false),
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
        std::fs::write(agents.join("lookup.md"), format!("---\ntools: {name}, mcp_call, read\ndisallowed_tools: mcp_call\n{isolation}---\nLook up a topic.")).unwrap();
        let provider = fixture::Server::with_sse("openai-completions", "fixture", move |round| {
            Some(match round {
                1 => tool_call(
                    "Agent",
                    json!({"description":"lookup","subagent_type":"lookup","prompt":"find topic","run_in_background":false}),
                ),
                2 if bound => tool_call(
                    name,
                    if name == "brief_update" {
                        json!({"goal":"bound child"})
                    } else {
                        json!({"topic":"bound child"})
                    },
                ),
                _ => fixture::response("openai-completions", true),
            })
        });
        let worktree_temp = tempfile::tempdir().unwrap();
        let mut cmd = command(home.path(), &provider.url(), Some("Agent"));
        for variable in ["TEMP", "TMP", "TMPDIR"] {
            cmd.env(variable, worktree_temp.path());
        }
        let endpoint = bound.then(|| {
            let (url, task) = endpoint(name, false, true);
            cmd.env("FIXTURE_MCP_GRANT", "synthetic-launch")
                .env("SAWYER_SURFACE_MCP_URL", url);
            task
        });
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = provider.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            if bound { 4 } else { 3 },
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
        assert!(names(&requests[0]).contains(&"Agent".to_owned()));
        if bound {
            assert_eq!(names(&requests[1]), [name, "read"]);
            assert_eq!(
                requests[1].body["tools"][0]["function"]["description"],
                "Discovered remote definition"
            );
            assert!(requests[2].body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "tool"
                    && m["content"].to_string().contains("bound child result")));
        } else {
            assert_eq!(names(&requests[1]), ["read"]);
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
fn platform_launch_slots_require_catalog_membership_and_keep_valid_neighbors() {
    let home = tempfile::tempdir().unwrap();
    let provider = fixture::Server::new("openai-completions", true);
    let (surface, task) = catalog_endpoint(
        "visible",
        false,
        false,
        &["unslotted", "duplicate_slot_tool"],
    );
    let slots = r#"[["visible",15],["absent",30],["duplicate_slot_tool",15],["duplicate_slot_tool",30],["zero",0]]"#;
    let output = command(
        home.path(),
        &provider.url(),
        Some("read,visible,absent,unslotted,duplicate_slot_tool,zero"),
    )
    .env("FIXTURE_MCP_GRANT", "synthetic-launch")
    .env("SAWYER_LAUNCH_TOOLS", slots)
    .env("SAWYER_SURFACE_MCP_URL", surface)
    .output()
    .unwrap();
    task.join().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stderr.matches("invalid SAWYER_LAUNCH_TOOLS").count(), 1);
    assert_eq!(stderr.matches("Unavailable tools: absent").count(), 1);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let body = &requests[0].body;
    let names: Vec<_> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["read", "visible"]);
    assert!(!body.to_string().contains("SAWYER_LAUNCH_TOOLS"));
    assert!(!body.to_string().contains("duplicate_slot_tool"));
}
