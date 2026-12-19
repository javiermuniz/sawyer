use super::*;
use crate::{AbortSignal, AssistantContent, Message, ThinkingLevel, Tool};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

fn model() -> Model {
    serde_json::from_value(json!({"id":"fixture","name":"fixture","provider":"chatgpt","api":"openai-responses","baseUrl":"https://invalid.invalid","reasoning":true,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"contextWindow":100,"maxTokens":10})).unwrap()
}

fn context() -> Context {
    Context {
        system_prompt: Some("Be brief".into()),
        messages: vec![serde_json::from_value(
            json!({"role":"user","content":"Hello","timestamp":1}),
        )
        .unwrap()],
        tools: None,
    }
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| {
            format!(
                ": comment\r\nevent: {}\r\ndata: {event}\r\n\r\n",
                event["type"]
            )
        })
        .collect()
}

async fn server(body: String, stall: bool) -> (ChatGptProvider, tokio::task::JoinHandle<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut provider = ChatGptProvider::new("fixture").unwrap();
    assert_eq!(provider.api(), api::OPENAI_RESPONSES);
    assert_eq!(provider.endpoint, "https://api.openai.com/v1/responses");
    provider.endpoint = format!("http://{}/v1/responses", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(stream.read_line(&mut headers).await.unwrap(), 0);
        }
        assert!(headers.starts_with("POST /v1/responses HTTP/1.1"));
        let headers = headers.to_lowercase();
        assert!(headers.contains("authorization: bearer fixture\r\n"));
        assert!(headers.contains("accept: text/event-stream"));
        assert!(!headers.contains("caller"));
        let size = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut bytes = vec![0; size];
        stream.read_exact(&mut bytes).await.unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        if stall {
            std::future::pending::<()>().await;
        }
        serde_json::from_slice(&bytes).unwrap()
    });
    (provider, handle)
}

async fn exchange(context: &Context, events: &[Value]) -> (Value, Vec<E>) {
    let (provider, handle) = server(sse(events), false).await;
    let options = SimpleStreamOptions {
        base: StreamOptions {
            temperature: Some(0.5),
            max_tokens: Some(10),
            headers: Some([("authorization".into(), "caller".into())].into()),
            ..Default::default()
        },
        reasoning: Some(ThinkingLevel::High),
        ..Default::default()
    };
    let events = provider
        .stream_simple(&model(), context, options)
        .collect()
        .await;
    (handle.await.unwrap(), events)
}

fn complete(output: Value) -> Value {
    json!({"type":"response.completed","response":{"status":"completed","id":"resp_1","output":output,"usage":{"input_tokens":12,"input_tokens_details":{"cached_tokens":5},"output_tokens":3,"total_tokens":15}}})
}

#[tokio::test]
async fn first_inference_streams_reasoning_text_and_usage() {
    let (body,events) = exchange(&context(), &[
        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"Plan"}),
        json!({"type":"response.output_text.delta","output_index":1,"delta":"Hi"}),
        complete(json!([{"type":"reasoning","summary":[{"type":"summary_text","text":"Plan"}]},{"type":"message","content":[{"type":"output_text","text":"Hi!"}]}]))
    ]).await;
    assert_eq!(
        body,
        json!({"model":"fixture","input":[{"role":"user","content":"Hello"}],"instructions":"Be brief","reasoning":{"effort":"high","summary":"auto"},"include":["reasoning.encrypted_content"],"store":false,"stream":true})
    );
    assert!(matches!(&events[2], E::ThinkingDelta{delta,..} if delta=="Plan"));
    assert!(matches!(&events[4], E::TextDelta{delta,..} if delta=="Hi"));
    let message = events.last().unwrap().final_message().unwrap();
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert_eq!(
        (
            message.usage.input,
            message.usage.cache_read,
            message.usage.output,
            message.usage.total_tokens
        ),
        (7, 5, 3, 15)
    );
}

fn call() -> Value {
    json!({"type":"function_call","namespace":"sawyer","name":"lookup","call_id":"call_1","arguments":"{}","status":"completed"})
}

#[tokio::test]
async fn tool_round_replays_native_items_and_explicit_results() {
    let mut context = context();
    context.tools = Some(vec![Tool {
        name: "lookup".into(),
        description: "Lookup".into(),
        parameters: json!({"type":"object"}),
    }]);
    let reasoning = json!({"type":"reasoning","summary":[],"encrypted_content":"opaque"});
    let (body, events) = exchange(&context, &[complete(json!([reasoning, call()]))]).await;
    assert_eq!(body["tools"][0]["type"], "namespace");
    assert_eq!(body["tools"][0]["name"], "sawyer");
    assert_eq!(body["tools"][0]["tools"][0]["name"], "lookup");
    let message = events.last().unwrap().final_message().unwrap();
    assert_eq!(message.stop_reason, StopReason::ToolUse);
    assert!(
        matches!(&message.content[0],AssistantContent::ToolCall(t) if t.name=="lookup" && t.id=="call_1")
    );
    context.messages.push(Message::Assistant(message.clone()));
    context.messages.push(serde_json::from_value(json!({"role":"toolResult","toolCallId":"call_1","toolName":"lookup","content":[{"type":"text","text":"found"}],"isError":false,"timestamp":2})).unwrap());
    let (body, _) = exchange(&context, &[complete(json!([]))]).await;
    assert!(body.get("previous_response_id").is_none());
    assert_eq!(
        body["input"],
        json!([{"role":"user","content":"Hello"},reasoning,call(),{"type":"function_call_output","call_id":"call_1","output":[{"type":"input_text","text":"found"}]}])
    );
}

#[tokio::test]
async fn no_calls_escape_failed_interrupted_or_invalid_batches() {
    for end in [
        None,
        Some(
            json!({"type":"response.failed","response":{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"private"}}}),
        ),
        Some(
            json!({"type":"error","code":"subscription_sharing_usage_unavailable","message":"private"}),
        ),
        Some(json!({"type":"response.incomplete"})),
        Some(
            json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}),
        ),
        Some(complete(json!([call(), call()]))),
    ] {
        let mut frames =
            vec![json!({"type":"response.output_item.done","output_index":0,"item":call()})];
        frames.extend(end.clone());
        let (_, events) = exchange(&context(), &frames).await;
        assert!(matches!(
            events.as_slice(),
            [
                E::Start { .. },
                E::Error {
                    reason: StopReason::Error,
                    ..
                }
            ]
        ));
        let error = events.last().unwrap().final_message().unwrap();
        assert!(error.content.is_empty());
        assert!(!format!("{error:?}").contains("private"));
        if let Some(end) = end {
            assert_eq!(
                error.failure.as_ref().unwrap().class,
                if end["response"]["incomplete_details"]["reason"] == "max_output_tokens" {
                    FailureClass::OutputLimit
                } else {
                    FailureClass::Permanent
                }
            );
            if end["type"] == "response.failed" {
                assert_eq!(
                    error.error_message.as_deref(),
                    Some("ChatGPT plan usage limit exceeded")
                );
            }
        }
    }
}

#[tokio::test]
async fn abort_wakes_a_stalled_stream() {
    let (provider, server) = server(
        sse(&[json!({"type":"response.output_text.delta","delta":"Hi"})]),
        true,
    )
    .await;
    let signal = AbortSignal::new();
    let mut stream = provider.stream(
        &model(),
        &context(),
        StreamOptions {
            signal: Some(signal.clone()),
            ..Default::default()
        },
    );
    assert!(matches!(stream.next().await, Some(E::Start { .. })));
    assert!(matches!(stream.next().await, Some(E::TextStart { .. })));
    assert!(matches!(stream.next().await, Some(E::TextDelta { .. })));
    let reader = tokio::spawn(stream.into_message());
    tokio::task::yield_now().await;
    signal.abort();
    let message = tokio::time::timeout(Duration::from_secs(2), reader)
        .await
        .unwrap()
        .unwrap();
    server.abort();
    assert_eq!(message.stop_reason, StopReason::Aborted);
}
