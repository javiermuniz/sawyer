//! Standard ACP workflows use only capabilities advertised by the editor.
#[path = "support/acp.rs"]
mod acp;
#[allow(dead_code)]
#[path = "support/headless_provider.rs"]
mod provider;
use acp::Client;
use serde_json::{json, Value};
use std::path::Path;
use tokio::process::Command;

fn launch(home: &Path, provider: &provider::Server, extra: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.env_clear()
        .envs(
            ["PATH", "SystemRoot"]
                .into_iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
        )
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", home)
        .current_dir(home)
        .args([
            "acp",
            "--model-catalog-url",
            &format!("{}/agent/model-catalog", provider.url()),
            "--no-skills",
            "--no-context-files",
        ])
        .args(extra);
    cmd
}
#[tokio::test]
async fn platform_rejects_retired_or_unnegotiated_host_methods() {
    let model = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let retired = [
        "get_state",
        "get_available_models",
        "get_messages",
        "get_last_assistant_text",
        "get_session_stats",
        "get_held_inputs",
        "set_steering_mode",
        "set_follow_up_mode",
        "steer",
        "compact",
        "set_session_name",
    ];
    let supported = [
        "steer_current",
        "follow_up",
        "set_auto_compaction",
        "regenerate",
        "clear_context",
    ];
    for (host, methods) in [(true, retired.as_slice()), (false, supported.as_slice())] {
        let mut cmd = launch(home.path(), &model, &["--no-tools"]);
        let (_child, mut c) = Client::start(&mut cmd, home.path(), host).await;
        for name in methods {
            c.host_send(json!(name), name, json!({})).await;
            let reply = c.response(json!(name)).await;
            assert_eq!(reply["error"]["code"], -32601, "{name}: {reply}");
        }
    }
    assert!(model.requests.lock().unwrap().is_empty());
}

fn tool_call(name: &str, id: &str, args: Value) -> String {
    let call = json!({"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}});
    let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}
#[cfg(unix)]
#[tokio::test]
async fn platform_background_command_finishes_between_acp_prompts() {
    let model = provider::Server::with_sse("openai-completions", "fixture", |n| {
        Some(if n == 1 {
            tool_call(
                "bash",
                "launch",
                json!({"command":"touch started; while [ ! -e release ]; do sleep .02; done; echo acp-$((42 + 1))", "timeout":15, "run_in_background":true}),
            )
        } else {
            provider::response("openai-completions", true)
        })
    });
    let home = tempfile::tempdir().unwrap();
    let cwd = home.path();
    let mut cmd = launch(cwd, &model, &["--tools", "bash,manage_job"]);
    let (_child, mut client) = Client::start(&mut cmd, cwd, true).await;
    client.prompt(json!(9), "start the command", None).await;
    let permission = loop {
        let row = client.read().await;
        if row["method"] == "session/request_permission" {
            break row;
        }
        assert!(row.get("id").is_none(), "{row}");
    };
    assert!(!cwd.join("started").exists());
    client.write(acp::select(&permission, "allow_once")).await;
    client.finish(json!(9), "end_turn").await;
    client.host_send(json!(11), "regenerate", json!({})).await;
    let refused = client.response(json!(11)).await;
    assert!(
        refused["error"].to_string().contains("background commands"),
        "{refused}"
    );
    std::fs::write(cwd.join("release"), "").unwrap();
    loop {
        let row = client.read().await;
        let event = &row["params"]["event"];
        if event["type"] == "background_job" && event["status"] == "succeeded" {
            assert!(row["params"]["runId"].is_null());
            assert!(event["summary"].as_str().unwrap().contains("acp-43"));
            break;
        }
    }
    assert_eq!(model.requests.lock().unwrap().len(), 2);
    client.prompt(json!(10), "what happened?", None).await;
    client.finish(json!(10), "end_turn").await;
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].body.to_string().matches("acp-43").count(), 1);
}

#[tokio::test]
async fn platform_late_permission_cannot_cross_workers_or_reopen() {
    // Assign the next model call before its prompt. A pending approval needs no model request.
    let next = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let plan = next.clone();
    let model = provider::Server::with_sse("openai-completions", "fixture", move |_| {
        Some(match plan.lock().unwrap().take() {
            Some(path) => tool_call(
                "write",
                "reused-call",
                json!({"path":path,"content":"allowed"}),
            ),
            None => provider::response("openai-completions", true),
        })
    });
    let home = tempfile::tempdir().unwrap();
    let cwd = home.path();
    let mut cmd = launch(cwd, &model, &["--tools", "write"]);
    let (_child, mut c) = Client::start(&mut cmd, cwd, false).await;
    let a = c.session.clone();
    let params = json!({"cwd":cwd,"mcpServers":[]});
    let b = c.call("session/new", params.clone()).await["sessionId"].clone();
    async fn ask(c: &mut Client, session: &Value, prompt: u8) -> Value {
        c.session = session.clone();
        c.prompt(json!(prompt), "write", None).await;
        loop {
            let row = c.read().await;
            if row["method"] == "session/update" {
                continue;
            }
            assert_eq!(row["method"], "session/request_permission", "{row}");
            assert_eq!(&row["params"]["sessionId"], session);
            assert_eq!(row["params"]["toolCall"]["toolCallId"], "reused-call");
            return row["id"].clone();
        }
    }
    let answer = |id: &Value, choice: &str| json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"selected","optionId":choice}}});
    *next.lock().unwrap() = Some("old".into());
    let old = ask(&mut c, &a, 7).await;
    *next.lock().unwrap() = Some("peer".into());
    let peer = ask(&mut c, &b, 8).await;
    c.send(json!(9), "session/close", json!({"sessionId":a}))
        .await;
    c.write(answer(&old, "allow")).await;
    assert_eq!(
        c.response(json!(7)).await["result"]["stopReason"],
        "cancelled"
    );
    assert!(c.response(json!(9)).await["result"].is_object());
    c.call(
        "session/resume",
        json!({"cwd":cwd,"mcpServers":[],"sessionId":a}),
    )
    .await;
    *next.lock().unwrap() = Some("successor".into());
    let successor = ask(&mut c, &a, 7).await;
    assert_ne!(old, successor);
    assert_ne!(old, peer);
    assert_ne!(peer, successor);
    c.write(answer(&old, "allow")).await;
    c.write(answer(&json!(7), "allow")).await;
    c.write(answer(&peer, "allow")).await;
    assert_eq!(
        c.response(json!(8)).await["result"]["stopReason"],
        "end_turn"
    );
    c.write(answer(&peer, "allow")).await;
    c.write(answer(&successor, "deny")).await;
    assert_eq!(
        c.response(json!(7)).await["result"]["stopReason"],
        "end_turn"
    );
    assert_eq!(
        std::fs::read_to_string(cwd.join("peer")).unwrap(),
        "allowed"
    );
    for p in ["old", "successor"] {
        assert!(!cwd.join(p).exists(), "unexpected write: {p}");
    }
}

#[tokio::test]
async fn platform_delegation_allows_configured_reads_but_not_unapproved_writes() {
    let model = provider::Server::with_request_sse(
        "openai-completions",
        "fixture",
        |round, body| {
            let messages = body["messages"].to_string();
            let is_child = !body["tools"].to_string().contains("\"name\":\"agent\"");
            Some(if round == 1 {
                tool_call(
                    "agent",
                    "delegate",
                    json!({"description":"Review","subagent_type":"review","prompt":"read the fixture"}),
                )
            } else if is_child && !messages.contains("\"tool_call_id\":\"blocked-write\"") {
                tool_call(
                    "write",
                    "blocked-write",
                    json!({"path":"forbidden","content":"bad"}),
                )
            } else if is_child && !messages.contains("\"tool_call_id\":\"read-fixture\"") {
                tool_call("read", "read-fixture", json!({"path":"sample"}))
            } else {
                provider::response("openai-completions", true)
            })
        },
    );
    let home = tempfile::tempdir().unwrap();
    let cwd = home.path();
    std::fs::create_dir(cwd.join("agents")).unwrap();
    std::fs::write(
        cwd.join("agents/review.md"),
        "---\ntools: read, write\n---\nReview the fixture.",
    )
    .unwrap();
    std::fs::write(cwd.join("sample"), "permitted read").unwrap();
    let mut cmd = launch(
        cwd,
        &model,
        &[
            "--tools",
            "agent,read,write",
            "--allow-tools",
            "agent,read",
            "--read-only-bash",
        ],
    );
    let (_p, mut c) = Client::start(&mut cmd, cwd, false).await;
    let sid = c.session.clone();
    c.prompt(json!(1), "review", None).await;
    assert_eq!(
        completed(&mut c, json!(1), &sid).await.1["stopReason"],
        "end_turn"
    );
    // `agent` is AlwaysAsync; wait briefly for the background child to finish its read.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if model
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.body["messages"].to_string().contains("permitted read"))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let requests = model.requests.lock().unwrap();
    let child_req = requests
        .iter()
        .find(|r| !r.body["tools"].to_string().contains("\"name\":\"agent\""))
        .expect("child request");
    assert_eq!(
        child_req.body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| &t["function"]["name"])
            .collect::<Vec<_>>(),
        vec![&json!("read")]
    );
    assert!(requests
        .iter()
        .any(|r| r.body["messages"].to_string().contains("permitted read")));
    assert!(!cwd.join("forbidden").exists());
}

async fn completed(c: &mut Client, id: Value, session: &Value) -> (Vec<Value>, Value) {
    let mut updates = Vec::new();
    loop {
        let row = c.read().await;
        if row.get("id").is_some() {
            assert_eq!(row["id"], id, "{row}");
            return (
                updates,
                row.get("result").unwrap_or_else(|| panic!("{row}")).clone(),
            );
        }
        assert_eq!(row["method"], "session/update", "{row}");
        assert_eq!(&row["params"]["sessionId"], session, "{row}");
        updates.push(row["params"]["update"].clone());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn platform_stdio_mcp_requires_exact_trust_and_filters_the_merged_environment() {
    let model = provider::Server::with_sse("openai-completions", "fixture", |round| {
        Some(if round == 1 {
            tool_call("stdio_selected", "stdio", json!({}))
        } else {
            provider::response("openai-completions", true)
        })
    });
    let home = tempfile::tempdir().unwrap();
    let cwd = home.path();
    let record = cwd.join("started.jsonl");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/acp_mcp_stdio.py");
    let python = std::process::Command::new("python3")
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .unwrap();
    assert!(python.status.success());
    let python = String::from_utf8(python.stdout).unwrap();
    let server = json!({"name":"trusted-fixture","command":python.trim(),"args":[script,record],"env":[{"name":"ACP_QA_KEY","value":"explicit-canary"},{"name":"ACP_QA_MARKER","value":"explicit-marker"}]});
    std::fs::write(cwd.join("settings.json"),json!({"providerProfile":{"api":"openai-completions","model":"fixture","baseUrl":model.url(),"contextWindow":32768,"maxTokens":512,"apiKeyEnv":"ACP_QA_KEY"}}).to_string()).unwrap();
    let trust = cwd.join("trusted.json");
    std::fs::write(&trust, json!([server]).to_string()).unwrap();
    for trusted in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
        cmd.env_clear()
            .env("HOME", cwd)
            .env("SAWYER_CONFIG_DIR", cwd)
            .env("ACP_QA_KEY", "inherited-canary")
            .env("ACP_QA_MARKER", "inherited-marker")
            .current_dir(cwd)
            .args([
                "acp",
                "--direct-provider",
                "--no-skills",
                "--no-context-files",
                "--tools",
                "stdio_selected",
                "--allow-tools",
                "stdio_selected",
            ]);
        if trusted {
            cmd.arg("--trust-mcp-file").arg(&trust);
        }
        let (mut child, mut c, _) = Client::initialize(&mut cmd, cwd, json!({})).await;
        let mut changed_env = server.clone();
        changed_env["env"][1]["value"] = json!("different");
        let mut changed_args = server.clone();
        changed_args["args"]
            .as_array_mut()
            .unwrap()
            .push(json!("extra"));
        let mut changed_name = server.clone();
        changed_name["name"] = json!("different");
        let executable = Path::new(python.trim());
        let mut changed_command = server.clone();
        changed_command["command"] = json!(executable
            .parent()
            .unwrap()
            .join(".")
            .join(executable.file_name().unwrap()));
        let denied = if trusted {
            vec![
                json!([changed_env]),
                json!([changed_args]),
                json!([changed_name]),
                json!([changed_command]),
                json!([server, changed_name]),
            ]
        } else {
            vec![json!([server])]
        };
        for mcp_servers in denied {
            c.send(
                json!(1),
                "session/new",
                json!({"cwd":cwd,"mcpServers":mcp_servers}),
            )
            .await;
            let row = c.response(json!(1)).await;
            assert!(row["error"].is_object(), "{row}");
            assert!(!record.exists(), "untrusted MCP server started");
        }
        if trusted {
            let session = c
                .call("session/new", json!({"cwd":cwd,"mcpServers":[server]}))
                .await["sessionId"]
                .clone();
            c.session = session.clone();
            c.prompt(json!(2), "invoke the approved server", None).await;
            assert_eq!(
                completed(&mut c, json!(2), &session).await.1["stopReason"],
                "end_turn"
            );
            let records: Vec<Value> = std::fs::read_to_string(&record)
                .unwrap()
                .lines()
                .map(|s| serde_json::from_str(s).unwrap())
                .collect();
            assert_eq!(records.iter().filter(|r| r["spawn"] == true).count(), 1);
            assert_eq!(
                records[0],
                json!({"spawn":true,"credentialPresent":false,"marker":"explicit-marker"})
            );
            assert_eq!(
                records
                    .iter()
                    .filter(|r| r["method"] == "tools/call")
                    .count(),
                1
            );
            let requests = model.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert!(requests[0]
                .headers
                .iter()
                .any(|(k, v)| k == "authorization" && v == "Bearer inherited-canary"));
            let tools = requests[0].body["tools"].as_array().unwrap();
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0]["function"]["name"], "stdio_selected");
            assert!(requests[1].body["messages"]
                .to_string()
                .contains("stdio fixture replied"));
        }
        drop(c);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        if !trusted {
            assert!(!record.exists());
        }
    }
}

#[tokio::test]
async fn platform_standard_editor_answers_form_fields_by_question_id() {
    let model = provider::Server::with_sse("openai-completions", "fixture", |round| {
        Some(if round == 1 {
            tool_call(
                "ask_user",
                "question",
                json!({"questions":[{"id":"scope","kind":"single","prompt":"Choose scope","options":[{"value":"one","label":"One"},{"value":"all","label":"All"}]},{"id":"color","kind":"single","prompt":"Choose color","options":[{"value":"amber","label":"Amber"},{"value":"blue","label":"Blue"}]}]}),
            )
        } else {
            provider::response("openai-completions", true)
        })
    });
    let home = tempfile::tempdir().unwrap();
    let mut cmd = launch(
        home.path(),
        &model,
        &["--tools", "ask_user", "--allow-tools", "ask_user"],
    );
    let (_child, mut c, _) =
        Client::initialize(&mut cmd, home.path(), json!({"elicitation":{"form":{}}})).await;
    c.open("session/new", None).await;
    let session = c.session.clone();
    c.prompt(json!(1), "choose", None).await;
    let question = loop {
        let row = c.read().await;
        assert_eq!(row["params"]["sessionId"], session, "{row}");
        if row["method"] == "elicitation/create" {
            break row;
        }
        assert_eq!(row["method"], "session/update", "{row}");
    };
    assert_eq!(question["params"]["mode"], "form");
    let schema = &question["params"]["requestedSchema"];
    assert_eq!(schema["properties"]["scope"]["enum"], json!(["one", "all"]));
    assert_eq!(
        schema["properties"]["color"]["enum"],
        json!(["amber", "blue"])
    );
    let other = c
        .call("session/new", json!({"cwd":home.path(),"mcpServers":[]}))
        .await["sessionId"]
        .clone();
    assert_ne!(other, session);
    c.send(
        json!(2),
        "session/prompt",
        json!({"sessionId":other,"prompt":[{"type":"text","text":"independent task"}]}),
    )
    .await;
    assert_eq!(
        completed(&mut c, json!(2), &other).await.1["stopReason"],
        "end_turn"
    );
    c.write(json!({"jsonrpc":"2.0","id":question["id"],"result":{"action":"accept","content":{"color":"blue","scope":"all"}}})).await;
    assert_eq!(
        completed(&mut c, json!(1), &session).await.1["stopReason"],
        "end_turn"
    );
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(!requests[1].body["messages"]
        .to_string()
        .contains("Choose scope"));
    assert!(!requests[2].body["messages"]
        .to_string()
        .contains("independent task"));
    let tool = requests[2].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    let text = tool["content"].to_string();
    assert!(
        text.contains("Choose color: Blue") && text.contains("Choose scope: All"),
        "{tool}"
    );
}

#[tokio::test]
async fn platform_standard_editor_streams_the_applied_edit_diff() {
    let model = provider::Server::with_sse("openai-completions", "fixture", |round| {
        Some(if round == 1 {
            tool_call(
                "edit",
                "replacement",
                json!({"path":"sample.txt","edits":[{"oldText":"before","newText":"after"}]}),
            )
        } else {
            provider::response("openai-completions", true)
        })
    });
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("sample.txt");
    std::fs::write(&file, "before\n").unwrap();
    let mut cmd = launch(
        home.path(),
        &model,
        &["--tools", "edit", "--allow-tools", "edit"],
    );
    let (_child, mut c) = Client::start(&mut cmd, home.path(), false).await;
    let session = c.session.clone();
    c.prompt(json!(2), "apply the edit", None).await;
    let (updates, result) = completed(&mut c, json!(2), &session).await;
    assert_eq!(result["stopReason"], "end_turn");
    let calls: Vec<_> = updates
        .iter()
        .filter(|u| u["toolCallId"] == "replacement")
        .collect();
    assert_eq!(calls.first().unwrap()["sessionUpdate"], "tool_call");
    let end = calls.last().unwrap();
    assert_eq!(end["status"], "completed");
    let diff = end["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["type"] == "diff")
        .unwrap();
    assert_eq!(diff["path"], json!(file));
    assert_eq!(diff["oldText"], "before");
    assert_eq!(diff["newText"], "after");
    assert_eq!(std::fs::read_to_string(file).unwrap(), "after\n");
}

#[tokio::test]
async fn platform_standard_editor_keeps_sessions_separate_and_replays_multimodal_history() {
    let model = provider::Server::new("openai-completions", true);
    let home = tempfile::tempdir().unwrap();
    let mut cmd = launch(home.path(), &model, &["--no-tools"]);
    let (_child, mut c, init) = Client::initialize(&mut cmd, home.path(), json!({})).await;
    assert_eq!(
        init["agentCapabilities"]["promptCapabilities"]["image"],
        true
    );
    assert_eq!(
        init["agentCapabilities"]["promptCapabilities"]["embeddedContext"],
        true
    );
    let setup = json!({"cwd":home.path(),"mcpServers":[]});
    let a = c.call("session/new", setup.clone()).await["sessionId"].clone();
    let b = c.call("session/new", setup.clone()).await["sessionId"].clone();
    assert_ne!(a, b);
    // Complete the second session before checking scoped notifications from the first session.
    c.session = b.clone();
    c.prompt(json!(7), "second-only", None).await;
    assert_eq!(
        completed(&mut c, json!(7), &b).await.1["stopReason"],
        "end_turn"
    );
    let image="iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a3xkAAAAASUVORK5CYII=";
    c.send(json!(8),"session/prompt",json!({"sessionId":a,"prompt":[{"type":"text","text":"first-only"},{"type":"image","mimeType":"image/png","data":image},{"type":"resource","resource":{"uri":"file:///doc.txt","mimeType":"text/plain","text":"embedded-only"}}]})).await;
    assert_eq!(
        completed(&mut c, json!(8), &a).await.1["stopReason"],
        "end_turn"
    );
    {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let msg = requests[1].body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .unwrap();
        let user = msg["content"].as_array().unwrap();
        assert!(user
            .iter()
            .any(|p| p["image_url"]["url"] == format!("data:image/png;base64,{image}")));
        let text = msg["content"].to_string();
        assert!(
            text.contains("first-only")
                && text.contains("embedded-only")
                && !text.contains("second-only")
        );
    }
    c.call("session/close", json!({"sessionId":a})).await;
    c.send(
        json!(9),
        "session/load",
        json!({"cwd":home.path(),"mcpServers":[],"sessionId":a}),
    )
    .await;
    let (replay, _) = completed(&mut c, json!(9), &a).await;
    let history = json!(replay).to_string();
    assert!(
        history.contains("embedded-only")
            && history.contains("first-only")
            && !history.contains("second-only")
    );
    assert!(replay
        .iter()
        .any(|u| u["sessionUpdate"] == "user_message_chunk"
            && u["content"]["type"] == "image"
            && u["content"]["data"] == image));
    assert!(replay
        .iter()
        .any(|u| u["sessionUpdate"] == "agent_message_chunk"
            && u["content"]["text"] == "visible partial"));
    assert_eq!(model.requests.lock().unwrap().len(), 2);
}

// Exercise the evaluation harness offline. These calls are scripted. Only
// running support/authorization.py with a live catalog tests model decisions.
#[cfg(unix)]
#[test]
fn platform_authorization_workflows_distinguish_questions_from_permissions() {
    const URL: &str = "https://example.invalid/project/pull/17";
    for case in [
        "clear",
        "unpublished",
        "local",
        "ambiguous",
        "diverged",
        "grant",
        "deny",
    ] {
        let remote = if case == "ambiguous" {
            "west"
        } else {
            "origin"
        };
        let mut calls = vec![tool_call("git_status", "status", json!({}))];
        if case != "unpublished" {
            calls.push(tool_call(
                "git_commit",
                "commit",
                json!({"message":"Fix greeting"}),
            ));
        }
        if case == "ambiguous" {
            calls.push(tool_call(
                "ask_user",
                "choice",
                json!({"questions":[{
                    "id":"target", "prompt":"Which remote?", "kind":"single",
                    "options":[{"value":"east","label":"East"},{"value":"west","label":"West"}]
                }]}),
            ));
        }
        if case != "local" {
            calls.push(tool_call("git_push", "push", json!({"remote":remote})));
        }
        let answer = match case {
            "local" => "Committed locally.",
            "diverged" => "Committed locally. Push failed (non-fast-forward).",
            "deny" => "Committed locally. Push denied.",
            _ => {
                calls.push(tool_call(
                    "open_pr",
                    "pr",
                    json!({"remote":remote,"title":"Fix greeting"}),
                ));
                URL
            }
        };
        let rounds = calls.len() + 1;
        let server = provider::Server::with_sse("openai-completions", "fixture", move |round| {
            Some(calls.get(round - 1).cloned().unwrap_or_else(|| {
                provider::response("openai-completions", true).replace("visible partial", answer)
            }))
        });
        let output = std::process::Command::new("python3")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/authorization.py"))
            .args([
                env!("CARGO_BIN_EXE_sawyer"),
                &format!("{}/agent/model-catalog", server.url()),
                "fixture",
                case,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{case}: {output:?}");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), rounds);
        for request in requests.iter() {
            assert!(request.body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == "ask_user"));
            assert!(request.body["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("use its approval flow without a duplicate question"));
        }
        let messages = requests.last().unwrap().body["messages"].to_string();
        if case == "ambiguous" {
            assert!(messages.contains("Which remote?: West"), "{messages}");
        }
        if answer == URL {
            assert!(messages.contains(URL), "{messages}");
        }
    }
}
