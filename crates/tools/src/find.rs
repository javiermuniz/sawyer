//! `find` searches for files and directories by glob pattern using an in-process walk.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ExecutionEnv;
use crate::{AgentTool, AgentToolResult, ToolError, ToolProgressSender};
use sawyer_runtime_interfaces::AbortSignal;

use crate::{display_rel, glob_to_regex, resolve, walk};

const DEFAULT_LIMIT: usize = 1000;
const WALK_CAP: usize = 100_000;

pub struct FindTool {
    env: Arc<dyn ExecutionEnv>,
}

impl FindTool {
    pub fn new(env: Arc<dyn ExecutionEnv>) -> Self {
        Self { env }
    }
}

#[derive(Deserialize)]
struct FindArgs {
    pattern: String,
    path: Option<String>,
    limit: Option<usize>,
}

#[async_trait]
impl AgentTool for FindTool {
    fn name(&self) -> &str {
        "find"
    }

    fn abort_by_drop(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Find files and directories whose name matches a glob pattern (e.g. \
         '*.rs', '**/*.test.ts'). Searches recursively from the given path, \
         skipping VCS/build/dependency directories and dotfiles."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Glob pattern to match against file names (or paths when it contains '/')." },
                "path": { "type": "string", "description": "Directory to search in (default: current directory)" },
                "limit": { "type": "number", "description": "Maximum number of results (default: 1000)" }
            },
            "required": ["pattern"],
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
        let args: FindArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::new(format!("invalid find arguments: {e}")))?;
        let root = resolve(self.env.cwd(), args.path.as_deref().unwrap_or("."));
        let limit = args.limit.unwrap_or(DEFAULT_LIMIT);

        let regex = glob_to_regex(&args.pattern)
            .map_err(|e| ToolError::new(format!("invalid pattern: {e}")))?;
        let match_full_path = args.pattern.contains('/');

        // find keeps skipping dotfiles (include_hidden = false).
        let entries = walk(self.env.as_ref(), &root, true, false, WALK_CAP)
            .await
            .map_err(|e| ToolError::new(e.to_string()))?;

        let mut results: Vec<String> = Vec::new();
        let mut matched = 0usize;
        for entry in &entries {
            let rel = display_rel(&root, &entry.path);
            let haystack = if match_full_path {
                rel.as_str()
            } else {
                entry.name.as_str()
            };
            if regex.is_match(haystack) {
                matched += 1;
                if results.len() < limit {
                    results.push(rel);
                }
            }
        }

        if results.is_empty() {
            return Ok(AgentToolResult::text("No matches found."));
        }
        let mut body = results.join("\n");
        if matched > limit {
            body.push_str(&format!(
                "\n... ({} more matches, {} limit)",
                matched - limit,
                limit
            ));
        }
        Ok(AgentToolResult::text(body))
    }
}
