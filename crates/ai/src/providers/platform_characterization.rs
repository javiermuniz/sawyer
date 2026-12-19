//! Public-wrapper parity fixtures.
use super::{
    anthropic::AnthropicProvider, openai_completions::OpenAiCompletionsProvider,
    openai_responses::OpenAiResponsesProvider,
};
use crate::event::AssistantMessageEvent as E;
use crate::types::{AssistantMessage, FailureClass, ProviderFailure, StopReason};
use crate::{ApiProvider, Context, Message, Model, SimpleStreamOptions, StreamOptions};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn exchange(api: &str, simple: bool, status: &str, body: &str) -> (Value, Vec<E>) {
    exchange_with(api, simple, status, body, Destination::Catalog).await
}

#[derive(Clone, Copy)]
enum Destination<'a> {
    Catalog,
    Direct(Option<&'a str>),
}

async fn exchange_with(
    api: &str,
    simple: bool,
    status: &str,
    body: &str,
    dest: Destination<'_>,
) -> (Value, Vec<E>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prefix = if matches!(dest, Destination::Direct(_)) {
        "/relay%2Fblue"
    } else {
        ""
    };
    let base = format!("http://{}{prefix}", listener.local_addr().unwrap());
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0; 4096];
        let end = loop {
            let n = socket.read(&mut chunk).await.unwrap();
            assert_ne!(n, 0, "request headers ended early");
            bytes.extend_from_slice(&chunk[..n]);
            if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                break end + 4;
            }
        };
        let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
        let headers: BTreeMap<_, _> = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()))
            .collect();
        let length = headers["content-length"].parse::<usize>().unwrap();
        while bytes.len() < end + length {
            let n = socket.read(&mut chunk).await.unwrap();
            assert_ne!(n, 0, "request body ended early");
            bytes.extend_from_slice(&chunk[..n]);
        }
        let request: Value = serde_json::from_slice(&bytes[end..end + length]).unwrap();
        socket.write_all(response.as_bytes()).await.unwrap();
        (head.lines().next().unwrap().to_owned(), headers, request)
    });
    let provider: Box<dyn ApiProvider> = match (api, dest) {
        ("anthropic-messages", Destination::Direct(key)) => {
            Box::new(AnthropicProvider::direct(&base, key).unwrap())
        }
        ("openai-completions", Destination::Direct(key)) => {
            Box::new(OpenAiCompletionsProvider::direct(&base, key).unwrap())
        }
        ("openai-responses", Destination::Direct(key)) => {
            Box::new(OpenAiResponsesProvider::direct(&base, key).unwrap())
        }
        ("anthropic-messages", Destination::Catalog) => Box::new(AnthropicProvider::new(
            &base,
            crate::identity::client().unwrap(),
        )),
        ("openai-completions", Destination::Catalog) => {
            Box::new(OpenAiCompletionsProvider::new(&base).unwrap())
        }
        ("openai-responses", Destination::Catalog) => {
            Box::new(OpenAiResponsesProvider::new(&base).unwrap())
        }
        _ => unreachable!(),
    };
    let model: Model = serde_json::from_value(json!({
        "id":"fixture-model", "name":"fixture", "api":api, "provider":"fixture-provider",
        "baseUrl":base, "reasoning":false, "input":["text"],
        "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},
        "contextWindow":10000, "maxTokens":1000,
        "compat":{"sendSessionIdHeader":true,"sendSessionAffinityHeaders":true,"supportsResponsesWebsocket":matches!(dest, Destination::Direct(_))}
    }))
    .unwrap();
    let context = Context {
        system_prompt: Some("fixture-system".into()),
        messages: vec![serde_json::from_value::<Message>(json!({
            "role":"user", "content":"fixture-input", "timestamp":17
        }))
        .unwrap()],
        tools: None,
    };
    let options = StreamOptions {
        session_id: Some("fixture-session".into()),
        parent_session_id: Some("fixture-parent".into()),
        headers: Some(
            [
                ("x-sawyer-session-id".into(), "caller-session".into()),
                ("x-fixture".into(), "caller-value".into()),
            ]
            .into(),
        ),
        ..Default::default()
    };
    let stream = if simple {
        provider.stream_simple(&model, &context, SimpleStreamOptions::from_base(options))
    } else {
        provider.stream(&model, &context, options)
    };
    let events = stream.collect().await;
    let (line, headers, request) = server.await.unwrap();
    let path = match api {
        "anthropic-messages" => "messages",
        "openai-completions" => "chat/completions",
        _ => "responses",
    };
    assert_eq!(line, format!("POST {prefix}/v1/{path} HTTP/1.1"));
    if let Destination::Direct(key) = dest {
        let anthropic = api == "anthropic-messages";
        assert_eq!(
            headers.get("anthropic-version").map(String::as_str),
            anthropic.then_some("2023-06-01")
        );
        assert_eq!(
            headers.get("x-api-key").map(String::as_str),
            key.filter(|_| anthropic)
        );
        assert_eq!(
            headers.get("authorization").cloned(),
            key.filter(|_| !anthropic).map(|k| format!("Bearer {k}"))
        );
        assert!(!headers.contains_key("x-sawyer-responses-session"));
    }
    assert_eq!(headers["user-agent"], crate::identity::USER_AGENT);
    assert_eq!(headers["x-sawyer-session-id"], "caller-session");
    assert_eq!(headers["x-sawyer-parent-session-id"], "fixture-parent");
    assert_eq!(headers["x-session-affinity"], "fixture-session");
    assert_eq!(headers["x-fixture"], "caller-value");
    assert_eq!(request["model"], "fixture-model");
    if api != "anthropic-messages" {
        assert_eq!(request["prompt_cache_key"], "fixture-session");
    }
    (request, events)
}

#[tokio::test]
async fn platform_direct_requests_use_protocol_auth_and_http_only() {
    for api in [
        "openai-completions",
        "openai-responses",
        "anthropic-messages",
    ] {
        for key in [None, Some("fixture-key")] {
            for simple in [false, true] {
                let (_, events) = exchange_with(
                    api,
                    simple,
                    "401 Unauthorized",
                    "private provider text",
                    Destination::Direct(key),
                )
                .await;
                let [E::Error { error, .. }] = events.as_slice() else {
                    panic!("expected one error")
                };
                assert_eq!(
                    error.error_message.as_deref(),
                    Some("provider returned HTTP 401")
                );
            }
        }
    }
}

#[tokio::test]
async fn public_wrappers_preserve_transport_error_envelopes_and_headers() {
    for api in [
        "anthropic-messages",
        "openai-completions",
        "openai-responses",
    ] {
        let mut first_request = None;
        for simple in [false, true] {
            let (request, events) =
                exchange(api, simple, "400 Bad Request", "fixture-rejection").await;
            let expected = AssistantMessage {
                api: if api == "openai-completions" {
                    "sawyer"
                } else {
                    api
                }
                .into(),
                provider: "fixture-provider".into(),
                model: "fixture-model".into(),
                stop_reason: StopReason::Error,
                error_message: Some(
                    "daemon returned HTTP 400 Bad Request: fixture-rejection".into(),
                ),
                failure: Some(Box::new(ProviderFailure {
                    class: FailureClass::Permanent,
                    status: Some(400),
                    retry_after_ms: None,
                })),
                ..Default::default()
            };
            assert_eq!(events.len(), 1);
            let E::Error { reason, error } = &events[0] else {
                panic!("expected transport error")
            };
            assert_eq!(*reason, StopReason::Error);
            assert_eq!(*error, expected, "api={api}, simple={simple}");
            if let Some(first) = &first_request {
                assert_eq!(&request, first);
            } else {
                first_request = Some(request);
            }
        }
    }
}

#[tokio::test]
async fn public_wrappers_preserve_decoder_error_envelopes() {
    for (api, detail) in [
        ("anthropic-messages", "stream ended before message_stop"),
        ("openai-completions", "stream ended without finish_reason"),
        (
            "openai-responses",
            "Responses stream ended before response.completed",
        ),
    ] {
        for simple in [false, true] {
            let (_, events) = exchange(api, simple, "200 OK", "").await;
            let E::Error { reason, error } = events.last().unwrap() else {
                panic!("expected decoder error")
            };
            assert_eq!(*reason, StopReason::Error);
            assert_eq!(
                *error,
                AssistantMessage {
                    api: api.into(),
                    provider: "fixture-provider".into(),
                    model: "fixture-model".into(),
                    stop_reason: StopReason::Error,
                    error_message: Some(detail.into()),
                    failure: Some(Box::new(ProviderFailure {
                        class: FailureClass::Transport,
                        status: None,
                        retry_after_ms: None,
                    })),
                    ..Default::default()
                }
            );
        }
    }
}

#[tokio::test]
async fn public_wrappers_keep_success_labels_on_both_entry_points() {
    let cases = [
        (
            "anthropic-messages",
            vec![
                json!({"type":"message_start","message":{"id":"fixture-response","model":"fixture-model"}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"fixture-output"}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
                json!({"type":"message_stop"}),
            ],
        ),
        (
            "openai-completions",
            vec![
                json!({"id":"fixture-response","model":"fixture-model","choices":[{"index":0,"delta":{"role":"assistant","content":"fixture-output"}}]}),
                json!({"id":"fixture-response","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
            ],
        ),
        (
            "openai-responses",
            vec![json!({"type":"response.completed","response":{
                "id":"fixture-response","model":"fixture-model","status":"completed",
                "output":[{"type":"message","id":"fixture-output-id","role":"assistant","content":[{"type":"output_text","text":"fixture-output"}]}]
            }})],
        ),
    ];
    for (api, chunks) in cases {
        let body = chunks
            .iter()
            .map(|value| format!("data: {value}\n\n"))
            .collect::<String>();
        let mut first_request = None;
        for simple in [false, true] {
            let (request, events) = exchange(api, simple, "200 OK", &body).await;
            let E::Done { reason, message } = events.last().unwrap() else {
                panic!("expected success: {events:?}")
            };
            assert_eq!(*reason, StopReason::Stop);
            assert_eq!(message.api, api);
            assert_eq!(message.provider, "fixture-provider");
            assert_eq!(message.model, "fixture-model");
            assert_eq!(message.response_id.as_deref(), Some("fixture-response"));
            assert_eq!(
                message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        crate::types::AssistantContent::Text(text) => Some(text.text.as_str()),
                        _ => None,
                    })
                    .collect::<String>(),
                "fixture-output"
            );
            if let Some(first) = &first_request {
                assert_eq!(&request, first);
            } else {
                first_request = Some(request);
            }
        }
    }
}

#[tokio::test]
// Tungstenite fixes the handshake callback's error type to an HTTP response.
#[allow(clippy::result_large_err)]
async fn responses_wrapper_preserves_websocket_header_precedence() {
    for simple in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut tx = Some(tx);
            let mut socket = tokio_tungstenite::accept_hdr_async(
                socket,
                |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
                    let headers = request
                        .headers()
                        .iter()
                        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap().to_owned()))
                        .collect::<BTreeMap<_, _>>();
                    tx.take().unwrap().send(headers).unwrap();
                    Ok(response)
                },
            )
            .await
            .unwrap();
            let frame = socket.next().await.unwrap().unwrap().into_text().unwrap();
            let frame: Value = serde_json::from_str(&frame).unwrap();
            for event in [
                json!({"type":"response.created","response":{"id":"fixture-response"}}),
                json!({"type":"response.completed","response":{"id":"fixture-response","model":"fixture-model","status":"completed","output":[]}}),
            ] {
                socket
                    .send(tokio_tungstenite::tungstenite::Message::Text(
                        event.to_string().into(),
                    ))
                    .await
                    .unwrap();
            }
            frame
        });
        let provider = OpenAiResponsesProvider::new(&base).unwrap();
        let model: Model = serde_json::from_value(json!({
            "id":"fixture-model","name":"fixture","api":"openai-responses","provider":"fixture-provider",
            "baseUrl":base,"reasoning":false,"input":["text"],
            "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},
            "contextWindow":10000,"maxTokens":1000,
            "compat":{"supportsResponsesWebsocket":true,"sendSessionIdHeader":true,"sendSessionAffinityHeaders":true}
        })).unwrap();
        let context = Context {
            system_prompt: None,
            messages: vec![],
            tools: None,
        };
        let options = StreamOptions {
            session_id: Some("fixture-session".into()),
            parent_session_id: Some("fixture-parent".into()),
            headers: Some(
                [
                    ("user-agent".into(), "caller-agent".into()),
                    ("x-sawyer-session-id".into(), "caller-session".into()),
                    (
                        "x-sawyer-responses-session".into(),
                        "caller-wrong-session".into(),
                    ),
                ]
                .into(),
            ),
            ..Default::default()
        };
        let stream = if simple {
            provider.stream_simple(&model, &context, SimpleStreamOptions::from_base(options))
        } else {
            provider.stream(&model, &context, options)
        };
        let events: Vec<_> = stream.collect().await;
        assert!(matches!(events.last(), Some(E::Done { .. })), "{events:?}");
        let headers = rx.await.unwrap();
        assert_eq!(headers["user-agent"], "caller-agent");
        assert_eq!(headers["x-sawyer-session-id"], "caller-session");
        assert_eq!(headers["x-sawyer-parent-session-id"], "fixture-parent");
        assert_eq!(headers["x-session-affinity"], "fixture-session");
        assert_eq!(headers["x-sawyer-responses-session"], "fixture-session");
        let frame = server.await.unwrap();
        assert_eq!(frame["prompt_cache_key"], "fixture-session");
        assert_eq!(frame["type"], "response.create");
    }
}
