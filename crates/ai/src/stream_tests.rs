//! End-to-end tests for the streaming layer, driven through the public API
//! (registry + dispatch + faux provider). Streams are drained with
//! `futures::executor::block_on`, so no async runtime is needed.

use futures::executor::block_on;
use futures::StreamExt;
use serde_json::json;

use crate::providers::faux::{
    faux_assistant_message, faux_text, faux_tool_call, register_faux_provider,
    RegisterFauxProviderOptions,
};
use crate::{
    complete, stream, AbortSignal, AssistantContent, AssistantMessageEvent, Context, Message,
    StopReason, StreamOptions, TextContent, ToolCall, UserContent, UserMessage,
};

fn user_ctx(text: &str) -> Context {
    Context {
        messages: vec![Message::User(UserMessage {
            content: UserContent::Text(text.to_string()),
            timestamp: 0,
        })],
        ..Default::default()
    }
}

fn drain(s: crate::AssistantMessageEventStream) -> Vec<AssistantMessageEvent> {
    block_on(s.collect())
}

fn collected_text(events: &[AssistantMessageEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            AssistantMessageEvent::TextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn streams_text_start_deltas_end_done() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_text("hello world")],
        StopReason::Stop,
    )
    .into()]);
    let model = handle.get_model().clone();

    let events =
        drain(stream(&model, &user_ctx("hi"), StreamOptions::default()).expect("provider"));

    assert!(matches!(
        events.first(),
        Some(AssistantMessageEvent::Start { .. })
    ));
    assert!(events
        .iter()
        .any(|e| matches!(e, AssistantMessageEvent::TextStart { .. })));
    assert!(events
        .iter()
        .any(|e| matches!(e, AssistantMessageEvent::TextEnd { .. })));
    assert_eq!(collected_text(&events), "hello world");

    match events.last().expect("terminal") {
        AssistantMessageEvent::Done { message, reason } => {
            assert_eq!(*reason, StopReason::Stop);
            assert_eq!(
                message.content,
                vec![AssistantContent::Text(TextContent {
                    text: "hello world".to_string(),
                    text_signature: None,
                })]
            );
        }
        other => panic!("expected Done, got {other:?}"),
    }

    assert_eq!(handle.call_count(), 1);
    handle.unregister();
}

#[test]
fn small_token_size_produces_multiple_deltas() {
    let handle = register_faux_provider(RegisterFauxProviderOptions {
        token_size: Some((1, 1)), // chunk = 4 chars
        ..Default::default()
    });
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_text("abcdefghij")],
        StopReason::Stop,
    )
    .into()]);
    let model = handle.get_model().clone();

    let events =
        drain(stream(&model, &user_ctx("hi"), StreamOptions::default()).expect("provider"));
    let delta_count = events
        .iter()
        .filter(|e| matches!(e, AssistantMessageEvent::TextDelta { .. }))
        .count();
    assert_eq!(delta_count, 3); // 10 chars / 4 = 3 chunks
    assert_eq!(collected_text(&events), "abcdefghij");
    handle.unregister();
}

#[test]
fn complete_returns_final_message() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_text("done")],
        StopReason::Stop,
    )
    .into()]);
    let model = handle.get_model().clone();

    let message =
        block_on(complete(&model, user_ctx("hi"), StreamOptions::default())).expect("complete");
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert_eq!(
        message.content,
        vec![AssistantContent::Text(TextContent {
            text: "done".to_string(),
            text_signature: None,
        })]
    );
    handle.unregister();
}

#[test]
fn streams_tool_call_with_arguments() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_tool_call("read", json!({ "path": "a.txt" }), "tc_1")],
        StopReason::ToolUse,
    )
    .into()]);
    let model = handle.get_model().clone();

    let events = drain(stream(&model, &user_ctx("read it"), StreamOptions::default()).expect("p"));

    let tool_call_ended = events.iter().any(|e| {
        matches!(
            e,
            AssistantMessageEvent::ToolcallEnd { tool_call, .. } if tool_call.name == "read"
        )
    });
    assert!(tool_call_ended);

    match events.last().expect("terminal") {
        AssistantMessageEvent::Done { message, reason } => {
            assert_eq!(*reason, StopReason::ToolUse);
            assert_eq!(
                message.content,
                vec![AssistantContent::ToolCall(ToolCall {
                    id: "tc_1".to_string(),
                    name: "read".to_string(),
                    arguments: json!({ "path": "a.txt" }),
                    thought_signature: None,
                })]
            );
        }
        other => panic!("expected Done, got {other:?}"),
    }
    handle.unregister();
}

#[test]
fn aborted_before_streaming_emits_error() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_text("never seen")],
        StopReason::Stop,
    )
    .into()]);
    let model = handle.get_model().clone();

    let signal = AbortSignal::new();
    signal.abort();
    let options = StreamOptions {
        signal: Some(signal),
        ..Default::default()
    };

    let events = drain(stream(&model, &user_ctx("hi"), options).expect("provider"));
    assert_eq!(events.len(), 1);
    match &events[0] {
        AssistantMessageEvent::Error { reason, error } => {
            assert_eq!(*reason, StopReason::Aborted);
            assert_eq!(error.error_message.as_deref(), Some("Request was aborted"));
        }
        other => panic!("expected Error, got {other:?}"),
    }
    handle.unregister();
}

#[test]
fn no_queued_response_yields_error_event() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    let model = handle.get_model().clone();

    let message =
        block_on(complete(&model, user_ctx("hi"), StreamOptions::default())).expect("complete");
    assert_eq!(message.stop_reason, StopReason::Error);
    assert_eq!(
        message.error_message.as_deref(),
        Some("No more faux responses queued")
    );
    handle.unregister();
}

#[test]
fn multi_call_tool_loop_consumes_queue_in_order() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![
        faux_assistant_message(
            vec![faux_tool_call("read", json!({ "path": "a" }), "tc_1")],
            StopReason::ToolUse,
        )
        .into(),
        faux_assistant_message(vec![faux_text("all done")], StopReason::Stop).into(),
    ]);
    let model = handle.get_model().clone();

    let first =
        block_on(complete(&model, user_ctx("go"), StreamOptions::default())).expect("first");
    assert_eq!(first.stop_reason, StopReason::ToolUse);

    let second =
        block_on(complete(&model, user_ctx("go"), StreamOptions::default())).expect("second");
    assert_eq!(second.stop_reason, StopReason::Stop);

    assert_eq!(handle.call_count(), 2);
    assert_eq!(handle.pending_response_count(), 0);
    handle.unregister();
}

#[test]
fn session_prompt_cache_accounts_repeated_prompt() {
    let handle = register_faux_provider(RegisterFauxProviderOptions::default());
    handle.set_responses(vec![
        faux_assistant_message(vec![faux_text("a")], StopReason::Stop).into(),
        faux_assistant_message(vec![faux_text("b")], StopReason::Stop).into(),
    ]);
    let model = handle.get_model().clone();

    let opts = || StreamOptions {
        session_id: Some("s1".to_string()),
        ..Default::default()
    };

    let first = block_on(complete(&model, user_ctx("hello there"), opts())).expect("first");
    assert!(first.usage.cache_write > 0);
    assert_eq!(first.usage.cache_read, 0);
    assert!(first.usage.total_tokens > 0);

    // Same prompt + session => the second call reads from the prompt cache.
    let second = block_on(complete(&model, user_ctx("hello there"), opts())).expect("second");
    assert!(second.usage.cache_read > 0);
    handle.unregister();
}

/// The deltas alone rebuild the message. At every chunk size, the content that
/// a `PartialAccumulator` holds before the terminal event equals the content of
/// the final message, and the tool-call deltas join into its exact arguments.
#[test]
fn deltas_rebuild_the_final_message_at_every_chunk_size() {
    use crate::providers::faux::faux_thinking;
    use crate::PartialAccumulator;

    let arguments = json!({ "path": "src/é.rs", "content": "line 1\n\"quoted\" ☕\n" });
    for token_size in 1..=9 {
        let handle = register_faux_provider(RegisterFauxProviderOptions {
            token_size: Some((token_size, token_size)),
            ..Default::default()
        });
        handle.set_responses(vec![faux_assistant_message(
            vec![
                faux_thinking("first, think — carefully"),
                faux_text("Répondre: 日本語 and plain text."),
                faux_tool_call("write", arguments.clone(), "tc-1"),
            ],
            StopReason::ToolUse,
        )
        .into()]);
        let events = drain(
            stream(
                handle.get_model(),
                &user_ctx("go"),
                StreamOptions::default(),
            )
            .expect("provider"),
        );
        handle.unregister();

        let mut so_far = PartialAccumulator::new();
        let mut call_text = String::new();
        let mut final_message = None;
        for event in &events {
            match event {
                AssistantMessageEvent::Done { message, .. } => final_message = Some(message),
                AssistantMessageEvent::ToolcallDelta { delta, .. } => {
                    call_text.push_str(delta);
                    so_far.apply(event);
                }
                other => so_far.apply(other),
            }
        }
        let final_message = final_message.expect("a Done event");
        assert_eq!(
            so_far.message().content,
            final_message.content,
            "token size {token_size}"
        );
        let joined: serde_json::Value = serde_json::from_str(&call_text).expect("joined deltas");
        assert_eq!(joined, arguments, "token size {token_size}");
    }
}
