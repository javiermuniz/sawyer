//! Code mode in ACP mode: the client approves each tool call of a script.
//!
//! The tests start the `sawyer` binary with no `--allow-tools` option. Then
//! the client approves each tool call, and also each call of a script.
#[allow(dead_code)]
#[path = "support/headless_provider.rs"]
mod provider;

#[path = "support/acp.rs"]
mod acp;

use acp::Client;
use serde_json::json;
use std::{path::Path, time::Duration};
use tokio::{process::Child, time::timeout};

const WAIT: Duration = Duration::from_secs(10);

fn exec_call(id: &str, code: &str) -> String {
    provider::tool_call_sse(id, "exec", json!({ "code": code }))
}

async fn start(home: &Path, url: &str) -> (Child, Client) {
    let mut command = acp::command(home, url, &["--code-mode", "--tools", "read,exec"]);
    Client::start(&mut command, home, false).await
}

/// The text of the tool result in provider request `index`.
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

#[tokio::test]
async fn platform_acp_client_approves_each_call_of_a_script() {
    let read_two = r#"
        const first = async (path) => (await tools.read({ path })).split("\n")[0];
        [await first("a.txt"), await first("b.txt")].join(",");
    "#;
    let catch_denial = r#"
        let seen;
        try {
          seen = await tools.read({ path: "a.txt" });
        } catch (error) {
          seen = error.message;
        }
        seen;
    "#;
    let server = provider::Server::with_sse("openai-completions", "fixture", move |round| {
        Some(match round {
            1 => exec_call("allowed", read_two),
            3 => exec_call("denied", catch_denial),
            5 => exec_call("aborted", provider::RETRY_READ),
            _ => provider::response("openai-completions", true),
        })
    });
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("a.txt"), "alpha\nmore\n").unwrap();
    std::fs::write(home.path().join("b.txt"), "beta\nmore\n").unwrap();
    let (mut child, mut c) = start(home.path(), &server.url()).await;

    // With no `--allow-tools` option, `exec` is available, and the
    // client approves the script and then each call of the script.
    c.prompt(json!(1), "go", None).await;
    let script = c.next_permission().await;
    assert_eq!(script["params"]["toolCall"]["toolCallId"], "allowed");
    c.write(acp::select(&script, "allow_once")).await;
    for (number, path) in [(1, "a.txt"), (2, "b.txt")] {
        let asked = c.next_permission().await;
        let call = &asked["params"]["toolCall"];
        assert_eq!(call["toolCallId"], format!("allowed.{number}"), "{asked}");
        assert_eq!(call["rawInput"]["path"], path, "{asked}");
        c.write(acp::select(&asked, "allow_once")).await;
    }
    c.finish(json!(1), "end_turn").await;
    assert_eq!(tool_result(&server, 1), "alpha,beta");
    // The client got each call of the script as a tool call of its own.
    // Model: `specs/agent-runtime/code_mode_display.qnt`.
    let question = |c: &Client, id: &str| {
        c.position(&format!("the question about {id}"), |row| {
            row["method"] == "session/request_permission"
                && row["params"]["toolCall"]["toolCallId"] == id
        })
    };
    let parent = c.update_position("tool_call", "allowed", "pending");
    for (id, path) in [("allowed.1", "a.txt"), ("allowed.2", "b.txt")] {
        // `tool_call` comes after the `tool_call` of the script, and before
        // the question about the call. It names the script as its parent.
        let call = c.update_position("tool_call", id, "pending");
        assert!(parent < call, "{:#?}", c.log);
        assert!(call < question(&c, id), "{:#?}", c.log);
        let update = &c.log[call]["params"]["update"];
        assert_eq!(update["_meta"]["dev.sawyer/parentToolCallId"], "allowed");
        assert_eq!(update["kind"], "read");
        assert_eq!(update["rawInput"]["path"], path);
        // The call has one final update, after the answer of the client.
        let ends = c.update_position("tool_call_update", id, "completed");
        assert!(question(&c, id) < ends, "{:#?}", c.log);
        // The final update of the script comes after the calls of the script.
        assert!(ends < c.update_position("tool_call_update", "allowed", "completed"));
        assert_eq!(c.announcements(id), 1);
    }
    assert_eq!(c.announcements("allowed"), 1);

    // A denied call is an exception in the script. The file is not read.
    c.prompt(json!(2), "go", None).await;
    let script = c.next_permission().await;
    assert_eq!(script["params"]["toolCall"]["toolCallId"], "denied");
    c.write(acp::select(&script, "allow_once")).await;
    let asked = c.next_permission().await;
    assert_eq!(asked["params"]["toolCall"]["toolCallId"], "denied.1");
    c.write(acp::select(&asked, "reject_once")).await;
    c.finish(json!(2), "end_turn").await;
    assert_eq!(
        tool_result(&server, 3),
        "tools.read: permission denied: the host refused this call"
    );
    // The denied call has a `tool_call` before the question, and one final
    // update with the reason.
    let call = c.update_position("tool_call", "denied.1", "pending");
    let ends = c.update_position("tool_call_update", "denied.1", "failed");
    assert!(call < question(&c, "denied.1") && question(&c, "denied.1") < ends);
    let reason = &c.log[ends]["params"]["update"]["content"][0]["content"]["text"];
    assert_eq!(reason, "skipped (policy_denied)");
    assert!(ends < c.update_position("tool_call_update", "denied", "completed"));

    // A cancellation during the approval stops the script. `finish` fails if
    // the script asks for one more call.
    c.prompt(json!(3), "go", None).await;
    let script = c.next_permission().await;
    c.write(acp::select(&script, "allow_once")).await;
    let asked = c.next_permission().await;
    assert_eq!(asked["params"]["toolCall"]["toolCallId"], "aborted.1");
    c.cancel().await;
    c.finish(json!(3), "cancelled").await;
    // The call that waited has a final update before the answer to the
    // prompt. `finish` read that answer last.
    let call = c.update_position("tool_call", "aborted.1", "pending");
    let ends = c.update_position("tool_call_update", "aborted.1", "failed");
    assert!(call < question(&c, "aborted.1") && question(&c, "aborted.1") < ends);
    assert_eq!(c.announcements("aborted.1"), 1);
    // The answer comes too late. It starts nothing, and the session stays
    // in service.
    c.write(acp::select(&asked, "allow_once")).await;
    c.call("session/list", json!({"cwd":home.path()})).await;
    assert_eq!(server.requests.lock().unwrap().len(), 5);

    // A loaded session shows each script and its calls again, in the order
    // of a run. The stored result of a script has the list of its calls.
    let stored = c.session.clone();
    let from = c.log.len();
    c.open("session/load", Some(stored)).await;
    let replayed = |kind: &str, id: &str, status: &str| {
        let found = c.log[from..].iter().position(|row| {
            let update = &row["params"]["update"];
            update["sessionUpdate"] == kind
                && update["toolCallId"] == id
                && update["status"] == status
        });
        let rows = &c.log[from..];
        from + found.unwrap_or_else(|| panic!("no replayed {kind} {id} {status}\n{rows:#?}"))
    };
    let parent = replayed("tool_call", "allowed", "pending");
    assert_eq!(
        c.log[parent]["params"]["update"]["rawInput"]["code"],
        read_two
    );
    for id in ["allowed.1", "allowed.2"] {
        let call = replayed("tool_call", id, "pending");
        let update = &c.log[call]["params"]["update"];
        assert_eq!(update["_meta"]["dev.sawyer/parentToolCallId"], "allowed");
        let ends = replayed("tool_call_update", id, "completed");
        assert!(parent < call && call < ends, "{:#?}", &c.log[from..]);
        assert!(ends < replayed("tool_call_update", "allowed", "completed"));
    }
    let call = replayed("tool_call", "denied.1", "pending");
    let ends = replayed("tool_call_update", "denied.1", "failed");
    assert!(replayed("tool_call", "denied", "pending") < call && call < ends);
    let reason = &c.log[ends]["params"]["update"]["content"][0]["content"]["text"];
    assert_eq!(reason, "skipped (policy_denied)");
    assert!(ends < replayed("tool_call_update", "denied", "completed"));

    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

// The model uses one call id in two rounds of a run, and in a later run. Each
// such call is a tool call of its own for the client, and so is each call of
// its script. Model: the fixed runs `replayRoundTest` and `replayPromptTest`
// of `specs/agent-runtime/code_mode_calls_trace.qnt`.
#[tokio::test]
async fn platform_acp_client_gets_each_call_with_a_repeated_id() {
    let read_one = r#"(await tools.read({ path: "a.txt" })).split("\n")[0];"#;
    let server = provider::Server::with_sse("openai-completions", "fixture", move |round| {
        Some(match round {
            // The first run has two rounds with the call id `same`. The
            // second run has one.
            1 | 2 | 4 => exec_call("same", read_one),
            _ => provider::response("openai-completions", true),
        })
    });
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("a.txt"), "alpha\nmore\n").unwrap();
    let (mut child, mut c) = start(home.path(), &server.url()).await;

    // The kernel keeps the records of a run, so the nested call of the
    // second round gets a new number. The second run starts with no record,
    // so its nested call gets the number 1 again.
    for (prompt, nested) in [(1, vec!["same.1", "same.2"]), (2, vec!["same.1"])] {
        c.prompt(json!(prompt), "go", None).await;
        for id in nested {
            let script = c.next_permission().await;
            assert_eq!(script["params"]["toolCall"]["toolCallId"], "same");
            c.write(acp::select(&script, "allow_once")).await;
            let asked = c.next_permission().await;
            assert_eq!(asked["params"]["toolCall"]["toolCallId"], id, "{asked}");
            c.write(acp::select(&asked, "allow_once")).await;
        }
        c.finish(json!(prompt), "end_turn").await;
    }
    assert_eq!(tool_result(&server, 4), "alpha");

    // Each call has a `tool_call` and then one final update, and the next
    // call with the same id comes after that update. `from`: the first
    // message to read.
    let pairs = |c: &Client, from: usize, id: &str| {
        let after = |at: &usize| *at >= from;
        let calls = c.update_positions("tool_call", id, "pending");
        let ends = c.update_positions("tool_call_update", id, "completed");
        let calls: Vec<usize> = calls.into_iter().filter(after).collect();
        let ends: Vec<usize> = ends.into_iter().filter(after).collect();
        assert_eq!(calls.len(), ends.len(), "{id}: {:#?}", &c.log[from..]);
        let pairs: Vec<(usize, usize)> = calls.into_iter().zip(ends).collect();
        for (index, (call, end)) in pairs.iter().enumerate() {
            assert!(call < end, "{id}: {:#?}", &c.log[from..]);
            assert!(
                index == 0 || pairs[index - 1].1 < *call,
                "{id}: {:#?}",
                &c.log[from..]
            );
        }
        pairs
    };
    // The calls of the model with the id `same`, and the nested call of
    // each one, in the order of the calls.
    let check = |c: &Client, from: usize| {
        let scripts = pairs(c, from, "same");
        assert_eq!(scripts.len(), 3, "{:#?}", &c.log[from..]);
        let first = pairs(c, from, "same.1");
        let second = pairs(c, from, "same.2");
        assert_eq!((first.len(), second.len()), (2, 1), "{:#?}", &c.log[from..]);
        // The messages of a nested call are between the `tool_call` and the
        // final update of its script.
        for (script, nested) in [
            (scripts[0], first[0]),
            (scripts[1], second[0]),
            (scripts[2], first[1]),
        ] {
            assert!(
                script.0 < nested.0 && nested.1 < script.1,
                "{:#?}",
                &c.log[from..]
            );
            let update = &c.log[nested.0]["params"]["update"];
            assert_eq!(update["_meta"]["dev.sawyer/parentToolCallId"], "same");
        }
    };
    check(&c, 0);

    // A loaded session shows the same calls again.
    let stored = c.session.clone();
    let from = c.log.len();
    c.open("session/load", Some(stored)).await;
    check(&c, from);

    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

// A cancel while a call has the answer of the client and waits for the call
// before it. The adapter denies the question that waits and sends the abort
// in one handler, and the run makes no step between them. Thus the call
// with the answer does not start. The adapter can read the cancel before the
// run takes the answer: the result is the same. Model: the fixed run
// `replayCancelOrderTest` of `specs/agent-runtime/code_mode_calls_trace.qnt`.
#[tokio::test]
async fn platform_acp_cancel_starts_no_call_that_has_its_answer() {
    let read_both = r#"
        await Promise.all([tools.read({ path: "a.txt" }), tools.read({ path: "b.txt" })]);
    "#;
    let server = provider::Server::with_sse("openai-completions", "fixture", move |round| {
        Some(match round {
            1 => exec_call("both", read_both),
            _ => provider::response("openai-completions", true),
        })
    });
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("a.txt"), "alpha\nmore\n").unwrap();
    std::fs::write(home.path().join("b.txt"), "beta\nmore\n").unwrap();
    let (mut child, mut c) = start(home.path(), &server.url()).await;

    c.prompt(json!(1), "go", None).await;
    let script = c.next_permission().await;
    assert_eq!(script["params"]["toolCall"]["toolCallId"], "both");
    c.write(acp::select(&script, "allow_once")).await;
    // The two calls of the script ask the client at the same time.
    let mut asked = [c.next_permission().await, c.next_permission().await];
    let id = |row: &serde_json::Value| row["params"]["toolCall"]["toolCallId"].to_string();
    asked.sort_by_key(id);
    assert_eq!(asked[0]["params"]["toolCall"]["toolCallId"], "both.1");
    assert_eq!(asked[1]["params"]["toolCall"]["toolCallId"], "both.2");
    // The client allows the second call. The first question still waits.
    c.write(acp::select(&asked[1], "allow_once")).await;
    c.cancel().await;
    c.finish(json!(1), "cancelled").await;
    // A late answer to the first question starts nothing.
    c.write(acp::select(&asked[0], "allow_once")).await;
    c.call("session/list", json!({"cwd":home.path()})).await;
    assert_eq!(server.requests.lock().unwrap().len(), 1);

    for id in ["both.1", "both.2"] {
        // No call started, and each call has one final update: the tool did
        // not run.
        for status in ["in_progress", "completed"] {
            let found = c.update_positions("tool_call_update", id, status);
            assert!(found.is_empty(), "{id} {status}: {:#?}", c.log);
        }
        let ends = c.update_positions("tool_call_update", id, "failed");
        assert_eq!(ends.len(), 1, "{id}: {:#?}", c.log);
        let reason = &c.log[ends[0]]["params"]["update"]["content"][0]["content"]["text"];
        let reason = reason.as_str().expect("the reason of the final update");
        assert!(reason.starts_with("skipped ("), "{id}: {reason}");
        assert_eq!(c.announcements(id), 1);
    }

    drop(c);
    assert!(timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}
