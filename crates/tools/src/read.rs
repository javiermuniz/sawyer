//! `read` reads a text file (with optional offset, limit, and truncation) or
//! returns a supported image as a base64 attachment.
//!
//! Supported images are returned as their original bytes without resizing.

mod text;

use std::io::{ErrorKind, SeekFrom};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader};

use async_trait::async_trait;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ExecutionEnv;
use crate::{AgentTool, AgentToolResult, ToolError, ToolProgressSender};
use sawyer_runtime_interfaces::AbortSignal;
use sawyer_runtime_messages::{ImageContent, InputContent, TextContent};

use crate::mime::detect_supported_image_mime_type;
use crate::resolve_existing_path;
use crate::truncate::{format_size, truncate_head, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};

pub struct ReadTool {
    env: Arc<dyn ExecutionEnv>,
}

impl ReadTool {
    pub fn new(env: Arc<dyn ExecutionEnv>) -> Self {
        Self { env }
    }
}

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

// A PNG can have ancillary chunks before its animation marker. Read nearby
// headers from the same buffer and seek past large payloads.
async fn png_mime(
    reader: &mut dyn crate::env::FileReader,
    head: &mut Vec<u8>,
) -> std::io::Result<Option<&'static str>> {
    if reader.stream_position().await.is_err() {
        // A pipe cannot replay its prefix. Use the original binary read.
        reader.read_to_end(head).await?;
        return Ok(detect_supported_image_mime_type(head));
    }
    // The first 16 bytes include the IHDR header. Its next chunk starts at 33.
    reader.seek(SeekFrom::Start(33)).await?;
    let mut chunks = BufReader::new(reader);
    let mime = loop {
        let mut header = [0; 8];
        match chunks.read_exact(&mut header).await {
            Ok(_) => (),
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => break Some("image/png"),
            Err(e) => return Err(e),
        }
        match &header[4..] {
            b"acTL" => break None,
            b"IDAT" => break Some("image/png"),
            kind if !kind.iter().all(u8::is_ascii_alphabetic) => break Some("image/png"),
            _ => {
                let [a, b, c, d, ..] = header;
                let payload_and_crc = i64::from(u32::from_be_bytes([a, b, c, d])) + 4;
                if payload_and_crc <= chunks.buffer().len() as i64 {
                    chunks.consume(payload_and_crc as usize);
                } else {
                    chunks.seek(SeekFrom::Current(payload_and_crc)).await?;
                }
            }
        }
    };
    chunks
        .into_inner()
        .seek(SeekFrom::Start(head.len() as u64))
        .await?;
    Ok(mime)
}

#[async_trait]
impl AgentTool for ReadTool {
    fn name(&self) -> &str {
        "read"
    }

    fn abort_by_drop(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Read the contents of a file. Supports text files and images (jpg, png, \
         gif, webp); images are returned as attachments. Text output is truncated \
         to 2000 lines or 50KB (whichever is hit first). Use offset/limit for \
         large files; continue with offset until complete when you need the whole \
         file."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to the file to read (relative or absolute)" },
                "offset": { "type": "number", "description": "Line number to start reading from (1-indexed)" },
                "limit": { "type": "number", "description": "Maximum number of lines to read" }
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        _signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let args: ReadArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::new(format!("invalid read arguments: {e}")))?;
        let abs = resolve_existing_path(self.env.as_ref(), &args.path).await;
        let mut reader = self
            .env
            .open_reader(&abs)
            .await
            .map_err(|e| ToolError::new(e.to_string()))?;
        let io_error = |e: std::io::Error| ToolError::new(e.to_string());
        let mut head = Vec::new();
        (&mut reader)
            .take(16)
            .read_to_end(&mut head)
            .await
            .map_err(io_error)?;
        let mime = match detect_supported_image_mime_type(&head) {
            Some("image/png") => png_mime(reader.as_mut(), &mut head)
                .await
                .map_err(io_error)?,
            other => other,
        };
        if let Some(mime) = mime {
            reader.read_to_end(&mut head).await.map_err(io_error)?;
            let data = base64::engine::general_purpose::STANDARD.encode(&head);
            return Ok(AgentToolResult::blocks(vec![
                InputContent::Text(TextContent {
                    text: format!("Read image file [{mime}]"),
                    text_signature: None,
                }),
                InputContent::Image(ImageContent {
                    data,
                    mime_type: mime.to_string(),
                }),
            ]));
        }

        let start = args.offset.unwrap_or(1).saturating_sub(1);
        let window = text::scan(head.as_slice().chain(reader), start, args.limit)
            .await
            .map_err(io_error)?;
        let total = window.newlines + 1;
        let start_display = start + 1;
        if start >= total {
            return Err(ToolError::new(format!(
                "Offset {} is beyond end of file ({} lines total)",
                args.offset.unwrap_or(0),
                total
            )));
        }

        let user_limited = args.limit.map(|limit| limit.min(total - start));
        let truncation = truncate_head(&window.prefix, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
        let first_line_bytes = window.first_bytes;

        let output = if first_line_bytes > DEFAULT_MAX_BYTES {
            // The single line is itself too big to return; point at a bash fallback.
            format!(
                "[Line {start_display} is {}, exceeds {} limit. Use bash: sed -n '{start_display}p' {} | head -c {}]",
                format_size(first_line_bytes),
                format_size(DEFAULT_MAX_BYTES),
                args.path,
                DEFAULT_MAX_BYTES
            )
        } else if truncation.truncated {
            let end_display = start_display + truncation.output_lines.saturating_sub(1);
            let next_offset = end_display + 1;
            // Fewer than the line cap kept while still truncated => byte-capped.
            let by_bytes = truncation.output_lines < DEFAULT_MAX_LINES;
            if by_bytes {
                format!(
                    "{}\n\n[Showing lines {start_display}-{end_display} of {total} ({} limit). Use offset={next_offset} to continue.]",
                    truncation.text,
                    format_size(DEFAULT_MAX_BYTES)
                )
            } else {
                format!(
                    "{}\n\n[Showing lines {start_display}-{end_display} of {total}. Use offset={next_offset} to continue.]",
                    truncation.text
                )
            }
        } else if let Some(limited) = user_limited.filter(|l| start + l < total) {
            let remaining = total - (start + limited);
            let next_offset = start + limited + 1;
            format!(
                "{}\n\n[{remaining} more lines in file. Use offset={next_offset} to continue.]",
                truncation.text
            )
        } else {
            truncation.text
        };

        Ok(AgentToolResult::text(output))
    }
}
