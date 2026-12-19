//! The feed on real kernel checkpoints. Each test names the fixed run of
//! `specs/agent-runtime/code_mode_display.qnt` that it follows.
use super::*;
use sawyer_runtime::{
    checkpoint::{Effect, NestedAdmission},
    conformance::calls,
    protocol::{Dispatch, EffectClass, Limits, OwnerToken},
};
use serde_json::json;

const PARENT: &str = "tc1";

/// A run in which the model made the one call `tc1`, a script, and the
/// script runs.
fn script() -> (Checkpoint, OwnerToken, Dispatch) {
    calls::script_run(
        "lane",
        "scope",
        Limits::default(),
        calls::call(PARENT, "exec", json!({ "code": "read" })),
        EffectClass::NonIdempotent,
    )
}

/// The script makes one nested call. The kernel records it.
fn nest(cp: &mut Checkpoint, parent: &Dispatch, path: &str) {
    let call = calls::call("", "read", json!({ "path": path }));
    let made = cp.nest_call(parent, call.name, call.arguments).unwrap();
    assert!(matches!(made, NestedAdmission::Recorded(_)), "{made:?}");
}

fn start() -> AgentEvent {
    AgentEvent::ToolExecutionStart {
        tool_call_id: PARENT.into(),
        tool_name: "exec".into(),
        args: json!({ "code": "read" }),
    }
}

fn end() -> AgentEvent {
    AgentEvent::ToolExecutionEnd {
        tool_call_id: PARENT.into(),
        tool_name: "exec".into(),
        result: crate::AgentToolResult::text("script result"),
        is_error: false,
    }
}

/// Each event that the feed can give now: `(id, state)` for a nested call,
/// and `("end", ..)` for the end of the parent call.
fn drain(feed: &mut Feed) -> Vec<(String, &'static str)> {
    std::iter::from_fn(|| feed.next())
        .map(|event| match event {
            RunEvent::Nested(call) => (call.tool_call_id, call.status.label()),
            RunEvent::Agent(_) => ("end".to_owned(), ""),
        })
        .collect()
}

fn states(feed: &mut Feed, cp: &Checkpoint) -> Vec<(String, &'static str)> {
    feed.read(cp);
    drain(feed)
}

fn row(id: &str, state: &'static str) -> (String, &'static str) {
    (id.to_owned(), state)
}

// `holdTest` and `earlyChildTest`: the fault `early_child` gives the event of
// a nested call before the first event of its parent.
#[test]
fn an_event_of_a_nested_call_waits_for_the_first_event_of_its_parent() {
    let (mut cp, _owner, parent) = script();
    nest(&mut cp, &parent, "a.txt");
    let mut feed = Feed::default();
    assert_eq!(states(&mut feed, &cp), []);
    assert!(!feed.watches());
    assert!(feed.take(start()).is_some());
    assert!(feed.watches());
    assert_eq!(drain(&mut feed), [row("tc1.1", "pending")]);
}

// `riseTest`: the fault `each_change` gives an event for a read that shows no
// higher state.
#[test]
fn the_feed_gives_one_event_for_each_higher_state() {
    let (mut cp, owner, parent) = script();
    let mut feed = Feed::default();
    assert!(feed.take(start()).is_some());
    nest(&mut cp, &parent, "a.txt");
    assert_eq!(states(&mut feed, &cp), [row("tc1.1", "pending")]);

    // The host asks the client. The kernel records the wait.
    let Effect::Authorize {
        operation,
        policy_revision,
        ..
    } = cp.advance(&owner).unwrap()
    else {
        panic!("the scheduler offers the authorization")
    };
    // The authorization started. For a reader, the call is pending as before.
    assert_eq!(states(&mut feed, &cp), []);
    assert!(cp.wait_approval(&operation, &policy_revision).unwrap());
    assert_eq!(
        states(&mut feed, &cp),
        [row("tc1.1", "waiting for approval")]
    );
    assert_eq!(states(&mut feed, &cp), []);

    // The client refuses the call.
    assert!(cp
        .deny(&operation, &policy_revision, "refused".into())
        .unwrap());
    feed.read(&cp);
    let Some(RunEvent::Nested(denied)) = feed.next() else {
        panic!("the feed gives the final state")
    };
    assert_eq!(denied.status, NestedStatus::Skipped);
    assert_eq!(denied.state_text(), "skipped (policy_denied)");
    assert_eq!(denied.parent_tool_call_id, PARENT);
    assert_eq!(denied.args, json!({ "path": "a.txt" }));
    assert_eq!(states(&mut feed, &cp), []);
}

// `lateChildTest`: the fault `late_child` gives the end of a call before an
// event of its nested call.
#[test]
fn the_end_of_a_call_comes_after_each_event_of_its_nested_calls() {
    let (mut cp, owner, parent) = script();
    let mut feed = Feed::default();
    assert!(feed.take(start()).is_some());
    let mut steps = (&mut cp, &owner);
    let read = calls::call("", "read", json!({ "path": "a.txt" }));
    let nested = calls::run_nested(&mut steps, &parent, read, EffectClass::ReadOnly, true);
    assert_eq!(states(&mut feed, &cp), [row("tc1.1", "running")]);
    assert!(cp
        .tool_result(&nested, calls::known(json!("text")))
        .unwrap());
    feed.read(&cp);
    // The controller gives the end of the script before the run gave the
    // last state of the nested call.
    assert!(feed.take(end()).is_none());
    assert!(!feed.watches());
    assert_eq!(
        drain(&mut feed),
        [row("tc1.1", "completed"), row("end", "")]
    );
}

/// The call `tc1` gives its result. In the next round, the model makes a
/// call with the same id, and that call runs.
fn second_round(cp: &mut Checkpoint, owner: &OwnerToken, parent: &Dispatch) -> Dispatch {
    assert!(cp
        .tool_result(parent, calls::known(json!("script result")))
        .unwrap());
    let effect = cp.advance(owner).unwrap();
    let Effect::Model { operation, .. } = effect else {
        panic!("the scheduler asks the model: {effect:?}")
    };
    let mut steps = (cp, owner);
    let again = calls::call(PARENT, "exec", json!({ "code": "read" }));
    calls::model_calls(&mut steps, &operation, "second answer", [again]);
    calls::run_next(&mut steps, EffectClass::NonIdempotent, true)
}

/// The script makes a nested call, and the tool of that call gives its
/// result.
fn nested_result(cp: &mut Checkpoint, owner: &OwnerToken, parent: &Dispatch, path: &str) {
    let mut steps = (&mut *cp, owner);
    let read = calls::call("", "read", json!({ "path": path }));
    let nested = calls::run_nested(&mut steps, parent, read, EffectClass::ReadOnly, true);
    assert!(cp
        .tool_result(&nested, calls::known(json!("text")))
        .unwrap());
}

// `staleOpenedTest`: the fault `stale_opened` gives the event of a nested
// call of the second round before the second start of the call with that id.
#[test]
fn a_later_call_with_the_same_id_has_a_first_event_of_its_own() {
    let (mut cp, owner, parent) = script();
    let mut feed = Feed::default();
    assert!(feed.take(start()).is_some());
    nested_result(&mut cp, &owner, &parent, "a.txt");
    let second = second_round(&mut cp, &owner, &parent);
    nest(&mut cp, &second, "b.txt");
    // The runner is ahead of the reader: the feed reads the second round
    // before it takes the end of the first call.
    feed.read(&cp);
    assert!(feed.take(end()).is_none());
    assert_eq!(
        drain(&mut feed),
        [row("tc1.1", "completed"), row("end", "")]
    );
    // The nested call of the second call waits for the second start.
    assert_eq!(states(&mut feed, &cp), []);
    assert!(feed.take(start()).is_some());
    assert_eq!(drain(&mut feed), [row("tc1.2", "pending")]);
    // The reader is at the runner: the second round starts after the end of
    // the first call.
    let mut feed = Feed::default();
    assert!(feed.take(start()).is_some());
    assert!(feed.take(end()).is_some());
    assert_eq!(states(&mut feed, &cp), [row("tc1.1", "completed")]);
    assert!(feed.take(start()).is_some());
    assert_eq!(drain(&mut feed), [row("tc1.2", "pending")]);
}

// A script makes many calls, one after the other. A read does not visit the
// records again for which the feed gave the final state.
#[test]
fn a_read_starts_after_the_records_with_a_final_state() {
    const CALLS: usize = 12;
    let (mut cp, owner, parent) = script();
    let mut feed = Feed::default();
    assert!(feed.take(start()).is_some());
    let mut shown = Vec::new();
    for number in 1..=CALLS {
        nested_result(&mut cp, &owner, &parent, "a.txt");
        shown.extend(states(&mut feed, &cp));
        // A read with no new state, as at a commit that changes no call.
        shown.extend(states(&mut feed, &cp));
        assert_eq!(shown.len(), number);
        assert_eq!(
            shown[number - 1],
            row(&format!("tc1.{number}"), "completed")
        );
    }
    // Each read visits the one new record. A read of each record at each
    // commit visits 2 * (1 + 2 + ... + CALLS) records.
    assert_eq!(feed.visited, CALLS);
    // A record that has no final state stays in the next read.
    nest(&mut cp, &parent, "b.txt");
    let waits = row(&format!("tc1.{}", CALLS + 1), "pending");
    assert_eq!(states(&mut feed, &cp), [waits]);
    assert_eq!(states(&mut feed, &cp), []);
    assert_eq!(feed.visited, CALLS + 2);
}

// A resumed session reads the nested calls from the result message of the
// script. The list has the id, the tool, the arguments, and the final state
// of each call, in the order of the calls.
#[test]
fn the_result_message_gives_the_nested_calls_of_a_stored_session() {
    let (mut cp, owner, parent) = script();
    let mut steps = (&mut cp, &owner);
    let read = calls::call("", "read", json!({ "path": "a.txt" }));
    let nested = calls::run_nested(&mut steps, &parent, read, EffectClass::ReadOnly, true);
    assert!(cp
        .tool_result(&nested, calls::known(json!("text")))
        .unwrap());
    nest(&mut cp, &parent, "b.txt");
    let Effect::Authorize {
        operation,
        policy_revision,
        ..
    } = cp.advance(&owner).unwrap()
    else {
        panic!("the scheduler offers the authorization")
    };
    assert!(cp
        .deny(&operation, &policy_revision, "refused".into())
        .unwrap());
    assert!(cp
        .tool_result(&parent, calls::known(json!("script result")))
        .unwrap());
    assert!(matches!(cp.advance(&owner).unwrap(), Effect::Model { .. }));

    let message = cp.messages.iter().next_back().expect("the result message");
    let stored = NestedToolCall::stored(PARENT, message).unwrap();
    let shown: Vec<_> = stored
        .iter()
        .map(|call| (call.tool_call_id.as_str(), call.state_text()))
        .collect();
    assert_eq!(
        shown,
        [
            ("tc1.1", "completed".to_owned()),
            ("tc1.2", "skipped (policy_denied)".to_owned())
        ]
    );
    // The live feed gave the same final states.
    let mut feed = Feed::default();
    assert!(feed.take(start()).is_some());
    let live: Vec<_> = std::iter::from_fn(|| {
        feed.read(&cp);
        feed.next()
    })
    .filter_map(|event| match event {
        RunEvent::Nested(call) => Some(call),
        RunEvent::Agent(_) => None,
    })
    .collect();
    assert_eq!(live, stored);
}

// A result message with a list of nested calls that does not parse. The
// plain read of the transcript gives the message. The read with the nested
// calls is an error: a damaged store does not show an empty list.
#[test]
fn a_damaged_list_fails_only_the_read_with_the_nested_calls() {
    let result = sawyer_ai::Message::ToolResult(sawyer_ai::ToolResultMessage {
        tool_call_id: PARENT.into(),
        tool_name: "exec".into(),
        content: vec![sawyer_ai::InputContent::Text(sawyer_ai::TextContent {
            text: "script result".into(),
            text_signature: None,
        })],
        details: None,
        is_error: false,
        timestamp: 0,
    });
    let mut record = crate::runtime_adapter::encode(Id("result".into()), &result).unwrap();
    let history = |record: &Message| {
        let messages = vec![record.clone()];
        let cp = Checkpoint::new(
            Id("lane".into()),
            "scope".into(),
            messages,
            Limits::default(),
        );
        SessionHistory(Arc::new(cp))
    };
    let read: Vec<_> = history(&record)
        .messages_with_nested()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        matches!(read.as_slice(), [(sawyer_ai::Message::ToolResult(_), nested)] if nested.is_empty())
    );
    record.metadata.insert(
        sawyer_runtime::protocol::NESTED_METADATA.to_owned(),
        json!("damaged"),
    );
    let damaged = history(&record);
    assert!(matches!(
        damaged.messages().next(),
        Some(Ok(sawyer_ai::Message::ToolResult(_)))
    ));
    let error = damaged
        .messages_with_nested()
        .next()
        .expect("one message")
        .unwrap_err();
    assert!(error.contains("invalid nested call list"), "{error}");
}

#[test]
fn a_nested_call_has_the_json_form_of_an_event() {
    let call = NestedToolCall {
        parent_tool_call_id: PARENT.into(),
        tool_call_id: "tc1.1".into(),
        tool_name: "read".into(),
        args: json!({ "path": "a.txt" }),
        status: NestedStatus::Waiting,
        cause: None,
    };
    assert_eq!(
        serde_json::to_value(&call).unwrap(),
        json!({
            "type": "nested_tool_call",
            "parentToolCallId": "tc1",
            "toolCallId": "tc1.1",
            "toolName": "read",
            "args": { "path": "a.txt" },
            "status": "waiting"
        })
    );
    let skipped = NestedToolCall {
        status: NestedStatus::Skipped,
        cause: Some(SkipCauseCode::PolicyDenied),
        ..call
    };
    let json = serde_json::to_value(&skipped).unwrap();
    assert_eq!(json["status"], "skipped");
    assert_eq!(json["cause"], "policy_denied");
}

#[test]
fn the_report_of_a_closed_list_has_one_line_for_each_call_with_its_end() {
    use sawyer_runtime_interfaces::{ClosedCall, ClosedEnd};
    let closed = |number: u32, name: &str, arguments: Value, end| ClosedCall {
        id: format!("{PARENT}.{number}"),
        name: name.into(),
        arguments,
        end,
    };
    let skipped = |code: &str| ClosedEnd::Skipped { code: code.into() };
    let long = json!({ "path": "b.txt", "content": "x".repeat(300) });
    let calls: Vec<NestedToolCall> = [
        closed(
            1,
            "read",
            json!({ "path": "a.txt" }),
            ClosedEnd::Completed { error: false },
        ),
        closed(
            2,
            "write",
            long.clone(),
            ClosedEnd::Completed { error: true },
        ),
        closed(
            3,
            "read",
            json!({ "path": "c.txt" }),
            skipped("policy_denied"),
        ),
        closed(4, "read", Value::Null, ClosedEnd::Unknown),
        closed(5, "read", json!({}), skipped("parent_ended")),
    ]
    .into_iter()
    .map(|call| NestedToolCall::closed(PARENT, call))
    .collect();

    // A closed call has the form of a call for display.
    assert_eq!(
        calls[2],
        NestedToolCall {
            parent_tool_call_id: PARENT.into(),
            tool_call_id: "tc1.3".into(),
            tool_name: "read".into(),
            args: json!({ "path": "c.txt" }),
            status: NestedStatus::Skipped,
            cause: Some(SkipCauseCode::PolicyDenied),
        }
    );
    assert_eq!(calls[1].status, NestedStatus::Failed);
    assert_eq!(calls[3].status, NestedStatus::Unknown);

    let report = NestedToolCall::report(&calls);
    let lines: Vec<&str> = report.lines().collect();
    assert_eq!(lines.len(), 5);
    assert_eq!(lines[0], r#"1. read {"path":"a.txt"}: completed"#);
    // The arguments of a call keep their first 200 characters.
    assert_eq!(
        lines[1],
        format!("2. write {}...: failed", &long.to_string()[..200])
    );
    assert_eq!(
        lines[2],
        r#"3. read {"path":"c.txt"}: skipped (policy_denied)"#
    );
    assert_eq!(lines[3], "4. read null: result unknown");
    assert_eq!(lines[4], "5. read {}: skipped (parent_ended)");
    assert_eq!(NestedToolCall::report(&[]), "");
}
