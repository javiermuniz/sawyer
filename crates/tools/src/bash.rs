//! `bash` runs a shell command and returns combined stdout and stderr.
//!
//! The execution environment keeps a bounded tail of each stream while the
//! command runs so unbounded output cannot exhaust memory. Truncation is noted
//! inline in the returned text.
//!
//! Exit 0 returns the captured output with no status footer. A non-zero exit,
//! timeout, or abort returns `Err` so the loop marks the result `is_error`,
//! while keeping the captured output and a one-line status in the error text.
//! Incremental output streams through the `on_update` progress sink.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{AgentTool, AgentToolResult, ToolError, ToolProgressSender};
use crate::{ExecOptions, ExecutionEnv, OnData};
use sawyer_runtime_interfaces::AbortSignal;

use crate::truncate::{format_size, truncate_tail, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};

pub struct BashTool {
    env: Arc<dyn ExecutionEnv>,
}

impl BashTool {
    pub fn new(env: Arc<dyn ExecutionEnv>) -> Self {
        Self { env }
    }
}

#[derive(Deserialize)]
pub(crate) struct BashArgs {
    pub command: String,
    pub timeout: Option<u64>,
}

/// Append `status` after `text`, separated by a blank line when `text` is non-empty.
fn append_status(text: &str, status: &str) -> String {
    if text.is_empty() {
        status.to_string()
    } else {
        format!("{text}\n\n{status}")
    }
}

#[async_trait]
impl AgentTool for BashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        // The model must know which dialect it emits: on Windows the command
        // runs through `cmd /D /S /C`, not bash — POSIX-isms (`;` separators,
        // `$VAR`, heredocs, multi-line scripts) misbehave there.
        if cfg!(windows) {
            "Run Windows cmd.exe in the current directory, NOT bash. Use one line, \
             `&` to chain, `%VAR%` and no heredocs. Return combined stdout and \
             stderr (last 2000 lines or 50 KiB)."
        } else {
            "Run Bash in the current directory. Return combined stdout and stderr \
             (last 2000 lines or 50 KiB)."
        }
    }

    fn parameters(&self) -> Value {
        let command_desc = if cfg!(windows) {
            "Windows cmd /D /S /C, not bash"
        } else {
            "Bash command"
        };
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": command_desc },
                "timeout": { "type": "number", "description": "Seconds (default: no timeout)" }
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }

    fn label_for(&self, args: &Value) -> Option<String> {
        args.get("command")
            .and_then(Value::as_str)
            .map(|cmd| cmd.chars().filter(|c| !c.is_control()).take(160).collect())
            .filter(|s: &String| !s.is_empty())
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let args: BashArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::new(format!("invalid bash arguments: {e}")))?;

        // Bridge the env's `on_data` snapshots to the agent loop's progress sink.
        let on_data: Option<OnData> = on_update.map(|tx| {
            let sender = tx;
            Arc::new(move |snapshot: &str| {
                let _ = sender.unbounded_send(AgentToolResult::text(snapshot.to_string()));
            }) as OnData
        });

        let result = self
            .env
            .exec(
                &args.command,
                ExecOptions {
                    timeout_secs: args.timeout,
                    signal,
                    on_data,
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| ToolError::new(e.to_string()))?;

        render(result, args.timeout).map(AgentToolResult::text)
    }
}

pub(crate) fn render(result: crate::ExecResult, timeout: Option<u64>) -> Result<String, ToolError> {
    let mut combined = result.stdout;
    if !result.stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&result.stderr);
    }

    // The env keeps only a bounded tail of each stream. Bytes it dropped
    // come before everything in `combined`, so its line numbers are unknown.
    let env_omitted = result.stdout_omitted_bytes + result.stderr_omitted_bytes;
    let truncation = truncate_tail(&combined, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
    let mut out = truncation.text;
    if env_omitted > 0 {
        let total = usize::try_from(env_omitted)
            .unwrap_or(usize::MAX)
            .saturating_add(combined.len());
        out.push_str(&format!(
            "\n\n[Showing the last {} lines of {} of output (50KB/2000-line limit). \
                 Earlier output was omitted.]",
            truncation.output_lines,
            format_size(total)
        ));
    } else if truncation.truncated {
        let start = truncation
            .total_lines
            .saturating_sub(truncation.output_lines)
            + 1;
        out.push_str(&format!(
            "\n\n[Showing lines {start}-{} of {} (50KB/2000-line limit).]",
            truncation.total_lines, truncation.total_lines
        ));
    }

    // Timeout, abort, and non-zero exit return errors that include captured output.
    // Exit 0 returns the captured output verbatim.
    if result.timed_out {
        let secs = timeout.unwrap_or(0);
        return Err(ToolError::new(append_status(
            &out,
            &format!("Command timed out after {secs} seconds"),
        )));
    }
    if result.aborted {
        return Err(ToolError::new(append_status(&out, "Command aborted")));
    }
    match result.exit_code {
        Some(0) => {
            let text = if out.is_empty() {
                "(no output)".to_string()
            } else {
                out
            };
            Ok(text)
        }
        Some(code) => {
            let text = if out.is_empty() {
                "(no output)".to_string()
            } else {
                out
            };
            Err(ToolError::new(append_status(
                &text,
                &format!("Command exited with code {code}"),
            )))
        }
        // Killed by a signal we did not request (not timeout/abort).
        None => Err(ToolError::new(append_status(
            &out,
            "Command was terminated by a signal",
        ))),
    }
}
