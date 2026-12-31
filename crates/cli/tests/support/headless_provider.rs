//! Small loopback server for real CLI request fixtures, never a live provider.
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

/// Check the conversation key separately from the fixed request fields.
#[allow(dead_code)]
pub fn take_cache_key(body: &mut Value) -> String {
    let key = body
        .as_object_mut()
        .expect("request object")
        .remove("prompt_cache_key")
        .expect("prompt cache key");
    let Value::String(key) = key else {
        panic!("expected a string cache key");
    };
    assert!(!key.is_empty());
    key
}

#[derive(Debug)]
pub struct Request {
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}
pub struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    pub requests: Arc<Mutex<Vec<Request>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Server {
    pub fn new(wire: &'static str, complete: bool) -> Self {
        Self::with_completion(wire, move |_| complete)
    }

    /// Choose whether the response has a final event for each model POST.
    /// The ordinal starts at one and excludes model discovery.
    pub fn with_completion(
        wire: &'static str,
        complete: impl Fn(usize) -> bool + Send + 'static,
    ) -> Self {
        Self::with_model(wire, "fixture", complete)
    }

    pub fn with_model(
        wire: &'static str,
        model: &'static str,
        complete: impl Fn(usize) -> bool + Send + 'static,
    ) -> Self {
        Self::with_reply(wire, model, move |round| Some(complete(round)))
    }

    // None closes this request without writing a response (e.g. a killed client).
    pub fn with_reply(
        wire: &'static str,
        model: &'static str,
        reply: impl Fn(usize) -> Option<bool> + Send + 'static,
    ) -> Self {
        Self::with_sse(wire, model, move |round| {
            reply(round).map(|complete| response(wire, complete))
        })
    }

    pub fn with_sse(
        wire: &'static str,
        model: &'static str,
        reply: impl Fn(usize) -> Option<String> + Send + 'static,
    ) -> Self {
        Self::with_request_sse(wire, model, move |round, _| reply(round))
    }

    pub fn with_request_sse(
        wire: &'static str,
        model: &'static str,
        reply: impl Fn(usize, &Value) -> Option<String> + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback provider");
        let address = listener.local_addr().expect("provider socket address");
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = requests.clone();
        let thread = std::thread::spawn(move || {
            for socket in listener.incoming() {
                if stopping.load(Ordering::SeqCst) {
                    break;
                }
                let mut socket = socket.expect("accept provider request");
                socket
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .expect("set request timeout");
                socket
                    .set_write_timeout(Some(Duration::from_secs(10)))
                    .expect("set response timeout");
                let request = read(&mut socket);
                let (content, body) = match request.path.as_str() {
                    "/agent/model-catalog" => {
                        let mut compat =
                            json!({"sendSessionIdHeader":true,"sendSessionAffinityHeaders":true});
                        let reasoning = wire == "openai-responses" && model == "gpt-5.5";
                        if wire == "openai-responses" {
                            compat["supportsReasoningEffort"] = json!(reasoning);
                        }
                        ("application/json", json!({"version":1,"models":[{
                            "id":model,"name":model,"api":wire,"provider":"openai","baseUrl":"http://unreachable.invalid",
                            "reasoning":reasoning,"input":["text"],"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},
                            "contextWindow":100000,"maxTokens":512,"compat":compat
                        }]}).to_string())
                    }
                    "/v1/messages" | "/v1/chat/completions" | "/v1/responses" => {
                        let (ordinal, req_body) = {
                            let mut requests = captured.lock().expect("lock captured requests");
                            let req_body = request.body.clone();
                            requests.push(request);
                            (requests.len(), req_body)
                        };
                        let Some(body) = reply(ordinal, &req_body) else {
                            continue;
                        };
                        ("text/event-stream", body)
                    }
                    path => panic!("unexpected fixture route {path}"),
                };
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).expect("write provider response");
            }
        });
        Self {
            address,
            stop,
            requests,
            thread: Some(thread),
        }
    }
    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        if let Some(thread) = self.thread.take() {
            let result = thread.join();
            if !std::thread::panicking() {
                result.expect("fake provider thread");
            }
        }
    }
}

pub(crate) fn read(socket: &mut TcpStream) -> Request {
    // Windows accepts sockets in the listener's nonblocking mode.
    socket.set_nonblocking(false).expect("blocking HTTP reader");
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    let end = loop {
        let n = socket.read(&mut chunk).expect("read request headers");
        assert_ne!(n, 0, "headers incomplete");
        bytes.extend_from_slice(&chunk[..n]);
        assert!(
            bytes.len() < 1024 * 1024,
            "fixture request exceeded its expected size"
        );
        if let Some(i) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let header = std::str::from_utf8(&bytes[..end]).expect("UTF-8 request headers");
    let path = header
        .lines()
        .next()
        .expect("request line")
        .split_whitespace()
        .nth(1)
        .expect("request target")
        .to_owned();
    let headers: Vec<_> = header
        .lines()
        .skip(1)
        .filter_map(|s| s.split_once(':'))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let len = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .map(|(_, v)| v.parse::<usize>().expect("integer content length"))
        .unwrap_or(0);
    assert!(len < 1024 * 1024, "fixture request body too large");
    while bytes.len() < end + len {
        let n = socket.read(&mut chunk).expect("read request body");
        assert_ne!(n, 0, "body incomplete");
        bytes.extend_from_slice(&chunk[..n]);
    }
    let body = if len == 0 {
        Value::Null
    } else {
        serde_json::from_slice(&bytes[end..end + len]).expect("JSON request body")
    };
    Request {
        path,
        headers,
        body,
    }
}

pub fn response(wire: &str, complete: bool) -> String {
    let mut rows = match wire {
        "anthropic-messages" => vec![
            json!({"type":"message_start","message":{"id":"fixture","model":"fixture","usage":{"input_tokens":1,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"visible partial"}}),
        ],
        "openai-completions" => vec![
            json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","content":"visible partial"},"finish_reason":null}]}),
        ],
        "openai-responses" => vec![
            json!({"type":"response.created","response":{"id":"fixture","model":"fixture"}}),
            json!({"type":"response.output_item.added","output_index":0,"item":{"id":"message-fixture","type":"message","role":"assistant","content":[]}}),
            json!({"type":"response.content_part.added","output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}),
            json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"visible partial"}),
        ],
        _ => panic!("unknown fixture wire"),
    };
    if complete {
        match wire {
            "anthropic-messages" => rows.extend([
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
                json!({"type":"message_stop"}),
            ]),
            "openai-completions" => rows.push(json!({"id":"fixture","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})),
            "openai-responses" => {
                let item=json!({"id":"message-fixture","type":"message","role":"assistant","content":[{"type":"output_text","text":"visible partial","annotations":[]}]});
                rows.push(json!({"type":"response.output_item.done","output_index":0,"item":item}));
                rows.push(json!({"type":"response.completed","response":{"id":"fixture","status":"completed","model":"fixture","output":[item],"usage":{"input_tokens":1,"output_tokens":2}}}));
            }
            _=>unreachable!(),
        }
    }
    let mut result = rows
        .into_iter()
        .map(|v| format!("data: {v}\n\n"))
        .collect::<String>();
    if complete && wire == "openai-completions" {
        result.push_str("data: [DONE]\n\n");
    }
    result
}

/// A code mode script that catches each error of `tools.read` and calls the
/// tool again. Only the abort of the run ends it.
#[allow(dead_code)]
pub const RETRY_READ: &str =
    r#"while (true) { try { await tools.read({ path: "a.txt" }) } catch (e) {} }"#;

/// The stream of an OpenAI completions response in which the model makes one
/// tool call.
#[allow(dead_code)]
pub fn tool_call_sse(id: &str, name: &str, arguments: Value) -> String {
    let arguments = arguments.to_string();
    let call =
        json!({"index":0,"id":id,"type":"function","function":{"name":name,"arguments":arguments}});
    let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}
