//! `ls` lists the entries of a directory.
//!
//! Output is one entry per line: plain names, with a trailing `/` for
//! directories. Entries are sorted case-insensitively and include dotfiles.
//! Symlinks are followed to decide whether they point at a directory; a broken
//! symlink (cannot be resolved) is skipped.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{AgentTool, AgentToolResult, ToolError, ToolProgressSender};
use crate::{EnvErrorKind, ExecutionEnv, FileKind};
use sawyer_runtime_interfaces::AbortSignal;

use crate::resolve;
use crate::truncate::{truncate_head, DEFAULT_MAX_BYTES};

const DEFAULT_LIMIT: usize = 500;

pub struct LsTool {
    env: Arc<dyn ExecutionEnv>,
}

impl LsTool {
    pub fn new(env: Arc<dyn ExecutionEnv>) -> Self {
        Self { env }
    }
}

#[derive(Deserialize)]
struct LsArgs {
    path: Option<String>,
    limit: Option<usize>,
}

#[async_trait]
impl AgentTool for LsTool {
    fn name(&self) -> &str {
        "ls"
    }

    fn abort_by_drop(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "List directory contents. Returns entries sorted alphabetically, with a \
         '/' suffix for directories. Includes dotfiles."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Directory to list (default: current directory)" },
                "limit": { "type": "number", "description": "Maximum number of entries to return (default: 500)" }
            },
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
        let args: LsArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::new(format!("invalid ls arguments: {e}")))?;
        let dir = resolve(self.env.cwd(), args.path.as_deref().unwrap_or("."));
        let limit = args.limit.unwrap_or(DEFAULT_LIMIT);

        // `list_dir` follows a symlinked directory; classify the failure for a
        // clearer message.
        let entries = match self.env.list_dir(&dir).await {
            Ok(entries) => entries,
            Err(e) if e.kind == EnvErrorKind::NotFound => {
                return Err(ToolError::new(format!("Path not found: {}", dir.display())));
            }
            Err(_) => {
                return Err(ToolError::new(format!(
                    "Not a directory: {}",
                    dir.display()
                )));
            }
        };

        // Resolve each entry as a file or directory, following symlinks.
        // Skip symlinks that cannot be resolved.
        let mut named: Vec<(String, bool)> = Vec::new();
        for entry in entries {
            let is_dir = match entry.kind {
                FileKind::Dir => true,
                FileKind::File | FileKind::Other => false,
                FileKind::Symlink => {
                    if self.env.list_dir(&entry.path).await.is_ok() {
                        true
                    } else if self.env.exists(&entry.path).await.unwrap_or(false) {
                        false
                    } else {
                        continue;
                    }
                }
            };
            named.push((entry.name, is_dir));
        }

        named.sort_by_key(|(name, _)| name.to_lowercase());

        let mut results: Vec<String> = Vec::new();
        let mut entry_limit_reached = false;
        for (name, is_dir) in &named {
            if results.len() >= limit {
                entry_limit_reached = true;
                break;
            }
            results.push(if *is_dir {
                format!("{name}/")
            } else {
                name.clone()
            });
        }

        if results.is_empty() {
            return Ok(AgentToolResult::text("(empty directory)"));
        }

        // Cap total output bytes; the entry count is already capped above.
        let truncation = truncate_head(&results.join("\n"), usize::MAX, DEFAULT_MAX_BYTES);
        let mut output = truncation.text;

        let mut notices: Vec<String> = Vec::new();
        if entry_limit_reached {
            notices.push(format!(
                "{limit} entries limit reached. Use limit={} for more",
                limit * 2
            ));
        }
        if truncation.truncated {
            notices.push("50KB limit reached".to_string());
        }
        if !notices.is_empty() {
            output.push_str(&format!("\n\n[{}]", notices.join(". ")));
        }
        Ok(AgentToolResult::text(output))
    }
}
