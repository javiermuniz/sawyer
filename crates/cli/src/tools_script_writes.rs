//! The tools `edit` and `write` in a script, on the real controller.
//!
//! The `exec` tool of the first tests has the default script API: it
//! comes from [`RunTools::new`], the entry of the binary. The tools are the
//! real tools of Sawyer, with real files.
//!
//! Model: `specs/agent-runtime/code_mode_calls.qnt`. The fixed runs of
//! `code_mode_calls_trace.qnt` replay the order of two `write` calls and the
//! stop at an unknown result on the real run, with a tool that the trace
//! controls: `crates/codemode/tests/quint_code_mode_calls.rs`. These tests
//! do not control the order of two scripts, so they do not check that order.
use super::script_failure::in_process_run::{run_scripts, Finished};
use super::script_failure::{assert_report_is_the_kernel_list, states, WaitTool};
use super::*;
use async_trait::async_trait;
use sawyer_agent::composition::NestedStatus;
use sawyer_agent::host_approval::{fixtures, ApprovalAnswer};
use sawyer_agent::native_authorization::Policy;
use sawyer_agent::ToolExecutionMode;
use sawyer_codemode::Limits;
use sawyer_runtime_interfaces::AbortSignal;
use sawyer_tools::{AgentToolResult, NativeEnv, ToolError, ToolProgressSender};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// The local tools of Sawyer in `dir`.
fn local(dir: &Path) -> Vec<SelectedTool> {
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir));
    sawyer_tools::local_tools(env)
        .into_iter()
        .map(SelectedTool::Native)
        .collect()
}

/// Run one `exec` call for each script of `scripts`, in one answer of
/// the model. `tools` are the tools of the run, with its `exec` tool.
async fn run(
    dir: &Path,
    tools: Vec<SelectedTool>,
    scripts: &[&str],
    policy: Option<Policy>,
) -> Finished {
    let bound = tools
        .into_iter()
        .map(|tool| tool.bind(ToolExecutionMode::Parallel))
        .collect();
    tokio::time::timeout(
        Duration::from_secs(120),
        run_scripts(dir, bound, scripts, policy, None),
    )
    .await
    .expect("the run ends")
}

/// As [`run`], with the local tools of Sawyer and the default script API.
async fn run_default(dir: &Path, scripts: &[&str], policy: Option<Policy>) -> Finished {
    let tools = RunTools::new(local(dir), Some(ScriptSelector::default())).agent();
    run(dir, tools, scripts, policy).await
}

#[tokio::test]
async fn platform_a_script_writes_a_file_and_edits_it() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
        await tools.write({ path: "notes.txt", content: "one\ntwo\n" });
        await tools.edit({ path: "notes.txt", edits: [{ oldText: "two", newText: "three" }] });
        await tools.read({ path: "notes.txt" });
    "#;
    let finished = run_default(dir.path(), &[script], None).await;
    let (text, is_error) = finished.script_result();
    assert!(!is_error, "{text}");
    assert!(text.contains("three"), "{text}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("notes.txt")).unwrap(),
        "one\nthree\n"
    );
    // Each call of the script is a nested call of the run.
    assert_eq!(
        states(&finished),
        [
            ("write", NestedStatus::Completed),
            ("edit", NestedStatus::Completed),
            ("read", NestedStatus::Completed)
        ]
    );
}

#[tokio::test]
async fn platform_a_denied_write_of_a_script_changes_no_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("kept.txt"), "old\n").unwrap();
    let (asked, policy) = fixtures::recording(&["write", "edit"], |_| async {
        ApprovalAnswer::Deny("the user keeps this file".into())
    });
    let script = r#"
        const seen = [];
        const calls = [
          () => tools.write({ path: "kept.txt", content: "new\n" }),
          () => tools.edit({ path: "kept.txt", edits: [{ oldText: "old", newText: "new" }] }),
          () => tools.write({ path: "made.txt", content: "new\n" }),
        ];
        for (const call of calls) {
          try {
            await call();
            seen.push("ran");
          } catch (error) {
            seen.push(error.message);
          }
        }
        seen.join("\n");
    "#;
    let finished = run_default(dir.path(), &[script], Some(policy)).await;
    let (text, is_error) = finished.script_result();
    assert!(!is_error, "{text}");
    // The script gets each refusal as an exception that it can catch.
    assert_eq!(
        text,
        "tools.write: permission denied: the user keeps this file\n\
         tools.edit: permission denied: the user keeps this file\n\
         tools.write: permission denied: the user keeps this file"
    );
    // The host got one question for each call, and no tool ran.
    assert_eq!(asked.lock().unwrap().len(), 3);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("kept.txt")).unwrap(),
        "old\n"
    );
    assert!(!dir.path().join("made.txt").exists());
    assert_eq!(
        states(&finished),
        [
            ("write", NestedStatus::Skipped),
            ("edit", NestedStatus::Skipped),
            ("write", NestedStatus::Skipped)
        ]
    );
}

/// The calls of a [`CountedTool`].
#[derive(Default)]
struct Counts {
    started: AtomicUsize,
    active: AtomicUsize,
    /// The highest number of calls that ran at the same time.
    peak: AtomicUsize,
}

/// A tool of a test that counts the calls that run at the same time.
struct CountedTool {
    name: &'static str,
    /// A call of this tool runs alone, as a call of `write`.
    alone: bool,
    counts: Arc<Counts>,
}

/// The time that a call of `alone` runs. A second call that starts in this
/// time raises the peak.
const ALONE_TIME: Duration = Duration::from_millis(40);
/// The longest wait of a call of `together` for a second call.
const TOGETHER_WAIT: Duration = Duration::from_secs(20);

#[async_trait]
impl AgentTool for CountedTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "Count the calls that run at the same time."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {}, "additionalProperties": false })
    }

    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        self.alone.then_some(ToolExecutionMode::Sequential)
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        _args: Value,
        _signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let counts = &self.counts;
        counts.started.fetch_add(1, Ordering::SeqCst);
        let active = counts.active.fetch_add(1, Ordering::SeqCst) + 1;
        counts.peak.fetch_max(active, Ordering::SeqCst);
        let result = if self.alone {
            tokio::time::sleep(ALONE_TIME).await;
            Ok(AgentToolResult::text("alone"))
        } else {
            // The call ends when a second call of this tool runs.
            let met = async {
                while counts.peak.load(Ordering::SeqCst) < 2 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            };
            match tokio::time::timeout(TOGETHER_WAIT, met).await {
                Ok(()) => Ok(AgentToolResult::text("met")),
                Err(_) => Err(ToolError::new("no second call ran at the same time")),
            }
        };
        counts.active.fetch_sub(1, Ordering::SeqCst);
        result
    }
}

/// The tool `name` of a test, with its counts.
fn counted(name: &'static str, alone: bool) -> (Arc<dyn AgentTool>, Arc<Counts>) {
    let counts = Arc::new(Counts::default());
    let tool = CountedTool {
        name,
        alone,
        counts: counts.clone(),
    };
    (Arc::new(tool), counts)
}

/// Two scripts in one answer of the model. The calls of a tool that reads
/// run at the same time, also the calls of two scripts. The calls of a tool
/// with the mode of `write` run one at a time, also the calls of two
/// scripts.
#[tokio::test]
async fn platform_the_writes_of_two_scripts_run_one_at_a_time_and_the_reads_run_together() {
    let dir = tempfile::tempdir().unwrap();
    let (together, together_counts) = counted("together", false);
    let (alone, alone_counts) = counted("alone", true);
    let tools = vec![SelectedTool::Native(together), SelectedTool::Native(alone)];
    let tools = RunTools::with_scripts(tools, |_| true, Arc::new(QuickJsEngine)).agent();
    // Each script makes one call that needs the call of the other script,
    // and then two calls at the same time that must run alone.
    let script = r#"
        const met = await tools.together({});
        const done = await Promise.all([tools.alone({}), tools.alone({})]);
        [met, ...done].join(",");
    "#;
    let finished = run(dir.path(), tools, &[script, script], None).await;
    assert_eq!(
        finished.script_results(),
        [
            ("met,alone,alone".to_owned(), false),
            ("met,alone,alone".to_owned(), false)
        ]
    );
    assert_eq!(together_counts.started.load(Ordering::SeqCst), 2);
    assert_eq!(together_counts.peak.load(Ordering::SeqCst), 2);
    assert_eq!(alone_counts.started.load(Ordering::SeqCst), 4);
    assert_eq!(alone_counts.peak.load(Ordering::SeqCst), 1);
}

/// The options of an `exec` tool with the time limit `timeout`.
fn with_timeout(timeout: Duration) -> Options {
    Options {
        limits: Limits {
            timeout,
            ..Limits::default()
        },
        output_dir: None,
    }
}

/// Two tools of a test. `slow` runs for [`SLOW_TIME`], and it does not read
/// its abort signal. `started` ends when a call of `slow` runs.
struct PacedTool {
    slow: bool,
    /// A call of `slow` started.
    started: Arc<std::sync::atomic::AtomicBool>,
    /// The file of the `write` that waits for the end of `slow`.
    late: std::path::PathBuf,
    /// That file was there at the end of a call of `slow`: the `write` did
    /// not wait.
    early: Arc<std::sync::atomic::AtomicBool>,
}

/// The time of one call of `slow`. It is three times the time limit of the
/// script that waits for it.
const SLOW_TIME: Duration = Duration::from_millis(1500);
const LIMIT_BESIDE_SLOW: Duration = Duration::from_millis(500);

#[async_trait]
impl AgentTool for PacedTool {
    fn name(&self) -> &str {
        if self.slow {
            "slow"
        } else {
            "started"
        }
    }

    fn description(&self) -> &str {
        "Run for a fixed time, or until that tool runs."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {}, "additionalProperties": false })
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        _args: Value,
        _signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        if self.slow {
            self.started.store(true, Ordering::SeqCst);
            tokio::time::sleep(SLOW_TIME).await;
            if self.late.exists() {
                self.early.store(true, Ordering::SeqCst);
            }
            return Ok(AgentToolResult::text("slow"));
        }
        let runs = async {
            while !self.started.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        match tokio::time::timeout(TOGETHER_WAIT, runs).await {
            Ok(()) => Ok(AgentToolResult::text("started")),
            Err(_) => Err(ToolError::new("the tool `slow` did not start")),
        }
    }
}

/// The clock of a script and a `write` that waits for its turn: the rule of
/// the time limit does not change.
///
/// The time limit does not count the time in which a script only waits for
/// the start of a call. A `write` waits while a different script works, and
/// that wait is such a time.
#[tokio::test]
async fn platform_the_time_limit_does_not_count_the_wait_of_a_write_for_a_different_script() {
    let dir = tempfile::tempdir().unwrap();
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let early = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut tools = local(dir.path());
    for slow in [true, false] {
        tools.push(SelectedTool::Native(Arc::new(PacedTool {
            slow,
            started: started.clone(),
            late: dir.path().join("late.txt"),
            early: early.clone(),
        })));
    }
    let tools = RunTools::with_scripts(tools, |_| true, Arc::new(QuickJsEngine))
        .with_options(with_timeout(LIMIT_BESIDE_SLOW))
        .agent();
    // The tool of the first script runs for longer than the time limit. The
    // run waits for its end, so the first call of the model is at work for
    // that time. The second script calls `write` while that tool runs.
    let works = "await tools.slow({})";
    let writes = r#"
        await tools.started({});
        await tools.write({ path: "late.txt", content: "written\n" });
    "#;
    let begin = std::time::Instant::now();
    let finished = run(dir.path(), tools, &[works, writes], None).await;
    assert!(begin.elapsed() >= SLOW_TIME);
    let results = finished.script_results();
    assert_eq!(results.len(), 2, "{results:?}");
    // The time limit counts the time of a tool of the script itself, so the
    // first script has the failure of the time limit.
    assert!(results[0].1, "{results:?}");
    assert!(
        results[0]
            .0
            .starts_with("Script stopped: it reached the time limit of 0.5 seconds."),
        "{results:?}"
    );
    // The `write` of the second script waited for the end of the first call
    // of the model: more than the time limit. Its file was not there at the
    // end of the tool `slow`. The script has no failure.
    assert!(
        !early.load(Ordering::SeqCst),
        "the `write` did not wait for the end of the first script"
    );
    assert!(!results[1].1, "{results:?}");
    assert!(results[1].0.contains("late.txt"), "{results:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("late.txt")).unwrap(),
        "written\n"
    );
}

/// A `write` waits for a tool of its own script. That tool uses the time of
/// the script, so the time limit ends the script. The `write` did not start,
/// and the report says so.
///
/// Model: `replayWriteWaitsTest` in `code_mode_calls_trace.qnt`.
#[tokio::test]
async fn platform_the_time_limit_counts_a_tool_of_the_script_while_its_write_waits() {
    let dir = tempfile::tempdir().unwrap();
    let mut tools = local(dir.path());
    tools.push(SelectedTool::Native(Arc::new(WaitTool)));
    let tools = RunTools::with_scripts(tools, |_| true, Arc::new(QuickJsEngine))
        .with_options(with_timeout(Duration::from_millis(300)))
        .agent();
    let script = r#"
        const wait = tools.wait({});
        await tools.write({ path: "never.txt", content: "not written\n" });
        await wait;
    "#;
    let finished = run(dir.path(), tools, &[script], None).await;
    let (text, is_error) = finished.script_result();
    assert!(is_error, "{text}");
    assert!(
        text.starts_with("Script stopped: it reached the time limit of 0.3 seconds.\n\n"),
        "{text}"
    );
    assert_eq!(
        states(&finished),
        [
            ("wait", NestedStatus::Failed),
            ("write", NestedStatus::Skipped)
        ]
    );
    assert_report_is_the_kernel_list(&text, &finished);
    assert!(!dir.path().join("never.txt").exists());
}

/// The real `write` gives an unknown result: the device takes no data after
/// the open. The script then makes one more call. The report shows the
/// `write` with the state `result unknown`, and it names that call as the
/// cause of the refusal of the later call.
///
/// Sawyer stops the run at the unknown result, so the session has no result
/// message. The test reads the result at the tool.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn platform_the_report_names_a_write_with_an_unknown_result_as_the_cause() {
    use super::script_failure::{recorded, Given};
    let dir = tempfile::tempdir().unwrap();
    let given = Given::default();
    let tools = RunTools::new(local(dir.path()), Some(ScriptSelector::default()))
        .agent()
        .into_iter()
        .map(|tool| match tool {
            SelectedTool::Native(tool) if tool.name() == EXEC => {
                SelectedTool::Native(recorded(tool, &given))
            }
            other => other,
        })
        .collect();
    let script = r#"
        try {
            await tools.write({ path: "/dev/full", content: "lost" });
        } catch (error) {
            console.log("caught: " + error.message);
        }
        await tools.write({ path: "later.txt", content: "not reached" });
    "#;
    run(dir.path(), tools, &[script], None).await;
    let text = given
        .lock()
        .unwrap()
        .clone()
        .expect("exec gave an error text");

    // The script got the unknown result as an exception, and it continued.
    assert!(
        text.contains("\n\n[console]\ncaught: tools.write: the result of the call is not known: "),
        "{text}"
    );
    for part in [
        "the write to /dev/full started and did not complete",
        "The content of the file is not known.",
    ] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    // The run refused the next call, and that refusal ended the script.
    let cause = text.lines().next().unwrap_or_default();
    assert!(
        cause.starts_with("Script error at line 7, column "),
        "{text}"
    );
    assert!(
        cause.ends_with(": Error: tools.write: an earlier call of this script has no known result"),
        "{text}"
    );
    assert!(!dir.path().join("later.txt").exists());
    // The list has the `write` with the unknown result, and it does not
    // have the call that the run refused. The text names the first call as
    // the cause.
    assert!(text.contains("\n\n[tool calls]\n1. write {"), "{text}");
    assert!(
        text.contains("}: result unknown\nA call with the state"),
        "{text}"
    );
    assert!(
        text.contains(
            "\nCall 1 has an unknown result, so an effect of such a call can exist. \
             After an unknown result, the run starts no call of the script."
        ),
        "{text}"
    );
}
