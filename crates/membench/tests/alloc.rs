//! Exact allocation measurements of Sawyer hot paths, with budgets.
//!
//! Each test runs one workload under the counting allocator and prints one
//! row. Run with `--nocapture` to read the table:
//!
//! ```sh
//! cargo test -p sawyer-membench --release -- --nocapture --test-threads=1
//! ```
//!
//! A budget is a ceiling, not a target. It fails when a change brings back a
//! cost that grows faster than the input. `bench/memory/ALLOCATIONS.md` holds
//! the numbers from before and after each fix.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{json, Value};

use sawyer_agent::{
    composition::{Completion, StartOutcome},
    native_admission::{start_native, HeldAction},
    native_configuration::{self, NativeControllerInputs, NativeModelSettings, NativeRunSettings},
    native_session::{open, SessionMode},
    AgentEvent, AgentToolResult, Session, SessionIds, ToolExecutionMode,
};
use sawyer_ai::providers::faux::{
    faux_assistant_message, faux_text, register_faux_provider, RegisterFauxProviderOptions,
};
use sawyer_ai::{
    register_api_provider, AbortSignal, Message, Modality, Model, ModelCost, StopReason,
    UserContent, UserMessage,
};
use sawyer_membench::{measure, AllocStats, CountingAlloc};
use sawyer_tools::truncate::{truncate_head, truncate_tail, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};
use sawyer_tools::ExecutionEnv;
use sawyer_tools::{native_tool::SelectedTool, AgentTool, ToolError, ToolProgressSender};
use sawyer_tools::{GrepTool, NativeEnv, ReadTool};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;

/// Hold this for a whole test. The counters cover the process, so a second
/// test that builds its fixtures at the same time would add to the counts. The
/// streamed-write tests also share the one daemon provider registration.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn report(name: &str, stats: &AllocStats) {
    println!("{}", stats.row(name));
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

fn user(text: &str) -> Message {
    Message::User(UserMessage {
        content: UserContent::Text(text.to_string()),
        timestamp: 0,
    })
}

// --- streamed tool arguments ---------------------------------------------------

/// Valid JSON arguments of exactly `bytes` bytes: a `write` call with one long
/// `content` string that holds escapes and Unicode.
fn tool_arguments(bytes: usize) -> String {
    let head = r#"{"path":"big/source.ts","content":""#;
    let tail = r#""}"#;
    let line = r#"export const row = \"café\";\n"#;
    let mut out = String::with_capacity(bytes);
    out.push_str(head);
    while out.len() + line.len() + tail.len() <= bytes {
        out.push_str(line);
    }
    while out.len() + tail.len() < bytes {
        out.push('x');
    }
    out.push_str(tail);
    assert_eq!(out.len(), bytes);
    out
}

fn sse(name: &str, data: Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

/// The Anthropic SSE body of one assistant turn that calls `write` with
/// `arguments`, sent as `chunk`-character `input_json_delta` events.
fn tool_call_sse(arguments: &str, chunk: usize) -> Vec<u8> {
    let mut body = String::new();
    body.push_str(&sse(
        "message_start",
        json!({"type":"message_start","message":{"id":"msg_1","model":"claude","usage":{"input_tokens":1}}}),
    ));
    body.push_str(&sse(
        "content_block_start",
        json!({"type":"content_block_start","index":0,
               "content_block":{"type":"tool_use","id":"toolu_1","name":"write","input":{}}}),
    ));
    let chars: Vec<char> = arguments.chars().collect();
    for piece in chars.chunks(chunk) {
        let piece: String = piece.iter().collect();
        body.push_str(&sse(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,
                   "delta":{"type":"input_json_delta","partial_json":piece}}),
        ));
    }
    body.push_str(&sse(
        "content_block_stop",
        json!({"type":"content_block_stop","index":0}),
    ));
    body.push_str(&sse(
        "message_delta",
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":1}}),
    ));
    body.push_str(&sse("message_stop", json!({"type":"message_stop"})));
    body.into_bytes()
}

fn text_sse(text: &str) -> Vec<u8> {
    let mut body = String::new();
    body.push_str(&sse(
        "message_start",
        json!({"type":"message_start","message":{"id":"msg_2","model":"claude","usage":{"input_tokens":1}}}),
    ));
    body.push_str(&sse(
        "content_block_start",
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
    ));
    body.push_str(&sse(
        "content_block_delta",
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
    ));
    body.push_str(&sse(
        "content_block_stop",
        json!({"type":"content_block_stop","index":0}),
    ));
    body.push_str(&sse(
        "message_delta",
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
    ));
    body.push_str(&sse("message_stop", json!({"type":"message_stop"})));
    body.into_bytes()
}

/// Serve one prepared SSE body per connection, in order, then stop. The bodies
/// are built before the measurement and returned on join, so this thread
/// allocates and frees almost nothing while the measurement runs.
fn serve(bodies: Vec<Vec<u8>>) -> (String, std::thread::JoinHandle<Vec<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * KIB];
        for body in &bodies {
            let (mut stream, _) = listener.accept().expect("accept");
            // Read the whole request: the head, then `content-length` bytes.
            let mut seen = Vec::new();
            let mut need: Option<usize> = None;
            loop {
                if let Some(total) = need {
                    if seen.len() >= total {
                        break;
                    }
                }
                let n = stream.read(&mut buf).expect("read");
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&buf[..n]);
                if need.is_none() {
                    if let Some(end) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&seen[..end]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        need = Some(end + 4 + length);
                    }
                }
            }
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            stream.write_all(head.as_bytes()).expect("head");
            stream.write_all(body).expect("body");
        }
        bodies
    });
    (format!("http://{addr}"), handle)
}

fn anthropic_model(base: &str) -> Model {
    Model {
        id: "claude".to_string(),
        name: "claude".to_string(),
        api: sawyer_ai::api::ANTHROPIC_MESSAGES.to_string(),
        provider: "anthropic".to_string(),
        base_url: base.to_string(),
        reasoning: false,
        thinking_level_map: None,
        input: vec![Modality::Text],
        cost: ModelCost::default(),
        context_window: 200_000,
        max_tokens: 8192,
        headers: None,
        compat: None,
    }
}

/// A `write` tool that keeps nothing. It checks the arguments it gets.
struct CheckingWrite {
    expected: Value,
}

#[async_trait]
impl AgentTool for CheckingWrite {
    fn name(&self) -> &str {
        "write"
    }
    fn description(&self) -> &str {
        "write a file"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},
               "required":["path","content"]})
    }
    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        _signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        if args == self.expected {
            Ok(AgentToolResult::text("ok"))
        } else {
            let got = args["content"].as_str().unwrap_or("");
            let want = self.expected["content"].as_str().unwrap_or("");
            let at = got.bytes().zip(want.bytes()).position(|(a, b)| a != b);
            Err(ToolError::new(format!(
                "arguments differ from the fixture: {} against {} bytes, first at {at:?}, keys {:?}",
                got.len(),
                want.len(),
                args.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>())
            )))
        }
    }
}

/// Set up the ephemeral session and provider outside the counter. Measure admission
/// through the final event and owner release, using the same inputs as the native baseline.
fn measured_run(
    model: Model,
    tools: Vec<Arc<dyn AgentTool>>,
    prompt: &str,
) -> (AllocStats, usize, String, Vec<Message>) {
    let rt = runtime();
    let cwd = std::path::Path::new(".");
    let limits = NativeRunSettings::new(10, 0).expect("valid fixture limits");
    let session = rt
        .block_on(open(cwd, cwd, SessionMode::Ephemeral, &limits))
        .expect("ephemeral fixture session");
    let (clock, delay) = native_configuration::production_timing();
    let config = native_configuration::configuration(
        NativeControllerInputs {
            provider: sawyer_ai::get_api_provider(&model.api).expect("registered fixture provider"),
            model: NativeModelSettings {
                model,
                reasoning: None,
                temperature: None,
                max_tokens: None,
                session: SessionIds::default(),
                subagent_tag: None,
            },
            system: Arc::from("sys"),
            tools: sawyer_agent::native_configuration::NativeTools::fixed(
                tools
                    .into_iter()
                    .map(|tool| {
                        SelectedTool::Native(tool)
                            .bind(ToolExecutionMode::Parallel)
                            .into()
                    })
                    .collect(),
            )
            .expect("a valid tool list"),
            tool_mode: ToolExecutionMode::Parallel,
            job_timeout: None,
            jobs: None,
            compaction: None,
            skills: None,
        },
        clock,
        delay,
    );
    let ((deltas, text, messages), stats) = measure(|| {
        rt.block_on(async {
            let message = UserMessage {
                content: UserContent::Text(prompt.into()),
                timestamp: 0,
            };
            let StartOutcome::Started {
                mut stream,
                completion,
                ..
            } = start_native(&session.composition, message, HeldAction::Refuse, config)
                .expect("admit prompt")
            else {
                panic!("prompt did not start")
            };
            let mut deltas = 0;
            let mut text = String::new();
            let mut end = None;
            while let Some(event) = stream.next().await {
                match event {
                    AgentEvent::MessageUpdate {
                        assistant_message_event,
                    } => {
                        deltas += 1;
                        if let sawyer_ai::AssistantMessageEvent::TextDelta { delta, .. } =
                            *assistant_message_event
                        {
                            text.push_str(&delta);
                        }
                    }
                    AgentEvent::AgentEnd { messages } => assert!(end.replace(messages).is_none()),
                    _ => {}
                }
            }
            assert_eq!(completion.read(), Completion::CompletedVolatile);
            (deltas, text, end.expect("AgentEnd"))
        })
    });
    (stats, deltas, text, messages)
}

/// One agent run on the daemon provider: the model streams a `write` call with
/// `bytes` of JSON arguments in 16-character deltas, the tool runs, and the
/// model ends the turn. Returns the allocation counts and the delta count.
fn streamed_write(bytes: usize) -> (AllocStats, usize) {
    let arguments = tool_arguments(bytes);
    let expected: Value = serde_json::from_str(&arguments).expect("fixture parses");
    let (base, server) = serve(vec![tool_call_sse(&arguments, 16), text_sse("Done: write")]);
    register_api_provider(Arc::new(
        sawyer_ai::providers::anthropic::AnthropicProvider::new(
            &base,
            sawyer_ai::identity::client().expect("build HTTP client"),
        ),
    ));
    let (stats, deltas, _, messages) = measured_run(
        anthropic_model(&base),
        vec![Arc::new(CheckingWrite { expected })],
        "write the file",
    );
    let bodies = server.join().expect("server");
    drop(bodies);
    // user, assistant tool call, tool result, assistant text.
    assert_eq!(messages.len(), 4, "{messages:?}");
    match &messages[2] {
        Message::ToolResult(result) => assert!(!result.is_error, "{:?}", result.content),
        other => panic!("expected a tool result, got {other:?}"),
    }
    (stats, deltas)
}

#[test]
fn streamed_tool_arguments_cost_grows_with_size_not_its_square() {
    let _serial = serial();
    let (small, small_deltas) = streamed_write(50 * KIB);
    report("stream write 50KiB/16ch (anthropic-messages)", &small);
    let (large, large_deltas) = streamed_write(200 * KIB);
    report("stream write 200KiB/16ch (anthropic-messages)", &large);
    // The fixture holds two-byte characters, so it has fewer characters than
    // bytes. One delta carries 16 characters.
    assert!(small_deltas >= 50 * KIB / 17 && large_deltas >= 200 * KIB / 17);

    // Four times the input must cost about four times the bytes. Before the
    // delta-only events the ratio was about 16.
    let ratio = large.total_bytes as f64 / small.total_bytes as f64;
    assert!(
        ratio < 6.0,
        "allocation churn grew {ratio:.1}x for 4x the input"
    );
    // Under 500 bytes of churn per delta byte. Before: about 1,000,000.
    assert!(large.total_bytes < 200 * KIB * 500, "{large:?}");
    // The peak holds a few copies of the arguments, not one per queued delta.
    assert!(large.peak_bytes < 4 * MIB, "{large:?}");
}

// --- the native Responses provider -------------------------------------------------

fn data(value: Value) -> String {
    format!("data: {value}\n\n")
}

/// The Responses SSE body of one turn that calls `write` with `arguments`,
/// sent as `chunk`-character `function_call_arguments.delta` events.
fn responses_tool_call_sse(arguments: &str, chunk: usize) -> Vec<u8> {
    let item = |arguments: &str, status: &str| {
        json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"write",
               "arguments":arguments,"status":status})
    };
    let mut body = String::new();
    body.push_str(&data(
        json!({"type":"response.created","response":{"id":"resp_1","model":"gpt"}}),
    ));
    body.push_str(&data(
        json!({"type":"response.output_item.added","output_index":0,
                               "item":item("", "in_progress")}),
    ));
    let chars: Vec<char> = arguments.chars().collect();
    for piece in chars.chunks(chunk) {
        let piece: String = piece.iter().collect();
        body.push_str(&data(
            json!({"type":"response.function_call_arguments.delta",
                                   "output_index":0,"delta":piece}),
        ));
    }
    let done = item(arguments, "completed");
    body.push_str(&data(
        json!({"type":"response.output_item.done","output_index":0,"item":done}),
    ));
    body.push_str(&data(json!({"type":"response.completed",
        "response":{"id":"resp_1","model":"gpt","status":"completed","output":[done]}})));
    body.into_bytes()
}

/// The Responses SSE body of one text answer, sent as `chunk`-character deltas.
fn responses_text_sse(text: &str, chunk: usize) -> Vec<u8> {
    let item = |text: &str| {
        json!({"type":"message","id":"msg_1","role":"assistant","status":"completed",
                                   "content":[{"type":"output_text","text":text}]})
    };
    let mut body = String::new();
    body.push_str(&data(
        json!({"type":"response.created","response":{"id":"resp_2","model":"gpt"}}),
    ));
    body.push_str(&data(
        json!({"type":"response.output_item.added","output_index":0,
        "item":{"type":"message","id":"msg_1","role":"assistant","content":[]}}),
    ));
    let chars: Vec<char> = text.chars().collect();
    for piece in chars.chunks(chunk) {
        let piece: String = piece.iter().collect();
        body.push_str(&data(
            json!({"type":"response.output_text.delta","output_index":0,
                                   "content_index":0,"delta":piece}),
        ));
    }
    body.push_str(&data(
        json!({"type":"response.output_item.done","output_index":0,"item":item(text)}),
    ));
    body.push_str(&data(json!({"type":"response.completed",
        "response":{"id":"resp_2","model":"gpt","status":"completed","output":[item(text)]}})));
    body.into_bytes()
}

fn responses_model(base: &str) -> Model {
    Model {
        id: "gpt".to_string(),
        name: "gpt".to_string(),
        api: sawyer_ai::api::OPENAI_RESPONSES.to_string(),
        provider: "openai".to_string(),
        ..anthropic_model(base)
    }
}

/// One agent run on the native Responses provider. `bodies` are the SSE bodies
/// of its requests, in order. Returns the counts, the text that the deltas
/// carried, and the final messages.
fn responses_run(
    bodies: Vec<Vec<u8>>,
    tools: Vec<Arc<dyn AgentTool>>,
) -> (AllocStats, String, Vec<Message>) {
    let (base, server) = serve(bodies);
    register_api_provider(Arc::new(
        sawyer_ai::providers::openai_responses::OpenAiResponsesProvider::new(&base)
            .expect("build responses provider"),
    ));
    let (stats, _, streamed, messages) = measured_run(responses_model(&base), tools, "go");
    drop(server.join().expect("server"));
    (stats, streamed, messages)
}

fn responses_write(bytes: usize) -> AllocStats {
    let arguments = tool_arguments(bytes);
    let expected: Value = serde_json::from_str(&arguments).expect("fixture parses");
    let (stats, _, messages) = responses_run(
        vec![
            responses_tool_call_sse(&arguments, 16),
            responses_text_sse("Done: write", 16),
        ],
        vec![Arc::new(CheckingWrite { expected }) as Arc<dyn AgentTool>],
    );
    assert_eq!(messages.len(), 4, "{messages:?}");
    match &messages[2] {
        Message::ToolResult(result) => assert!(!result.is_error, "{:?}", result.content),
        other => panic!("expected a tool result, got {other:?}"),
    }
    stats
}

#[test]
fn responses_tool_arguments_cost_grows_with_size_not_its_square() {
    let _serial = serial();
    let small = responses_write(50 * KIB);
    report("stream write 50KiB/16ch (responses)", &small);
    let large = responses_write(200 * KIB);
    report("stream write 200KiB/16ch (responses)", &large);
    let ratio = large.total_bytes as f64 / small.total_bytes as f64;
    assert!(
        ratio < 6.0,
        "allocation churn grew {ratio:.1}x for 4x the input"
    );
    assert!(large.total_bytes < 200 * KIB * 500, "{large:?}");
}

fn responses_text(chars: usize) -> AllocStats {
    let text = "The quick brown fox, café. ".repeat(chars / 27 + 1);
    let text: String = text.chars().take(chars).collect();
    let (stats, streamed, messages) = responses_run(vec![responses_text_sse(&text, 24)], vec![]);
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(streamed, text, "the deltas must rebuild the exact answer");
    stats
}

#[test]
fn responses_text_cost_is_recorded() {
    let _serial = serial();
    let small = responses_text(15_000);
    report("stream text 15k chars (responses)", &small);
    let large = responses_text(60_000);
    report("stream text 60k chars (responses)", &large);
    // KNOWN GAP: each text delta projects all the visible text again, so the
    // churn still grows with the square of the answer. The ceiling is the cost
    // today. An incremental projection brings the ratio to about 4.
    let ratio = large.total_bytes as f64 / small.total_bytes as f64;
    assert!(
        ratio < 13.0,
        "allocation churn grew {ratio:.1}x for 4x the input"
    );
}

// --- streamed text through the Sawyer controller ----------------------------------------

fn streamed_text(chars: usize) -> AllocStats {
    let handle = register_faux_provider(RegisterFauxProviderOptions {
        // 6 characters per delta.
        token_size: Some((2, 2)),
        ..Default::default()
    });
    let text = "The quick brown fox. ".repeat(chars / 21 + 1);
    let text: String = text.chars().take(chars).collect();
    handle.set_responses(vec![faux_assistant_message(
        vec![faux_text(text.clone())],
        StopReason::Stop,
    )
    .into()]);
    let (stats, _, streamed, _) = measured_run(handle.get_model().clone(), vec![], "answer");
    handle.unregister();
    assert_eq!(streamed, text, "the deltas must rebuild the exact answer");
    stats
}

#[test]
fn streamed_text_cost_grows_with_size_not_its_square() {
    let _serial = serial();
    let small = streamed_text(15_000);
    report("stream text 15k chars (Sawyer controller)", &small);
    let large = streamed_text(60_000);
    report("stream text 60k chars (Sawyer controller)", &large);
    let ratio = large.total_bytes as f64 / small.total_bytes as f64;
    assert!(
        ratio < 6.0,
        "allocation churn grew {ratio:.1}x for 4x the input"
    );
    assert!(large.peak_bytes < MIB, "{large:?}");
}

// --- truncation ------------------------------------------------------------------

#[test]
fn truncation_allocates_once_for_the_kept_text() {
    let _serial = serial();
    // 2000 lines of 600 bytes: under the line cap, 24 times the byte cap.
    let line = "x".repeat(599);
    let content = vec![line; DEFAULT_MAX_LINES].join("\n");
    let (head, stats) = measure(|| truncate_head(&content, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES));
    report("truncate_head 1.2MB -> 50KiB", &stats);
    assert!(head.truncated && head.text.len() <= DEFAULT_MAX_BYTES);
    assert_eq!(head.output_lines, 85);
    assert!(stats.total_bytes < 4 * DEFAULT_MAX_BYTES, "{stats:?}");

    let (tail, stats) = measure(|| truncate_tail(&content, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES));
    report("truncate_tail 1.2MB -> 50KiB", &stats);
    assert!(tail.truncated && tail.text.len() <= DEFAULT_MAX_BYTES);
    assert_eq!(tail.output_lines, 85);
    assert!(stats.total_bytes < 4 * DEFAULT_MAX_BYTES, "{stats:?}");
}

// --- read ------------------------------------------------------------------------

#[test]
fn read_of_a_late_range_peaks_below_one_mib() {
    let _serial = serial();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("large.txt");
    let mut text = String::new();
    for i in 0..200_000 {
        text.push_str(&format!(
            "{i:06} the quick brown fox jumps over the lazy dog\n"
        ));
    }
    std::fs::write(&path, &text).expect("write");
    let file_bytes = text.len();
    drop(text);
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let tool = ReadTool::new(env);
    let rt = runtime();
    let (result, stats) = measure(|| {
        rt.block_on(tool.execute(
            "call",
            json!({"path": "large.txt", "offset": 150_001, "limit": 50}),
            None,
            None,
        ))
    });
    report("read 50 lines at line 150001 of 10MB", &stats);
    let result = result.expect("read");
    let shown = match &result.content[0] {
        sawyer_ai::InputContent::Text(t) => t.text.clone(),
        other => panic!("expected text, got {other:?}"),
    };
    assert!(shown.starts_with("150000 the quick"), "{}", &shown[..40]);
    assert!(
        shown.ends_with("[49951 more lines in file. Use offset=150051 to continue.]"),
        "{}",
        &shown[shown.len() - 90..]
    );
    assert!(file_bytes > 9 * MIB);
    assert!(stats.peak_bytes < MIB, "{stats:?}");
}

// --- grep ------------------------------------------------------------------------

/// `grep` reads only the head of a binary file. The churn of the whole call
/// stays far under the size of the file, so no code read the file whole.
#[test]
fn grep_does_not_read_a_binary_file_whole() {
    let _serial = serial();
    let dir = tempfile::tempdir().expect("tempdir");
    // The shape of a wasm module: a NUL in its head, then many MiB that hold
    // the pattern bytes.
    let file_bytes = 8 * MIB;
    let mut blob = b"\0asm\x01\0\0\0\n".to_vec();
    while blob.len() < file_bytes {
        blob.extend_from_slice(b"needle in a binary file\n");
    }
    std::fs::write(dir.path().join("module.wasm"), &blob).expect("write");
    drop(blob);
    std::fs::write(dir.path().join("note.txt"), "needle in text\n").expect("write");
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let tool = GrepTool::new(env);
    let rt = runtime();
    let (result, stats) =
        measure(|| rt.block_on(tool.execute("call", json!({"pattern": "needle"}), None, None)));
    report("grep over an 8MiB binary file", &stats);
    let result = result.expect("grep");
    let shown = match &result.content[0] {
        sawyer_ai::InputContent::Text(t) => t.text.clone(),
        other => panic!("expected text, got {other:?}"),
    };
    assert_eq!(shown, "note.txt:1:needle in text");
    assert!(stats.total_bytes < MIB, "{stats:?}");
}

// --- session -----------------------------------------------------------------------

#[test]
fn an_open_session_holds_each_entry_once() {
    let _serial = serial();
    let dir = tempfile::tempdir().expect("tempdir");
    let env: Arc<dyn sawyer_tools::env::LegacySessionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let path = dir.path().join("session.jsonl");
    let rt = runtime();
    let payload = 2_000usize * 4 * KIB;
    rt.block_on(async {
        let mut session = Session::create(env.clone(), path.clone(), "/tmp", "id", None)
            .await
            .expect("create");
        let body = "m".repeat(4 * KIB);
        for _ in 0..2_000 {
            session.append_message(user(&body)).await.expect("append");
        }
    });
    let (session, stats) = measure(|| rt.block_on(Session::open(env.clone(), path.clone())));
    report("session open 2000 x 4KiB", &stats);
    let session = session.expect("open");
    assert_eq!(session.entries().len(), 2_000);
    // One copy of the payload, plus ids, timestamps, and the index.
    assert!(
        stats.retained_bytes < payload + payload / 4,
        "retained {} for {payload} bytes of messages",
        stats.retained_bytes
    );
}

// --- permanent assets ------------------------------------------------------------------

/// What syntax highlighting holds for the life of the process. Loading the
/// set is cheap. The first use of each language compiles its patterns, and
/// that result stays. The CLI asks for the set only for a finished code block
/// with a language.
#[test]
fn syntax_assets_cost_is_recorded() {
    let _serial = serial();
    let (set, stats) = measure(syntect::parsing::SyntaxSet::load_defaults_newlines);
    report("syntect default syntaxes (load)", &stats);
    assert!(!set.syntaxes().is_empty());
    let rust = set.find_syntax_by_token("rust").expect("rust syntax");
    let theme = syntect::highlighting::Theme::default();
    let (_, stats) = measure(|| {
        let mut lines = syntect::easy::HighlightLines::new(rust, &theme);
        let _ = lines.highlight_line("fn main() { let x = 1; }\n", &set);
    });
    report("syntect first rust highlight", &stats);
}
