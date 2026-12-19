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
    Wait,
    Cancel,
}

#[derive(Deserialize)]
struct Request {
    action: Action,
    job_id: Option<String>,
    timeout_ms: Option<u64>,
    tail_lines: Option<usize>,
}

struct Waiter(Arc<Job>);
impl Drop for Waiter {
    fn drop(&mut self) {
        lock(&self.0.state).waiters -= 1;
        self.0.changed.notify_one();
    }
}

#[async_trait]
impl AgentTool for ManageJob {
    fn name(&self) -> &str {
        "manage_job"
    }
    fn description(&self) -> &str {
        "List or manage background shell jobs in this session. Use wait for dependent work. A wait timeout does not stop the job. Output is a bounded tail."
    }
    fn parameters(&self) -> Value {
        json!({"type":"object", "additionalProperties":false, "required":["action"], "properties":{
            "action":{"type":"string","enum":["list","status","output","wait","cancel"]},
            "job_id":{"type":"string","description":"Required except for list"},
            "timeout_ms":{"type":"integer","minimum":0,"maximum":3600000,"description":"Wait up to this long. Default: one hour."},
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
        let _waiter = (req.action != Action::Status).then(|| {
            lock(&job.state).waiters += 1;
            Waiter(job.clone())
        });
        if matches!(req.action, Action::Wait | Action::Cancel) {
            if req.action == Action::Cancel {
                self.0.cancel(&id)?;
            }
            let limit = if req.action == Action::Cancel {
                5000
            } else {
                3_600_000
            };
            let duration = Duration::from_millis(req.timeout_ms.unwrap_or(limit).min(limit));
            tokio::select! {
                biased;
                _ = abort.wait() => return Err(ToolError::new("Wait aborted")),
                _ = tokio::time::timeout(duration, job.wait()) => (),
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
        result.details = json!({"kind":"shell_job_result", "id":id, "status":state.outcome.map_or("running", |o| o.status), "exit_code":state.outcome.and_then(|o| o.exit), "terminal_read":terminal_read});
        Ok(result)
    }
}
