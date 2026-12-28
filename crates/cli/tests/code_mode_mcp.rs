//! Code mode with the tools of MCP servers: a script calls a tool of a
//! server through the global `mcp` object.
//!
//! The tests start the `sawyer` binary. The servers are test parts: a
//! loopback HTTP server, and a script with the stdio transport.
//!
//! Model: `specs/agent-runtime/code_mode_calls.qnt`, the tool kind "remote".
//! A call to a server that gets its abort request ends with an unknown
//! result, and Sawyer then stops the run.
#[path = "support/acp.rs"]
mod acp;
#[allow(dead_code)]
#[path = "support/mcp_http.rs"]
mod mcp_http;

use acp::Client;
use mcp_http::{http as provider, Server, HOST_TOKEN};
use sawyer_agent::composition::UNKNOWN_RESULT;
use serde_json::{json, Value};
use std::{
    path::Path,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

fn exec_call(id: &str, code: &str) -> String {
    provider::tool_call_sse(id, "exec", json!({ "code": code }))
}

/// A model that asks for one `exec` call with `script`, and then
/// answers with text.
fn model(script: &str) -> provider::Server {
    model_with_call(exec_call("script", script))
}

fn model_with_call(call: String) -> provider::Server {
    provider::Server::with_sse("openai-completions", "fixture", move |round| {
        Some(match round {
            1 => call.clone(),
            _ => provider::response("openai-completions", true),
        })
    })
}

/// The configuration of the HTTP server `host`, with a secret header from
/// the environment.
fn config(url: &str) -> Value {
    json!({"mcpServers":{"host":{
        "url": url,
        "headers": {"Authorization": "Bearer ${HOST_TOKEN}"}
    }}})
}

/// The output of `command`. The test fails if the process does not end in
/// `limit`.
fn output_within(mut command: Command, limit: Duration) -> Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start sawyer");
    let start = Instant::now();
    while child.try_wait().expect("the state of sawyer").is_none() {
        if start.elapsed() > limit {
            let _ = child.kill();
            panic!("sawyer did not end in {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().expect("the output of sawyer")
}

/// The text of the last tool result in provider request `index`.
fn tool_result(server: &provider::Server, index: usize) -> String {
    let requests = server.requests.lock().expect("captured requests");
    let result = requests[index].body["messages"]
        .as_array()
        .expect("the messages of the request")
        .iter()
        .rfind(|message| message["role"] == "tool")
        .expect("a tool result")
        .clone();
    result["content"].as_str().expect("text").to_owned()
}

/// Each file below `dir`, with its content as text.
fn files(dir: &Path, found: &mut Vec<(std::path::PathBuf, String)>) {
    for entry in std::fs::read_dir(dir).expect("read a directory") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            files(&path, found);
        } else {
            let bytes = std::fs::read(&path).expect("read a file");
            found.push((path, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
}

/// A script that calls the tool of the server, and then returns each thing
/// that it can reach: the properties of `mcp` and of `globalThis`, to a
/// depth of 4, with the source text of each function.
const REACH: &str = r#"
    const seen = new Set();
    const dump = (value, depth) => {
      const kind = typeof value;
      if (value === null || (kind !== "object" && kind !== "function")) return String(value);
      if (depth > 4 || seen.has(value)) return "[...]";
      seen.add(value);
      const names = Object.getOwnPropertyNames(value).map((name) => {
        let item;
        try {
          item = value[name];
        } catch (error) {
          item = "[throws]";
        }
        return name + "=" + dump(item, depth + 1);
      });
      const source = kind === "function" ? Function.prototype.toString.call(value) : "";
      return "{" + names.join(";") + "}" + source;
    };
    const text = await mcp.host.host_echo({});
    const servers = Object.keys(mcp).join(",");
    const tools = Object.keys(mcp.host).join(",");
    [text, servers, tools, dump(mcp, 0), dump(globalThis, 0)].join("\n");
"#;

#[test]
fn platform_a_script_calls_a_tool_of_an_http_server_and_cannot_reach_its_secret() {
    let server = Server::start(&["host_echo", "host_other"]);
    let model = model(REACH);
    let home = tempfile::tempdir().unwrap();
    let mut command = mcp_http::headless(home.path(), &model.url(), &config(&server.url));
    command.args(["--code-mode", "hello"]);
    let output = output_within(command, Duration::from_secs(120));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");

    // The script got the answer of the server, and the names of the
    // configuration.
    let result = tool_result(&model, 1);
    assert!(
        result.starts_with("host says hello\nhost\nhost_echo,host_other\n"),
        "{result}"
    );
    // The description of `exec` has the declaration of each tool of the
    // server.
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let description = requests[0].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "exec")
        .expect("the exec tool")["function"]["description"]
        .as_str()
        .unwrap()
        .to_owned();
    for part in [
        "declare const mcp: {\n  host: {\n",
        "    /** host tool */\n    host_echo(args",
        "    host_other(args",
        "`mcp.<server>.<tool>(args)`",
    ] {
        assert!(description.contains(part), "{part}\n{description}");
    }

    // The server got the call of the script, with the secret header.
    let seen = server.seen.lock().unwrap();
    let calls: Vec<_> = seen
        .iter()
        .filter(|(method, _, _)| method == "tools/call")
        .collect();
    assert_eq!(calls.len(), 1, "{seen:?}");
    assert_eq!(calls[0].2["name"], "host_echo");
    let header = format!("Bearer {HOST_TOKEN}");
    for (method, auth, _) in seen.iter() {
        assert_eq!(auth.as_deref(), Some(header.as_str()), "{method}");
    }

    // The secret is in no text that the model or the user gets: not in a
    // request to the model, which has the description and the result of the
    // script, and not in an output of the process.
    for request in requests.iter() {
        assert!(!request.body.to_string().contains(HOST_TOKEN));
    }
    assert!(!stdout.contains(HOST_TOKEN), "{stdout}");
    assert!(!stderr.contains(HOST_TOKEN), "{stderr}");
    // It is in no file that Sawyer wrote. The full output of the script is
    // one of these files, if the output was above the output limits.
    let mut found = Vec::new();
    files(home.path(), &mut found);
    for (path, text) in &found {
        assert!(!text.contains(HOST_TOKEN), "{}", path.display());
    }
}

/// The settings with a time limit of one second for each script.
const ONE_SECOND: &str = r#"{ "codeModeLimits": { "timeoutSeconds": 1 } }"#;

/// The name of the file that the server of [`stopped_run`] writes when it
/// gets a call. The file is in the directory of the run, so a script finds
/// it with `tools.ls`.
const CALL_SEEN: &str = "call-seen";

/// The server never answers. The script reaches its time limit.
fn stopped_run(script: &str) -> String {
    let home = tempfile::tempdir().expect("a temporary directory");
    let server = Server::silent_with_marker(&["host_echo"], home.path().join(CALL_SEEN));
    let model = model(script);
    std::fs::write(home.path().join("settings.json"), ONE_SECOND).expect("write the settings");
    let mut command = mcp_http::headless(home.path(), &model.url(), &config(&server.url));
    command.args(["--code-mode", "--tools", "exec,ls,read,host_echo", "hello"]);
    let output = output_within(command, Duration::from_secs(120));
    let stderr = String::from_utf8_lossy(&output.stderr);

    // The server got the call. It gave no answer.
    assert!(
        server.methods().iter().any(|method| method == "tools/call"),
        "{stderr}"
    );
    // The result of the script is not known, and the user gets the text of
    // an unknown result.
    assert!(stderr.contains("[recovery] exec: "), "{stderr}");
    assert!(stderr.contains(UNKNOWN_RESULT), "{stderr}");
    // Sawyer stopped the run: the model got no second request.
    let requests = model.requests.lock().expect("the captured requests");
    assert_eq!(requests.len(), 1, "{stderr}");
    let tools = requests[0].body["tools"].to_string();
    drop(requests);
    tools
}

#[test]
fn platform_a_script_at_its_time_limit_with_a_call_to_an_http_server_stops_the_run() {
    let tools = stopped_run("await mcp.host.host_echo({})");
    // The description told the model about this case, with the key of the
    // time limit.
    assert!(
        tools.contains("waits for running MCP calls within the remaining script time"),
        "{tools}"
    );
    assert!(tools.contains("codeModeLimits.timeoutSeconds"), "{tools}");
}

/// Wait for the marker, not the MCP receipt, before the last expression.
fn beside_remote(end: &str) -> String {
    format!(
        r#"
        const call = mcp.host.host_echo({{}});
        while (!(await tools.ls({{ path: "." }})).includes("{CALL_SEEN}")) {{}}
        {end}
    "#
    )
}

const THROWS: &str = r#"await Promise.all([call, tools.read({ path: "missing.txt" })]);"#;

#[test]
fn platform_the_script_time_limit_interrupts_the_mcp_wait_after_an_exception() {
    stopped_run(&beside_remote(THROWS));
}

fn slow_run(end: &str) -> String {
    let home = tempfile::tempdir().expect("a temporary directory");
    std::fs::write(
        home.path().join("settings.json"),
        r#"{"codeModeLimits":{"memoryMb":8}}"#,
    )
    .expect("write the settings");
    let server = Server::slow_with_marker(&["host_echo"], home.path().join(CALL_SEEN));
    let model = model(&beside_remote(end));
    let mut command = mcp_http::headless(home.path(), &model.url(), &config(&server.url));
    command.args(["--code-mode", "--tools", "exec,ls,read,host_echo", "hello"]);
    let output = output_within(command, Duration::from_secs(120));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains(UNKNOWN_RESULT), "{stderr}");
    assert!(server.methods().iter().any(|m| m == "tools/call"));
    assert_eq!(
        model.requests.lock().expect("captured requests").len(),
        2,
        "{stderr}"
    );
    tool_result(&model, 1)
}

#[test]
fn platform_a_script_can_return_while_an_mcp_call_runs() {
    let result = slow_run("'saved result'");
    assert!(result.starts_with("saved result"), "{result}");
}

#[test]
fn platform_a_script_can_throw_while_an_mcp_call_runs() {
    let result = slow_run(THROWS);
    assert!(result.starts_with("Script error"), "{result}");
    assert!(result.contains("host_echo {}: completed"), "{result}");
    assert!(result.contains("missing.txt"), "{result}");
}

#[test]
fn platform_the_call_limit_keeps_a_running_mcp_call() {
    // After the server writes its marker, exhaust the budget without waiting for replies.
    let result = slow_run("for (let i = 0; i < 200; i++) tools.ls({ path: '.' });");
    assert!(
        result.starts_with("Script stopped: it reached the limit of 200 tool calls."),
        "{result}"
    );
    assert!(
        result.contains("[tool calls]\n1. host_echo {}: completed"),
        "{result}"
    );
}

#[test]
fn platform_the_memory_limit_keeps_a_running_mcp_call() {
    let result = slow_run(
        "const all = []; while (true) { all.push('x'.repeat(1024 * 1024) + all.length); }",
    );
    assert!(result.contains("memory limit of 8.0MB"), "{result}");
    assert!(result.contains("host_echo {}: completed"), "{result}");
}

#[test]
fn platform_a_deadlock_after_an_unawaited_mcp_call_has_a_known_receipt() {
    let result = slow_run("await new Promise(() => {});");
    assert!(result.contains("Deadlock:"), "{result}");
    assert!(result.contains("host_echo {}: completed"), "{result}");
}

/// The transport of the MCP server of an ACP session.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Transport {
    Http,
    Stdio,
}

/// What ends the call to the server.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// The server answers.
    Answer,
    /// The stdio server exits without a reply.
    Exit,
    /// The client cancels the prompt.
    Cancel,
    /// The script reaches its time limit.
    TimeLimit,
}

/// The name of the MCP server of an ACP session. It is not an identifier,
/// so the script uses bracket access.
const SERVER: &str = "trusted-fixture";

/// The response to the prompt `id`. Each other message is in the log of the
/// client.
async fn response(client: &mut Client, id: &Value) -> Value {
    loop {
        let row = client.next_host_row(id).await;
        if row.get("jsonrpc").is_some() && row["id"] == *id {
            return row;
        }
    }
}

/// The text of the final update with the status `failed` of the call `id`.
fn failure_text(client: &Client, id: &str) -> String {
    let at = client.update_position("tool_call_update", id, "failed");
    let text = &client.log[at]["params"]["update"]["content"][0]["content"]["text"];
    text.as_str().expect("the text of the update").to_owned()
}

/// One prompt in an ACP session with one MCP server.
async fn acp_prompt(
    transport: Transport,
    end: End,
    model: &provider::Server,
    code_mode: bool,
) -> (Client, Value) {
    let home = tempfile::tempdir().expect("a temporary directory");
    let cwd = home.path();
    if end == End::TimeLimit {
        std::fs::write(cwd.join("settings.json"), ONE_SECOND).expect("write the settings");
    }
    let tool = match transport {
        Transport::Http => "http_selected",
        Transport::Stdio => "stdio_selected",
    };
    // The two servers. Only the one of `transport` is in the session.
    let answers = end == End::Answer;
    let http = match answers {
        true => Server::start(&["http_selected"]),
        false => Server::silent(&["http_selected"]),
    };
    let record = cwd.join("started.jsonl");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/acp_mcp_stdio.py");
    let mut args = vec![json!(fixture), json!(record)];
    match end {
        End::Answer => {}
        End::Exit => args.push(json!("exit")),
        End::Cancel | End::TimeLimit => args.push(json!("silent")),
    }
    let stdio = json!({"name": SERVER, "command": acp::python(), "args": args, "env": []});
    let trust = cwd.join("trusted.json");
    std::fs::write(&trust, json!([stdio]).to_string()).expect("write the trust file");
    let server = match transport {
        Transport::Http => json!({"type": "http", "name": SERVER, "url": http.url, "headers": []}),
        Transport::Stdio => stdio.clone(),
    };

    let tools = if code_mode {
        format!("{tool},exec")
    } else {
        tool.to_owned()
    };
    let trust = trust.to_str().expect("a UTF-8 path");
    let mut options = vec![
        "--tools",
        &tools,
        "--allow-tools",
        &tools,
        "--trust-mcp-file",
        trust,
    ];
    if code_mode {
        options.push("--code-mode");
    }
    let mut command = acp::command(cwd, &model.url(), &options);
    let (_child, mut client, _) = Client::initialize(&mut command, cwd, json!({})).await;
    let session = client
        .call("session/new", json!({"cwd": cwd, "mcpServers": [server]}))
        .await;
    client.session = session["sessionId"].clone();
    client.prompt(json!(1), "call the tool", None).await;

    let called = || match transport {
        Transport::Http => http.methods().iter().any(|method| method == "tools/call"),
        Transport::Stdio => std::fs::read_to_string(&record)
            .is_ok_and(|rows| rows.contains(r#""method": "tools/call""#)),
    };
    if end == End::Cancel {
        // The cancel comes while the call to the server runs.
        let start = Instant::now();
        while !called() {
            assert!(start.elapsed() < Duration::from_secs(60), "no call");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        client.cancel().await;
    }
    let answer = response(&mut client, &json!(1)).await;
    if end == End::Exit {
        assert!(called(), "the server did not receive the call");
    }
    (client, answer)
}

const WRONG_ARGUMENT: &str = "Unexpected argument: wrong";

#[tokio::test]
async fn platform_acp_a_stdio_error_reply_is_known_and_the_run_continues() {
    let model = model_with_call(provider::tool_call_sse(
        "direct",
        "stdio_selected",
        json!({"wrong": true}),
    ));
    let (client, answer) = acp_prompt(Transport::Stdio, End::Answer, &model, false).await;
    assert_eq!(failure_text(&client, "direct"), WRONG_ARGUMENT);
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    assert_eq!(tool_result(&model, 1), WRONG_ARGUMENT);
}

#[tokio::test]
async fn platform_acp_a_stdio_server_exit_during_a_call_stays_unknown() {
    let model = model_with_call(provider::tool_call_sse(
        "direct",
        "stdio_selected",
        json!({}),
    ));
    let (client, _) = acp_prompt(Transport::Stdio, End::Exit, &model, false).await;
    assert_eq!(failure_text(&client, "direct"), UNKNOWN_RESULT);
    assert_eq!(model.requests.lock().expect("captured requests").len(), 1);
}

#[tokio::test]
async fn platform_acp_a_script_catches_a_stdio_error_reply_and_the_run_continues() {
    let model = model(
        r#"
        let caught = "no error";
        try {
            await mcp["trusted-fixture"].stdio_selected({wrong: true});
        } catch (error) {
            if (!(error instanceof Error)) throw error;
            caught = error.message;
        }
        caught;
    "#,
    );
    let (client, answer) = acp_prompt(Transport::Stdio, End::Answer, &model, true).await;
    client.update_position("tool_call_update", "script.1", "failed");
    client.update_position("tool_call_update", "script", "completed");
    assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
    assert_eq!(
        tool_result(&model, 1),
        format!("mcp.{SERVER}.stdio_selected: {WRONG_ARGUMENT}")
    );
}

async fn call_in_acp(transport: Transport, end: End) {
    let script = match transport {
        Transport::Http => r#"await mcp["trusted-fixture"].http_selected({})"#,
        Transport::Stdio => r#"await mcp["trusted-fixture"].stdio_selected({})"#,
    };
    let model = model(script);
    let (client, answer) = acp_prompt(transport, end, &model, true).await;
    if end == End::Answer {
        assert_eq!(answer["result"]["stopReason"], "end_turn", "{answer}");
        let expected = match transport {
            Transport::Http => "host says hello",
            Transport::Stdio => "stdio fixture replied",
        };
        assert_eq!(tool_result(&model, 1), expected);
        // The client got the call of the script as a tool call of its own.
        let call = client.update_position("tool_call", "script.1", "pending");
        let update = &client.log[call]["params"]["update"];
        assert_eq!(update["_meta"]["dev.sawyer/parentToolCallId"], "script");
        client.update_position("tool_call_update", "script.1", "completed");
        return;
    }
    if end == End::Cancel {
        assert_eq!(answer["result"]["stopReason"], "cancelled", "{answer}");
    }
    // The call to the server and the script each have a final update with
    // the text of an unknown result.
    assert_eq!(failure_text(&client, "script.1"), UNKNOWN_RESULT);
    assert_eq!(failure_text(&client, "script"), UNKNOWN_RESULT);
    // Sawyer stopped the run: the model got no second request.
    assert_eq!(
        model.requests.lock().expect("the captured requests").len(),
        1
    );
}

#[tokio::test]
async fn platform_acp_a_script_calls_a_tool_of_an_http_server() {
    call_in_acp(Transport::Http, End::Answer).await;
}

#[tokio::test]
async fn platform_acp_a_script_calls_a_tool_of_a_stdio_server() {
    call_in_acp(Transport::Stdio, End::Answer).await;
}

#[tokio::test]
async fn platform_acp_a_cancel_during_a_call_to_an_http_server_is_an_unknown_result() {
    call_in_acp(Transport::Http, End::Cancel).await;
}

#[tokio::test]
async fn platform_acp_a_cancel_during_a_call_to_a_stdio_server_is_an_unknown_result() {
    call_in_acp(Transport::Stdio, End::Cancel).await;
}

#[tokio::test]
async fn platform_acp_the_time_limit_during_a_call_to_an_http_server_is_an_unknown_result() {
    call_in_acp(Transport::Http, End::TimeLimit).await;
}

#[tokio::test]
async fn platform_acp_the_time_limit_during_a_call_to_a_stdio_server_is_an_unknown_result() {
    call_in_acp(Transport::Stdio, End::TimeLimit).await;
}
