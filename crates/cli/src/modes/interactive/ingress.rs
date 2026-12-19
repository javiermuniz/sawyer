//! Opt-in host-to-Sawyer realtime message ingress for interactive mode.
//!
//! When `SAWYER_MESSAGE_INGRESS_URL` is set, interactive Sawyer subscribes to
//! peer agent messages over a local HTTP SSE stream or a Unix domain socket.
//! Messages enter the interactive event loop directly without touching the
//! human editor or sub-agent focus. Delivery receipts (`accepted` or `failed`)
//! are sent back to the host.

use std::time::Duration;

use futures::StreamExt;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

/// Environment variable naming the host message ingress endpoint.
///
/// Accepts `http://...`, `https://...` (SSE stream), or on Unix `unix://...`
/// and absolute socket paths (`/path/to.sock`) for newline-delimited JSON.
pub const ENV_MESSAGE_INGRESS_URL: &str = "SAWYER_MESSAGE_INGRESS_URL";

/// Optional HTTP endpoint for delivery receipts. Defaults to `SAWYER_MESSAGE_INGRESS_URL`.
pub const ENV_MESSAGE_ACK_URL: &str = "SAWYER_MESSAGE_ACK_URL";

/// Maximum size of one buffered SSE event or socket line (256 KiB).
const MAX_FRAME_BYTES: usize = 256 * 1024;

/// One realtime agent message or failure notice pushed by the embedding host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostMessage {
    /// Host-assigned message identifier (accepts string or integer on the wire).
    #[serde(deserialize_with = "deserialize_id")]
    pub id: String,
    /// Sender agent name (for example `feat/api-claude`). Empty on failure notices.
    #[serde(default)]
    pub from: String,
    /// Optional parent message id for threaded replies (`re #<id>`).
    #[serde(default, deserialize_with = "deserialize_opt_id")]
    pub reply_to: Option<String>,
    /// Optional target agent or group (for example `#project` or failed target).
    #[serde(default)]
    pub target: Option<String>,
    /// Optional cross-machine origin label (for example `Ana · macbook`).
    #[serde(default)]
    pub remote: Option<String>,
    /// Message body text.
    pub text: String,
    /// True when this message reports a delivery failure.
    #[serde(default)]
    pub failed: bool,
    /// True when the host requests steering at the next tool boundary.
    #[serde(default)]
    pub steer: bool,
}

impl HostMessage {
    /// Format this message into the compact one-line header format passed to the model.
    pub fn format_wire_line(&self) -> String {
        if self.failed {
            let target = self
                .target
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown");
            return format!("[msg #{} failed -> {target}] {}", self.id, self.text);
        }
        let mut header = format!("msg #{} from {}", self.id, self.from);
        if let Some(remote) = self
            .remote
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            header.push_str(&format!(" ({remote})"));
        }
        if let Some(target) = self
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            header.push_str(&format!(" -> {target}"));
        }
        if let Some(reply_to) = self
            .reply_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            header.push_str(&format!(" re #{reply_to}"));
        }
        format!("[{header}] {}", self.text)
    }

    /// Return a short label identifying the sender or failed target for the dock queue indicator.
    pub fn queue_label(&self) -> String {
        if self.failed {
            let target = self
                .target
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown");
            format!("failed -> {target}")
        } else if !self.from.trim().is_empty() {
            self.from.trim().to_string()
        } else {
            format!("#{}", self.id)
        }
    }
}

/// Join one or more queued host messages into a single user message for the model.
pub fn coalesce_messages(messages: &[HostMessage]) -> String {
    messages
        .iter()
        .map(HostMessage::format_wire_line)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Parse one compact `[msg #...]` line (with optional multiline body) into a [`HostMessage`].
///
/// Returns `None` for ordinary user prompts so they keep standard `Item::User` rendering.
pub fn parse_agent_message(raw: &str) -> Option<HostMessage> {
    let rest = raw.strip_prefix("[msg #")?;
    let first_line_end = rest.find('\n').unwrap_or(rest.len());
    let close = rest[..first_line_end].find(']')?;
    let header = rest[..close].trim();
    let after_close = &rest[close + 1..];
    let body = after_close
        .strip_prefix(' ')
        .or_else(|| after_close.strip_prefix('\n'))
        .unwrap_or(after_close);

    let (id, meta) = header.split_once(char::is_whitespace)?;
    if id.is_empty() {
        return None;
    }
    let meta = meta.trim();

    if let Some(failed_rest) = meta.strip_prefix("failed") {
        let arrow_rest = failed_rest.trim_start().strip_prefix("->")?.trim();
        if arrow_rest.is_empty() {
            return None;
        }
        return Some(HostMessage {
            id: id.to_string(),
            from: String::new(),
            reply_to: None,
            target: Some(arrow_rest.to_string()),
            remote: None,
            text: body.to_string(),
            failed: true,
            steer: false,
        });
    }

    let mut s = meta.strip_prefix("from ")?.trim();
    if s.is_empty() {
        return None;
    }

    let mut reply_to = None;
    if let Some(pos) = s.rfind(" re #") {
        let candidate = s[pos + 5..].trim();
        if !candidate.is_empty() && !candidate.contains(char::is_whitespace) {
            reply_to = Some(candidate.to_string());
            s = s[..pos].trim_end();
        }
    }

    let mut target = None;
    if let Some(pos) = s.rfind(" -> ") {
        let candidate = s[pos + 4..].trim();
        if !candidate.is_empty() {
            target = Some(candidate.to_string());
            s = s[..pos].trim_end();
        }
    }

    let mut remote = None;
    if s.ends_with(')') {
        if let Some(pos) = s.rfind(" (") {
            let inside = s[pos + 2..s.len() - 1].trim();
            if !inside.is_empty() {
                remote = Some(inside.to_string());
                s = s[..pos].trim_end();
            }
        }
    }

    let from = s.trim();
    if from.is_empty() {
        return None;
    }

    Some(HostMessage {
        id: id.to_string(),
        from: from.to_string(),
        reply_to,
        target,
        remote,
        text: body.to_string(),
        failed: false,
        steer: false,
    })
}

/// Parse one or more coalesced `[msg #...]` blocks from a stored or pasted user prompt.
///
/// Splits at `\n\n[msg #` only when the following segment also has a valid header, so
/// blank lines inside a multiline message body remain intact.
pub fn parse_agent_messages(raw: &str) -> Option<Vec<HostMessage>> {
    if !raw.starts_with("[msg #") {
        return None;
    }
    let mut split_points = vec![0usize];
    let mut search_from = 0usize;
    while let Some(rel) = raw[search_from..].find("\n\n[msg #") {
        let next_start = search_from + rel + 2;
        if parse_agent_message(&raw[next_start..]).is_some() {
            split_points.push(next_start);
        }
        search_from = next_start + 1;
    }

    let mut out = Vec::with_capacity(split_points.len());
    for (idx, &start) in split_points.iter().enumerate() {
        let end = split_points
            .get(idx + 1)
            .map(|&next| next.saturating_sub(2))
            .unwrap_or(raw.len());
        out.push(parse_agent_message(&raw[start..end])?);
    }
    Some(out)
}

/// Delivery receipt status reported back to the embedding host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStatus {
    Accepted,
    Failed,
}

/// Delivery receipt sent back to the host for one incoming message id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngressReceipt {
    pub id: String,
    pub status: ReceiptStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl IngressReceipt {
    pub fn accepted(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            status: ReceiptStatus::Accepted,
            reason: None,
        }
    }

    pub fn failed(id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            status: ReceiptStatus::Failed,
            reason: Some(reason.into()),
        }
    }
}

/// Configured transport for host-to-Sawyer realtime message ingress.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IngressConfig {
    HttpSse {
        url: String,
        ack_url: String,
        token: Option<String>,
    },
    #[cfg(unix)]
    UnixSocket { path: std::path::PathBuf },
}

impl IngressConfig {
    /// Resolve ingress settings from environment variables.
    ///
    /// Returns `None` when `SAWYER_MESSAGE_INGRESS_URL` is unset or empty.
    pub fn from_env() -> Option<Self> {
        let url = std::env::var(ENV_MESSAGE_INGRESS_URL).ok()?;
        let ack_url = std::env::var(ENV_MESSAGE_ACK_URL).ok();
        let token = crate::headless_mcp::launch_token();
        Self::parse(&url, ack_url.as_deref(), token)
    }

    /// Parse explicit endpoint values into a transport configuration.
    pub fn parse(url: &str, ack_url: Option<&str>, token: Option<String>) -> Option<Self> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            let resolved_ack = ack_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(trimmed)
                .to_string();
            return Some(Self::HttpSse {
                url: trimmed.to_string(),
                ack_url: resolved_ack,
                token,
            });
        }
        #[cfg(unix)]
        if let Some(path) = trimmed.strip_prefix("unix://") {
            let path = path.trim();
            if !path.is_empty() {
                return Some(Self::UnixSocket {
                    path: std::path::PathBuf::from(path),
                });
            }
        }
        #[cfg(unix)]
        if trimmed.starts_with('/') {
            return Some(Self::UnixSocket {
                path: std::path::PathBuf::from(trimmed),
            });
        }
        None
    }
}

/// Active background ingress connection and receipt channel.
pub struct IngressHandle {
    receipt_tx: Option<mpsc::UnboundedSender<IngressReceipt>>,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl IngressHandle {
    /// Start the background ingress subscriber and receipt writer for `config`.
    pub fn start(config: IngressConfig, on_message: mpsc::UnboundedSender<HostMessage>) -> Self {
        let (receipt_tx, receipt_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut tasks = Vec::new();

        match config {
            IngressConfig::HttpSse {
                url,
                ack_url,
                token,
            } => {
                let reader_token = token.clone();
                let reader_shutdown = shutdown_rx.clone();
                tasks.push(tokio::spawn(run_sse_reader(
                    url,
                    reader_token,
                    on_message,
                    reader_shutdown,
                )));
                tasks.push(tokio::spawn(run_http_receipt_writer(
                    ack_url, token, receipt_rx,
                )));
            }
            #[cfg(unix)]
            IngressConfig::UnixSocket { path } => {
                tasks.push(tokio::spawn(run_unix_socket_bridge(
                    path,
                    on_message,
                    receipt_rx,
                    shutdown_rx,
                )));
            }
        }

        Self {
            receipt_tx: Some(receipt_tx),
            shutdown_tx,
            tasks,
        }
    }

    /// Acknowledge ingestion of message `id` to the host.
    pub fn ack(&self, id: impl Into<String>) {
        if let Some(tx) = &self.receipt_tx {
            let _ = tx.send(IngressReceipt::accepted(id));
        }
    }

    /// Report ingestion failure for message `id` back to the host.
    pub fn fail(&self, id: impl Into<String>, reason: impl Into<String>) {
        if let Some(tx) = &self.receipt_tx {
            let _ = tx.send(IngressReceipt::failed(id, reason));
        }
    }

    /// Signal shutdown and wait up to `timeout` for queued receipts to flush.
    pub async fn finish(mut self, timeout: Duration) {
        let _ = self.shutdown_tx.send(true);
        // Drop the sender so receipt writers drain pending items and exit.
        self.receipt_tx.take();
        let tasks = std::mem::take(&mut self.tasks);
        let _ = tokio::time::timeout(timeout, async {
            for handle in tasks {
                let _ = handle.await;
            }
        })
        .await;
    }
}

/// Incremental parser for Server-Sent Events (`text/event-stream`).
#[derive(Default)]
struct SseParser {
    buf: String,
    data_lines: Vec<String>,
}

impl SseParser {
    /// Feed a UTF-8 text chunk and return every complete event payload.
    fn push(&mut self, chunk: &str) -> Vec<String> {
        let mut events = Vec::new();
        self.buf.push_str(chunk);
        if self.buf.len() > MAX_FRAME_BYTES {
            self.buf.clear();
            self.data_lines.clear();
            return events;
        }
        while let Some(nl) = self.buf.find('\n') {
            let mut line = self.buf[..nl].to_string();
            self.buf.drain(..=nl);
            if line.ends_with('\r') {
                line.pop();
            }
            if line.is_empty() {
                if !self.data_lines.is_empty() {
                    events.push(self.data_lines.join("\n"));
                    self.data_lines.clear();
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("data:") {
                let value = rest.strip_prefix(' ').unwrap_or(rest);
                self.data_lines.push(value.to_string());
            }
        }
        events
    }
}

async fn run_sse_reader(
    url: String,
    token: Option<String>,
    on_message: mpsc::UnboundedSender<HostMessage>,
    mut shutdown: watch::Receiver<bool>,
) {
    let Ok(client) = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };

    let mut backoff = Duration::from_millis(100);
    loop {
        if *shutdown.borrow() || on_message.is_closed() {
            return;
        }
        let mut req = client.get(&url).header("accept", "text/event-stream");
        if let Some(tok) = &token {
            req = req.bearer_auth(tok);
        }
        let response = tokio::select! {
            _ = shutdown.changed() => return,
            res = req.send() => res,
        };
        if let Ok(resp) = response {
            if resp.status().is_success() {
                backoff = Duration::from_millis(100);
                let mut stream = resp.bytes_stream();
                let mut parser = SseParser::default();
                loop {
                    let next = tokio::select! {
                        _ = shutdown.changed() => return,
                        chunk = stream.next() => chunk,
                    };
                    match next {
                        Some(Ok(bytes)) => {
                            let text = String::from_utf8_lossy(&bytes);
                            for payload in parser.push(&text) {
                                if let Ok(msg) = serde_json::from_str::<HostMessage>(&payload) {
                                    if on_message.send(msg).is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                        Some(Err(_)) | None => break,
                    }
                }
            }
        }
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(Duration::from_secs(2));
    }
}

async fn run_http_receipt_writer(
    ack_url: String,
    token: Option<String>,
    mut receipt_rx: mpsc::UnboundedReceiver<IngressReceipt>,
) {
    let Ok(client) = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(1))
        .timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };

    while let Some(receipt) = receipt_rx.recv().await {
        let mut req = client.post(&ack_url).json(&receipt);
        if let Some(tok) = &token {
            req = req.bearer_auth(tok);
        }
        let _ = req.send().await;
    }
}

#[cfg(unix)]
async fn run_unix_socket_bridge(
    path: std::path::PathBuf,
    on_message: mpsc::UnboundedSender<HostMessage>,
    mut receipt_rx: mpsc::UnboundedReceiver<IngressReceipt>,
    mut shutdown: watch::Receiver<bool>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let mut backoff = Duration::from_millis(100);
    loop {
        if *shutdown.borrow() {
            return;
        }
        let connect = tokio::select! {
            _ = shutdown.changed() => return,
            res = UnixStream::connect(&path) => res,
        };
        let Ok(stream) = connect else {
            tokio::select! {
                _ = shutdown.changed() => return,
                _ = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(Duration::from_secs(2));
            continue;
        };
        backoff = Duration::from_millis(100);

        let (read_half, mut write_half) = stream.into_split();
        let mut lines = BufReader::new(read_half).lines();

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    // Drain any final failure receipts queued during exit.
                    while let Some(receipt) = receipt_rx.recv().await {
                        if write_ndjson_receipt(&mut write_half, &receipt).await.is_err() {
                            break;
                        }
                    }
                    let _ = write_half.shutdown().await;
                    return;
                }
                maybe_receipt = receipt_rx.recv() => {
                    match maybe_receipt {
                        Some(receipt) => {
                            if write_ndjson_receipt(&mut write_half, &receipt).await.is_err() {
                                break;
                            }
                        }
                        None => {
                            let _ = write_half.shutdown().await;
                            return;
                        }
                    }
                }
                line_res = lines.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() || trimmed.len() > MAX_FRAME_BYTES {
                                continue;
                            }
                            if let Ok(msg) = serde_json::from_str::<HostMessage>(trimmed) {
                                if on_message.send(msg).is_err() {
                                    return;
                                }
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
async fn write_ndjson_receipt<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    receipt: &IngressReceipt,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut line = serde_json::to_string(receipt)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await
}

fn deserialize_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum IdValue {
        Str(String),
        Uint(u64),
        Int(i64),
    }
    match IdValue::deserialize(deserializer)? {
        IdValue::Str(s) => Ok(s),
        IdValue::Uint(n) => Ok(n.to_string()),
        IdValue::Int(n) => Ok(n.to_string()),
    }
}

fn deserialize_opt_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OptIdValue {
        Str(String),
        Uint(u64),
        Int(i64),
    }
    Option::<OptIdValue>::deserialize(deserializer).map(|opt| {
        opt.map(|v| match v {
            OptIdValue::Str(s) => s,
            OptIdValue::Uint(n) => n.to_string(),
            OptIdValue::Int(n) => n.to_string(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_message_formats_and_parses_all_wire_shapes() {
        let cases = vec![
            (
                HostMessage {
                    id: "14".into(),
                    from: "feat/api-claude".into(),
                    reply_to: None,
                    target: None,
                    remote: None,
                    text: "Renamed ExportRow to CsvRow in core/src/export.rs.".into(),
                    failed: false,
                    steer: false,
                },
                "[msg #14 from feat/api-claude] Renamed ExportRow to CsvRow in core/src/export.rs.",
            ),
            (
                HostMessage {
                    id: "15".into(),
                    from: "feat/api-claude".into(),
                    reply_to: Some("14".into()),
                    target: None,
                    remote: None,
                    text: "Updated all call sites and tests pass.".into(),
                    failed: false,
                    steer: false,
                },
                "[msg #15 from feat/api-claude re #14] Updated all call sites and tests pass.",
            ),
            (
                HostMessage {
                    id: "16".into(),
                    from: "feat/api-claude".into(),
                    reply_to: None,
                    target: Some("#project".into()),
                    remote: None,
                    text: "Rebasing main onto feat/api now.".into(),
                    failed: false,
                    steer: false,
                },
                "[msg #16 from feat/api-claude -> #project] Rebasing main onto feat/api now.",
            ),
            (
                HostMessage {
                    id: "17".into(),
                    from: "ana/fix-dates-codex".into(),
                    reply_to: None,
                    target: None,
                    remote: Some("Ana · macbook".into()),
                    text: "Does csv.rs still parse UTC offsets?".into(),
                    failed: false,
                    steer: false,
                },
                "[msg #17 from ana/fix-dates-codex (Ana · macbook)] Does csv.rs still parse UTC offsets?",
            ),
            (
                HostMessage {
                    id: "18".into(),
                    from: String::new(),
                    reply_to: None,
                    target: Some("feat/old-codex".into()),
                    remote: None,
                    text: "unreachable (session exited)".into(),
                    failed: true,
                    steer: false,
                },
                "[msg #18 failed -> feat/old-codex] unreachable (session exited)",
            ),
        ];

        for (msg, expected) in cases {
            let formatted = msg.format_wire_line();
            assert_eq!(formatted, expected);
            let parsed = parse_agent_message(&formatted).expect("round-trip parse");
            assert_eq!(parsed, msg);
        }
    }

    #[test]
    fn parse_agent_message_ignores_ordinary_prompts() {
        assert!(parse_agent_message("please fix tests").is_none());
        assert!(parse_agent_message("[msg #14]").is_none());
        assert!(parse_agent_message("[msg #14 from ] empty sender").is_none());
        assert!(parse_agent_message("[msg #14 failed] missing arrow").is_none());
    }

    #[test]
    fn parse_agent_messages_splits_coalesced_blocks_without_breaking_multiline_bodies() {
        let single_multiline =
            "[msg #14 from feat/api-claude] First paragraph.\n\nSecond paragraph.";
        let parsed = parse_agent_messages(single_multiline).expect("single multiline");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].text, "First paragraph.\n\nSecond paragraph.");

        let coalesced =
            "[msg #14 from feat/api-claude] First.\n\n[msg #15 from feat/db-codex] Second.";
        let parsed = parse_agent_messages(coalesced).expect("coalesced pair");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "14");
        assert_eq!(parsed[0].text, "First.");
        assert_eq!(parsed[1].id, "15");
        assert_eq!(parsed[1].text, "Second.");
    }

    #[test]
    fn host_message_deserializes_numeric_and_string_ids() {
        let numeric: HostMessage = serde_json::from_str(
            r#"{"id": 14, "from": "feat/api", "reply_to": 12, "text": "done", "steer": true}"#,
        )
        .expect("numeric ids");
        assert_eq!(numeric.id, "14");
        assert_eq!(numeric.reply_to.as_deref(), Some("12"));
        assert!(numeric.steer);

        let string_id: HostMessage = serde_json::from_str(
            r#"{"id": "18", "target": "feat/old", "text": "unreachable", "failed": true}"#,
        )
        .expect("string id");
        assert_eq!(string_id.id, "18");
        assert!(string_id.failed);
    }

    #[test]
    fn sse_parser_handles_chunked_multiline_events_and_comments() {
        let mut parser = SseParser::default();
        assert!(parser.push(": keepalive\n\n").is_empty());
        assert!(parser.push("event: message\ndata: {\"id\":1").is_empty());
        let events = parser.push(",\"from\":\"a\",\"text\":\"hi\"}\n\n");
        assert_eq!(events, vec![r#"{"id":1,"from":"a","text":"hi"}"#]);
    }

    #[test]
    fn ingress_config_parses_http_and_unix_and_ignores_empty() {
        assert!(IngressConfig::parse("", None, None).is_none());
        assert!(IngressConfig::parse("   ", None, None).is_none());
        assert!(IngressConfig::parse("ftp://example.com", None, None).is_none());

        let http = IngressConfig::parse(
            "http://127.0.0.1:9999/msgs",
            Some("http://127.0.0.1:9999/ack"),
            Some("secret".into()),
        )
        .expect("http config");
        assert_eq!(
            http,
            IngressConfig::HttpSse {
                url: "http://127.0.0.1:9999/msgs".into(),
                ack_url: "http://127.0.0.1:9999/ack".into(),
                token: Some("secret".into()),
            }
        );

        #[cfg(unix)]
        {
            let sock =
                IngressConfig::parse("unix:///tmp/sawyer-msg.sock", None, None).expect("unix uri");
            assert_eq!(
                sock,
                IngressConfig::UnixSocket {
                    path: std::path::PathBuf::from("/tmp/sawyer-msg.sock")
                }
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_socket_ingress_delivers_messages_and_flushes_exit_failures() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("ingress.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind unix socket");

        let (msg_tx, mut msg_rx) = mpsc::unbounded_channel();
        let handle = IngressHandle::start(
            IngressConfig::UnixSocket {
                path: sock_path.clone(),
            },
            msg_tx,
        );

        let (stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .expect("accept timeout")
            .expect("accept ok");
        let (read_half, mut write_half) = stream.into_split();
        let mut receipt_lines = BufReader::new(read_half).lines();

        write_half
            .write_all(b"{\"id\":14,\"from\":\"feat/api\",\"text\":\"hello\"}\n")
            .await
            .expect("write msg 14");
        write_half
            .write_all(b"{\"id\":15,\"from\":\"feat/api\",\"text\":\"queued\"}\n")
            .await
            .expect("write msg 15");
        write_half.flush().await.expect("flush");

        let m1 = tokio::time::timeout(Duration::from_secs(2), msg_rx.recv())
            .await
            .expect("m1 timeout")
            .expect("m1");
        let m2 = tokio::time::timeout(Duration::from_secs(2), msg_rx.recv())
            .await
            .expect("m2 timeout")
            .expect("m2");
        assert_eq!(m1.id, "14");
        assert_eq!(m2.id, "15");

        handle.ack(m1.id);
        handle.fail(m2.id, "session exited");
        handle.finish(Duration::from_secs(2)).await;

        let r1: IngressReceipt = serde_json::from_str(
            &receipt_lines
                .next_line()
                .await
                .expect("read r1")
                .expect("r1 line"),
        )
        .expect("parse r1");
        let r2: IngressReceipt = serde_json::from_str(
            &receipt_lines
                .next_line()
                .await
                .expect("read r2")
                .expect("r2 line"),
        )
        .expect("parse r2");
        assert_eq!(r1, IngressReceipt::accepted("14"));
        assert_eq!(r2, IngressReceipt::failed("15", "session exited"));
    }

    #[tokio::test]
    async fn http_sse_ingress_delivers_messages_and_posts_receipts() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
        let addr = listener.local_addr().expect("addr");
        let (posted_tx, mut posted_rx) = mpsc::unbounded_channel::<String>();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let posted_tx = posted_tx.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    if req.starts_with("GET ") {
                        let body = "data: {\"id\":42,\"from\":\"feat/api\",\"text\":\"ping\"}\n\n";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = socket.write_all(resp.as_bytes()).await;
                    } else if req.starts_with("POST ") {
                        if let Some((_, body)) = req.split_once("\r\n\r\n") {
                            let _ = posted_tx.send(body.to_string());
                        }
                        let _ = socket
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                });
            }
        });

        let url = format!("http://{addr}/messages");
        let (msg_tx, mut msg_rx) = mpsc::unbounded_channel();
        let handle = IngressHandle::start(
            IngressConfig::HttpSse {
                url: url.clone(),
                ack_url: url,
                token: None,
            },
            msg_tx,
        );

        let msg = tokio::time::timeout(Duration::from_secs(2), msg_rx.recv())
            .await
            .expect("msg timeout")
            .expect("msg");
        assert_eq!(msg.id, "42");
        assert_eq!(msg.from, "feat/api");
        assert_eq!(msg.text, "ping");

        handle.ack(msg.id);
        handle.finish(Duration::from_secs(2)).await;

        let body = tokio::time::timeout(Duration::from_secs(2), posted_rx.recv())
            .await
            .expect("ack timeout")
            .expect("ack body");
        let receipt: IngressReceipt = serde_json::from_str(&body).expect("receipt json");
        assert_eq!(receipt, IngressReceipt::accepted("42"));
        let _ = server.await;
    }
}
