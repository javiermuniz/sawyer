//! `write` creates or overwrites a file, creating parent directories as needed.
//!
//! Runs with [`ToolExecutionMode::Sequential`] so concurrent writes to the same
//! file in one turn cannot race or overwrite each other.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ExecutionEnv;
use crate::{AgentTool, AgentToolResult, ToolError, ToolExecutionMode, ToolProgressSender};
use sawyer_runtime_interfaces::AbortSignal;

use crate::resolve;

pub struct WriteTool {
    env: Arc<dyn ExecutionEnv>,
}

impl WriteTool {
    pub fn new(env: Arc<dyn ExecutionEnv>) -> Self {
        Self { env }
    }
}

#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
}

#[async_trait]
impl AgentTool for WriteTool {
    fn name(&self) -> &str {
        "write"
    }

    fn description(&self) -> &str {
        "Create a new file or overwrite an existing one. Parent directories are \
         created automatically."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to the file to write (relative or absolute)" },
                "content": { "type": "string", "description": "Content to write to the file" }
            },
            "required": ["path", "content"],
            "additionalProperties": false
        })
    }

    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        _signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let args: WriteArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::new(format!("invalid write arguments: {e}")))?;
        let abs = resolve(self.env.cwd(), &args.path);
        let existed = self.env.exists(&abs).await.unwrap_or(false);
        self.env
            .write_file(&abs, args.content.as_bytes())
            .await
            .map_err(crate::EnvError::into_write_error)?;
        let verb = if existed { "Overwrote" } else { "Wrote" };
        Ok(AgentToolResult::text(format!(
            "{verb} {} ({} bytes)",
            args.path,
            args.content.len()
        )))
    }
}
