use super::*;
use crate::{AgentTool, BashTool, NativeEnv};
use serde_json::Value;

fn registry() -> Jobs {
    Jobs::new(Arc::new(|id, call| {
        assert!(id.starts_with("job_"));
        assert_eq!(call, "shell");
        Ok(())
    }))
}

fn shell(jobs: &Jobs, path: &std::path::Path) -> BashTool {
    BashTool::supervised(Arc::new(NativeEnv::new(path)), jobs.clone())
}

async fn run(tool: &BashTool, args: Value) -> Result<AgentToolResult, ToolError> {
    tool.execute("shell", args, None, None).await
}

async fn manage(jobs: &Jobs, args: Value) -> AgentToolResult {
    ManageJob(jobs.clone())
        .execute("control", args, None, None)
        .await
        .unwrap()
}

#[test]
fn manage_job_schema_lists_supported_actions() {
    let tool = ManageJob(registry());
    let schema = tool.parameters();
    assert_eq!(
        schema["properties"]["action"]["enum"],
        json!(["list", "status", "output", "cancel"])
    );
    let mut keys: Vec<_> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["action", "job_id", "tail_lines"]);
}

#[test]
fn only_supervised_shells_advertise_jobs() {
    let env = Arc::new(NativeEnv::new("."));
    assert!(BashTool::new(env.clone()).parameters()["properties"]
        .get("run_in_background")
        .is_none());
    assert!(crate::ReadOnlyBashTool::new(env).parameters()["properties"]
        .get("yield_time_ms")
        .is_none());
    assert_eq!(
        shell(&registry(), std::path::Path::new(".")).parameters()["properties"]
            ["run_in_background"]["type"],
        "boolean"
    );
}

#[tokio::test]
async fn platform_spawn_failure_and_fast_foreground_leave_no_jobs() {
    let jobs = registry();
    let dir = tempfile::tempdir().unwrap();
    assert!(run(
        &shell(&jobs, &dir.path().join("missing")),
        json!({"command":"echo hello", "run_in_background":true})
    )
    .await
    .is_err());
    let result = run(
        &shell(&jobs, dir.path()),
        json!({"command":"echo hello", "yield_time_ms":10000}),
    )
    .await
    .unwrap();
    assert_eq!(result.details, Value::Null);
    let listing = manage(&jobs, json!({"action":"list"})).await;
    assert_eq!(
        json!(listing)["content"][0]["text"],
        "No background commands"
    );
    assert!(jobs.list().is_empty());
    assert!(jobs.events().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn platform_manual_handoff_keeps_one_process_and_one_result() {
    let jobs = registry();
    let dir = tempfile::tempdir().unwrap();
    let tool = shell(&jobs, dir.path());
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let parent = AbortSignal::new();
    let signal = parent.clone();
    let command = "echo once >> starts; echo started; while [ ! -e release ]; do sleep .02; done; echo final; exit 7";
    let handle = tokio::spawn(async move {
        tool.execute(
            "shell",
            json!({"command":command,"timeout":10}),
            Some(signal),
            Some(tx),
        )
        .await
    });
    use futures::StreamExt;
    assert!(tokio::time::timeout(Duration::from_secs(5), rx.next())
        .await
        .unwrap()
        .is_some());
    jobs.background_latest().unwrap();
    let id = handle.await.unwrap().unwrap().details["id"]
        .as_str()
        .unwrap()
        .to_owned();
    parent.abort();
    assert!(rx.next().await.is_none());
    assert!(registry().output(&id).is_err());
    let snapshot = manage(&jobs, json!({"action":"output", "job_id":id})).await;
    assert_eq!(snapshot.details["status"], "running");
    assert_eq!(snapshot.details["terminal_read"], false);
    std::fs::write(dir.path().join("release"), "").unwrap();
    jobs.lookup(&id).unwrap().wait().await;
    assert_eq!(
        std::fs::read_to_string(dir.path().join("starts")).unwrap(),
        "once\n"
    );
    let events = jobs.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].status, "failed");
    assert!(events[1].wake && events[1].summary.contains("final"));
    assert!(jobs.events().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn platform_manual_handoff_reuses_the_timed_wait_slot() {
    let jobs = registry();
    let _others: Vec<_> = (1..MAX_RUNNING).map(|_| jobs.reserve().unwrap()).collect();
    let tool = shell(&jobs, std::path::Path::new("."));
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let call = tokio::spawn(async move {
        tool.execute(
            "shell",
            json!({"command":"echo started; sleep 20", "yield_time_ms":10000}),
            None,
            Some(tx),
        )
        .await
    });
    use futures::StreamExt;
    assert!(tokio::time::timeout(Duration::from_secs(5), rx.next())
        .await
        .unwrap()
        .is_some());
    jobs.background_latest().unwrap();
    let start = call.await.unwrap().unwrap();
    let id = start.details["id"].as_str().unwrap();
    assert!(jobs.has_pending());
    jobs.suppress_wakes();
    jobs.cancel(id).unwrap();
    jobs.lookup(id).unwrap().wait().await;
    assert!(jobs.events().iter().all(|event| !event.wake));
    assert!(!jobs.has_pending());
    jobs.delivery_failed(id);
    assert!(jobs.has_pending());
    let retry = jobs.events();
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].status, "cancelled");
    jobs.forget_reported();
    assert!(jobs.list().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn platform_handoff_failure_cancels_instead_of_leaking_a_command() {
    let jobs = Jobs::new(Arc::new(|_, _| Err("store unavailable".into())));
    let tool = shell(&jobs, std::path::Path::new("."));
    let args = json!({"command":"sleep 30", "run_in_background":true});
    let error = tokio::time::timeout(Duration::from_secs(5), run(&tool, args))
        .await
        .unwrap()
        .unwrap_err();
    assert!(error.is_unknown());
    assert!(jobs.events().is_empty());
    assert_eq!(jobs.0.slots.available_permits(), MAX_RUNNING);
}

#[cfg(unix)]
#[tokio::test]
async fn platform_yield_does_not_replace_the_process_timeout() {
    let jobs = registry();
    let tool = shell(&jobs, std::path::Path::new("."));
    let started = run(
        &tool,
        json!({"command":"echo partial; sleep 20", "timeout":1, "yield_time_ms":5}),
    )
    .await
    .unwrap();
    let id = started.details["id"].as_str().unwrap();
    jobs.lookup(id).unwrap().wait().await;
    let end = manage(&jobs, json!({"action":"output", "job_id":id})).await;
    assert_eq!(end.details["status"], "timed_out");
    assert_eq!(end.details["terminal_read"], true);
    let events = jobs.events();
    assert!(events[1].consumed && !events[1].wake && events[1].summary.contains("partial"));
}

#[cfg(unix)]
#[tokio::test]
async fn platform_cancel_and_shutdown_reap_commands_and_bound_slots() {
    let jobs = registry();
    let tool = shell(&jobs, std::path::Path::new("."));
    let args = json!({"command":"sleep 30", "run_in_background":true});
    let mut ids = Vec::new();
    for _ in 0..MAX_RUNNING {
        ids.push(run(&tool, args.clone()).await.unwrap().details["id"].clone());
    }
    assert_eq!(jobs.running_count(), MAX_RUNNING);
    assert!(run(&tool, args).await.is_err());
    let cancelled = manage(&jobs, json!({"action":"cancel", "job_id":ids[0]})).await;
    assert_eq!(cancelled.details["status"], "cancelled");
    assert_eq!(jobs.running_count(), MAX_RUNNING - 1);
    let events = tokio::time::timeout(Duration::from_secs(5), jobs.shutdown())
        .await
        .unwrap();
    assert_eq!(jobs.running_count(), 0);
    assert_eq!(
        events
            .iter()
            .filter(|e| e.status == "cancelled" && !e.wake)
            .count(),
        MAX_RUNNING
    );
    assert!(jobs.list().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn platform_completion_notice_delivers_full_bounded_tail() {
    let jobs = registry();
    let tool = shell(&jobs, std::path::Path::new("."));
    let result = run(
        &tool,
        json!({"command":"yes x | head -c 100000; echo tail", "run_in_background":true}),
    )
    .await
    .unwrap();
    let id = result.details["id"].as_str().unwrap();
    jobs.lookup(id).unwrap().wait().await;
    let events = jobs.events();
    assert!(events[1].wake && !events[1].consumed);
    assert!(events[1].summary.contains("tail"));
    assert!(events[1].summary.len() > 2048);
    assert!(events[1].summary.len() < 52000);
}

#[cfg(unix)]
#[tokio::test]
async fn platform_cancel_abort_releases_delivery() {
    let jobs = registry();
    let tool = shell(&jobs, std::path::Path::new("."));
    let result = run(
        &tool,
        json!({"command":"sleep 30", "run_in_background":true}),
    )
    .await
    .unwrap();
    let id = result.details["id"].as_str().unwrap();
    let signal = AbortSignal::new();
    signal.abort();
    assert!(ManageJob(jobs.clone())
        .execute(
            "cancel",
            json!({"action":"cancel","job_id":id}),
            Some(signal),
            None
        )
        .await
        .is_err());
    jobs.lookup(id).unwrap().wait().await;
    let events = jobs.events();
    assert_eq!(events[1].status, "cancelled");
    assert!(!events[1].wake && !events[1].consumed);
}

#[cfg(unix)]
#[tokio::test]
async fn platform_short_ids_snapshots_and_lookup() {
    let jobs = registry();
    let tool = shell(&jobs, std::path::Path::new("."));
    let first = run(
        &tool,
        json!({"command":"echo first_out; sleep 20", "run_in_background":true}),
    )
    .await
    .unwrap();
    let second = run(
        &tool,
        json!({"command":"echo second_done", "run_in_background":true}),
    )
    .await
    .unwrap();
    assert_eq!(first.details["short_id"], "bg-1");
    assert_eq!(second.details["short_id"], "bg-2");

    let second_id = second.details["id"].as_str().unwrap();
    jobs.lookup(second_id).unwrap().wait().await;

    // Only running jobs appear in running_snapshots().
    let running = jobs.running_snapshots();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].short_id, "bg-1");
    assert_eq!(running[0].call_id, "shell");

    // Lookup resolves short handles and prefixes in addition to full UUIDs.
    let info = jobs.job_output("bg-2").unwrap();
    assert_eq!(info.id, second_id);
    assert_eq!(info.short_id, "bg-2");
    assert_eq!(info.status, "succeeded");
    assert_eq!(info.exit_code, Some(0));
    assert!(info.output.contains("second_done"));
    assert_eq!(jobs.job_output(&second_id[..8]).unwrap().id, second_id);

    jobs.cancel("bg-1").unwrap();
    jobs.lookup("bg-1").unwrap().wait().await;
    assert!(jobs.running_snapshots().is_empty());
}
