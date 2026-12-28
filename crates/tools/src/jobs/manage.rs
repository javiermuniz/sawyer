use super::*;
use crate::AgentTool;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

pub struct ManageJob(pub Jobs);

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Action {
    List,
    Status,
    Output,
    Cancel,
}

#[derive(Deserialize)]
struct Request {
    action: Action,
    job_id: Option<String>,
    tail_lines: Option<usize>,
}

struct ActiveRead(Arc<Job>);
impl Drop for ActiveRead {
    fn drop(&mut self) {
        lock(&self.0.state).readers -= 1;
        self.0.changed.notify_one();
    }
}

#[async_trait]
impl AgentTool for ManageJob {
    fn name(&self) -> &str {
        "manage_job"
    }
    fn description(&self) -> &str {
        "List, inspect, or cancel background shell jobs in this session. Completed jobs deliver their output automatically when done. Output is a bounded tail."
    }
    fn parameters(&self) -> Value {
        json!({"type":"object", "additionalProperties":false, "required":["action"], "properties":{
            "action":{"type":"string","enum":["list","status","output","cancel"]},
            "job_id":{"type":"string","description":"Required except for list"},
            "tail_lines":{"type":"integer","minimum":1,"maximum":2000}
        }})
    }
    async fn execute(
        &self,
        _: &str,
        args: Value,
        signal: Option<AbortSignal>,
        _: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let req: Request =
            serde_json::from_value(args).map_err(|e| ToolError::new(e.to_string()))?;
        if req.action == Action::List {
            let rows = self.0.list();
            return Ok(AgentToolResult::text(if rows.is_empty() {
                "No background commands".into()
            } else {
                rows.join("\n")
            }));
        }
        let id = req.job_id.ok_or_else(|| ToolError::new("Missing job_id"))?;
        let job = self.0.lookup(&id)?;
        let abort = signal.unwrap_or_default();
        let _read = (req.action != Action::Status).then(|| {
            lock(&job.state).readers += 1;
            ActiveRead(job.clone())
        });
        if req.action == Action::Cancel {
            self.0.cancel(&id)?;
            tokio::select! {
                biased;
                _ = abort.wait() => return Err(ToolError::new("Cancel aborted")),
                _ = tokio::time::timeout(Duration::from_secs(5), job.wait()) => (),
            }
        }
        let mut state = lock(&job.state);
        let mut body = job.describe(&state);
        let terminal_read = req.action != Action::Status && state.outcome.is_some();
        if req.action != Action::Status {
            if terminal_read && !state.reported {
                state.consumed = true;
            }
            let lines = req
                .tail_lines
                .unwrap_or(DEFAULT_MAX_LINES)
                .clamp(1, DEFAULT_MAX_LINES);
            body.push('\n');
            body.push_str(&truncate_tail(&state.output, lines, DEFAULT_MAX_BYTES).text);
        }
        let mut result = AgentToolResult::text(body);
        result.details = json!({
            "kind": "shell_job_result",
            "id": job.id,
            "short_id": state.short_id,
            "status": state.outcome.map_or("running", |o| o.status),
            "exit_code": state.outcome.and_then(|o| o.exit),
            "terminal_read": terminal_read,
        });
        Ok(result)
    }
}
