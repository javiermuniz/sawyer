//! The failure report and the full output file of a script, on the real
//! controller.
//!
//! A script of these tests calls a tool of the test. The default script API
//! does not have such a tool, so the `exec` tool comes from the
//! test-only entry [`RunTools::with_scripts`].
//!
//! The tool that writes is [`PutTool`], not the `write` tool of Sawyer. A
//! call of `write` runs alone, and these tests need calls that run beside
//! other calls. `tools_script_writes.rs` has the tests of the real `write`
//! and `edit`.
//!
//! Model: `specs/agent-runtime/code_mode_calls.qnt`, the rule
//! `ReportIsKernelList`. Each test compares the report that the model gets
//! with the list of the kernel in the result message of the `exec` call.
use super::*;
use async_trait::async_trait;
use futures::stream::{self, FuturesUnordered};
use futures::StreamExt;
use sawyer_agent::composition::{NestedStatus, NestedToolCall};
use sawyer_agent::ToolExecutionMode;
use sawyer_codemode::fixtures::RecordedTool;
use sawyer_codemode::{
    Failure, Limits, ScriptCall, ScriptClock, ScriptEngine, ScriptError, ScriptHost, ScriptOutput,
    ToolSpec,
};
use sawyer_runtime_interfaces::{
    AbortSignal, Tool, ToolCompletion, ToolDefinition, ToolEvent, ToolEventStream, ToolInvocation,
};
use sawyer_tools::{AgentToolResult, NativeEnv, ToolError, ToolProgressSender};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Semaphore;

#[allow(dead_code)]
#[path = "../tests/support/in_process_run.rs"]
pub(super) mod in_process_run;
use in_process_run::{run_bound, run_with, Finished};

/// A tool that writes a file in `dir`. It can run beside other calls.
struct PutTool {
    dir: PathBuf,
}

#[async_trait]
impl AgentTool for PutTool {
    fn name(&self) -> &str {
        "put"
    }

    fn description(&self) -> &str {
        "Write a file."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content": { "type": "string" }
            },
            "required": ["path", "content"],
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
        let path = args["path"].as_str().unwrap_or_default();
        let content = args["content"].as_str().unwrap_or_default();
        std::fs::write(self.dir.join(path), content)
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(AgentToolResult::text(format!("wrote {path}")))
    }
}

/// A tool that runs until its abort request. Then it gives an error.
pub(super) struct WaitTool;

#[async_trait]
impl AgentTool for WaitTool {
    fn name(&self) -> &str {
        "wait"
    }

    fn description(&self) -> &str {
        "Wait for the abort request."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {}, "additionalProperties": false })
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        _args: Value,
        signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        match signal {
            Some(signal) => signal.wait().await,
            None => std::future::pending().await,
        }
        Err(ToolError::new("the wait got its abort request"))
    }
}

/// Run `script` in a run with the local tools of `dir` and the tools `put`
/// and `wait`. Each tool of the run is in the script API.
async fn run_script(dir: &Path, options: Options, script: &str) -> Finished {
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir));
    let put: Arc<dyn AgentTool> = Arc::new(PutTool {
        dir: dir.to_owned(),
    });
    let wait: Arc<dyn AgentTool> = Arc::new(WaitTool);
    let tools: Vec<SelectedTool> = sawyer_tools::local_tools(env)
        .into_iter()
        .chain([put, wait])
        .map(SelectedTool::Native)
        .collect();
    let tools = RunTools::with_scripts(tools, |_| true, Arc::new(QuickJsEngine))
        .with_options(options)
        .agent();
    run_with(dir, tools, script, None, None).await
}

/// The tool and the state of each call in the list of the kernel.
pub(super) fn states(finished: &Finished) -> Vec<(&str, NestedStatus)> {
    finished
        .nested
        .iter()
        .map(|call| (call.tool_name.as_str(), call.status))
        .collect()
}

/// The report in `text` is the report of the list of the kernel.
pub(super) fn assert_report_is_the_kernel_list(text: &str, finished: &Finished) {
    let report = NestedToolCall::report(&finished.nested);
    assert!(
        text.contains(&format!(
            "\n\n[tool calls]\n{report}\nA call with the state"
        )),
        "the result:\n{text}\nthe list of the kernel:\n{report}"
    );
}

#[tokio::test]
async fn platform_a_failure_after_a_write_reports_the_write_that_ran() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
        await tools.put({ path: "out.txt", content: "new text" });
        await tools.read({ path: "missing.txt" });
        await tools.put({ path: "later.txt", content: "not reached" });
    "#;
    let finished = run_script(dir.path(), Options::default(), script).await;
    let (text, is_error) = finished.script_result();
    assert!(is_error, "{text}");
    // The cause names the call that failed, with its error.
    let cause = text.lines().next().unwrap_or_default();
    assert!(
        cause.starts_with("Script error at line 3, column "),
        "{text}"
    );
    assert!(cause.contains(": Error: tools.read: "), "{text}");

    // The write before the failure ran, and its effect stays. The write
    // after the failure did not start.
    let written = std::fs::read_to_string(dir.path().join("out.txt")).unwrap();
    assert_eq!(written.trim_end(), "new text");
    assert!(!dir.path().join("later.txt").exists());
    assert_eq!(
        states(&finished),
        [
            ("put", NestedStatus::Completed),
            ("read", NestedStatus::Failed)
        ]
    );
    assert_report_is_the_kernel_list(&text, &finished);
    assert!(
        text.contains("\n1. put {\"content\":\"new text\",\"path\":\"out.txt\"}: completed\n"),
        "{text}"
    );
    assert!(
        text.contains("\n2. read {\"path\":\"missing.txt\"}: failed\n"),
        "{text}"
    );
}

#[tokio::test]
async fn platform_a_timeout_during_a_tool_call_reports_the_call_that_ran() {
    let dir = tempfile::tempdir().unwrap();
    let options = Options {
        limits: Limits {
            timeout: Duration::from_secs(1),
            ..Limits::default()
        },
        output_dir: None,
    };
    let script = r#"
        await tools.put({ path: "out.txt", content: "kept" });
        await tools.wait({});
        await tools.put({ path: "later.txt", content: "not reached" });
    "#;
    let finished = tokio::time::timeout(
        Duration::from_secs(60),
        run_script(dir.path(), options, script),
    )
    .await
    .expect("the time limit ends the script");
    let (text, is_error) = finished.script_result();
    assert!(is_error, "{text}");
    assert!(
        text.starts_with("Script stopped: it reached the time limit of 1 seconds.\n\n"),
        "{text}"
    );
    // The run sent the abort request to the tool that ran, and the list has
    // the end of that tool. No call started after the time limit.
    assert_eq!(
        states(&finished),
        [
            ("put", NestedStatus::Completed),
            ("wait", NestedStatus::Failed)
        ]
    );
    assert_report_is_the_kernel_list(&text, &finished);
    assert!(text.contains(": completed\n2. wait {}: failed\n"), "{text}");
    assert!(dir.path().join("out.txt").exists());
    assert!(!dir.path().join("later.txt").exists());
}

#[tokio::test]
async fn platform_truncated_output_gives_the_path_of_the_full_output() {
    let dir = tempfile::tempdir().unwrap();
    let output_dir = dir.path().join("exec-output");
    let options = Options {
        limits: Limits {
            output_lines: 3,
            ..Limits::default()
        },
        output_dir: Some(output_dir.clone()),
    };
    let script = r#"["a", "b", "c", "d", "e"].join("\n")"#;
    let finished = run_script(dir.path(), options, script).await;
    let (text, is_error) = finished.script_result();
    assert!(!is_error, "{text}");
    let (shown, notice) = text.rsplit_once("\n\n").expect("a notice");
    assert_eq!(
        shown,
        "a\nb\nc\n\n[Showing lines 1-3 of 5 (50.0KB/3-line limit). \
         Return less data from the script.]"
    );
    let path = notice
        .strip_prefix("[Full output: ")
        .and_then(|rest| rest.split_once(". Sawyer keeps this file until "))
        .map(|(path, _)| Path::new(path))
        .unwrap_or_else(|| panic!("no path in the notice: {notice}"));
    // The id of the `exec` call is in the name of the file.
    assert_eq!(path.parent(), Some(output_dir.as_path()));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    assert!(name.ends_with("-tc1.txt"), "{name}");
    assert_eq!(std::fs::read_to_string(path).unwrap(), "a\nb\nc\nd\ne");
}

/// A tool that holds its call. The call ends when the test frees one call,
/// or at its abort request.
struct HoldTool {
    /// One permit ends one call.
    free: Arc<Semaphore>,
    /// The number of calls that started.
    started: AtomicUsize,
}

#[async_trait]
impl AgentTool for HoldTool {
    fn name(&self) -> &str {
        "hold"
    }

    fn description(&self) -> &str {
        "Hold the call."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "n": { "type": "integer" } },
            "required": ["n"],
            "additionalProperties": false
        })
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        _args: Value,
        signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let signal = signal.unwrap_or_default();
        tokio::select! {
            permit = self.free.acquire() => {
                if let Ok(permit) = permit {
                    permit.forget();
                }
                Ok(AgentToolResult::text("free"))
            }
            () = signal.wait() => Err(ToolError::new("the hold got its abort request")),
        }
    }
}

/// A script engine under the control of the test. It runs no script. It
/// makes one call of `hold` for each place of `exec`, and one more call
/// that waits for a place. When the clock of the script is at the time
/// limit, it frees one call, so the last call gets a place.
///
/// The engine of Sawyer ends a script a short time after the time limit, so
/// a test with that engine depends on that short time. This engine does not
/// end by itself: it ends when the last call has its answer.
struct OneCallTooMany {
    /// One permit ends one call of `hold`.
    free: Arc<Semaphore>,
    /// The answer that the last call got.
    last: Mutex<Option<Result<String, String>>>,
}

#[async_trait]
impl ScriptEngine for OneCallTooMany {
    fn language(&self) -> &'static str {
        "test"
    }

    fn declarations(&self, _tools: &[ToolSpec]) -> String {
        String::new()
    }

    fn server_declarations(
        &self,
        servers: &[sawyer_codemode::ServerSpec],
        _max_bytes: usize,
    ) -> sawyer_codemode::ServerDeclarations {
        sawyer_codemode::ServerDeclarations::with_no_text(servers)
    }

    fn example(&self, _tools: &[ToolSpec]) -> Option<String> {
        None
    }

    async fn run(
        &self,
        _source: &str,
        _api: &sawyer_codemode::ScriptApi,
        limits: Limits,
        clock: ScriptClock,
        host: Arc<dyn ScriptHost>,
    ) -> Result<ScriptOutput, ScriptError> {
        let call = |number: usize| {
            let call = ScriptCall {
                number,
                name: "hold",
                args: json!({ "n": number }),
                clock: &clock,
            };
            let host = &host;
            async move { (number, host.call(call).await) }
        };
        let last = limits.parallel_calls + 1;
        // Each call before the last one takes a place at its first poll.
        let mut calls: FuturesUnordered<_> = (1..last).map(call).collect();
        assert!(futures::poll!(calls.next()).is_pending());
        // No place is free for the last call.
        calls.push(call(last));
        let mut tick = tokio::time::interval(Duration::from_millis(5));
        let mut freed = false;
        loop {
            tokio::select! {
                Some((number, answer)) = calls.next() => {
                    if number == last {
                        *self.last.lock().unwrap() = Some(answer);
                        break;
                    }
                }
                _ = tick.tick() => {
                    // The clock counts while a tool of the script runs. At
                    // the limit, one call ends and gives its place back.
                    if !freed && clock.elapsed() >= limits.timeout {
                        freed = true;
                        self.free.add_permits(1);
                    }
                }
            }
        }
        Err(ScriptError {
            failure: Failure::TimeLimit,
            console: String::new(),
        })
    }
}

/// A call waits for a place of `exec`, and the script reaches its time
/// limit during that wait. Then a place becomes free. The call does not go
/// to the run: the list of the kernel has no record for it.
///
/// Model: the rule `NoCallAfterTimeLimit`, and the fault
/// `code_mode_calls_queue_over_time`.
#[tokio::test]
async fn platform_a_call_that_waited_for_a_place_has_no_record_after_the_time_limit() {
    let dir = tempfile::tempdir().unwrap();
    let free = Arc::new(Semaphore::new(0));
    let hold = Arc::new(HoldTool {
        free: free.clone(),
        started: AtomicUsize::new(0),
    });
    let engine = Arc::new(OneCallTooMany {
        free,
        last: Mutex::new(None),
    });
    let limits = Limits {
        timeout: Duration::from_millis(200),
        ..Limits::default()
    };
    let places = limits.parallel_calls;
    let hold_tool: Arc<dyn AgentTool> = hold.clone();
    let exec: Arc<dyn AgentTool> = Arc::new(ExecTool::new(
        engine.clone(),
        std::slice::from_ref(&hold_tool),
        limits,
    ));
    let tools = vec![SelectedTool::Native(hold_tool), SelectedTool::Native(exec)];
    // Without the check after the wait for a place, the last call goes to
    // the run and holds. Then the script does not end, and this limit ends
    // the test. The limit is long: a slow machine does not reach it.
    let finished = tokio::time::timeout(
        Duration::from_secs(120),
        run_with(dir.path(), tools, "no script", None, None),
    )
    .await
    .expect("the last call got its answer from exec, so the script ended");

    assert_eq!(
        *engine.last.lock().unwrap(),
        Some(Err("the time limit was reached".to_owned()))
    );
    // The kernel has one record for each call that had a place, and no
    // record for the last call.
    let mut numbers: Vec<u64> = finished
        .nested
        .iter()
        .filter_map(|call| call.args["n"].as_u64())
        .collect();
    numbers.sort_unstable();
    let with_place: Vec<u64> = (1..=places as u64).collect();
    assert_eq!(numbers, with_place);
    assert_eq!(finished.nested.len(), places);
    assert!(hold.started.load(Ordering::SeqCst) <= places);
    // One call ended by itself. The close ended each other call.
    let completed = finished
        .nested
        .iter()
        .filter(|call| call.status == NestedStatus::Completed)
        .count();
    assert_eq!(completed, 1);

    let (text, is_error) = finished.script_result();
    assert!(is_error, "{text}");
    assert!(
        text.starts_with("Script stopped: it reached the time limit of 0.2 seconds.\n\n"),
        "{text}"
    );
    assert_report_is_the_kernel_list(&text, &finished);
}

/// The declaration of the tool `lost` for the script API. The run has the
/// tool [`LostTool`] for that name, so this tool does not run.
struct LostDeclaration;

#[async_trait]
impl AgentTool for LostDeclaration {
    fn name(&self) -> &str {
        "lost"
    }

    fn description(&self) -> &str {
        "Lose the result."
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
        Err(ToolError::new("the run has a different tool for this name"))
    }
}

/// A tool of the runtime with a result that is not known.
struct LostTool;

impl Tool for LostTool {
    fn definition(&self) -> ToolDefinition {
        let declaration = LostDeclaration;
        ToolDefinition {
            name: declaration.name().to_owned(),
            label: declaration.name().to_owned(),
            description: declaration.description().to_owned(),
            parameters: declaration.parameters(),
        }
    }

    fn execute(&self, _invocation: ToolInvocation, _signal: AbortSignal) -> ToolEventStream<'_> {
        stream::once(async {
            ToolEvent::Complete(ToolCompletion::Uncertain {
                reason: "the test lost the result".to_owned(),
            })
        })
        .boxed()
    }
}

/// The error text that `exec` gave, if it gave one.
pub(super) type Given = Arc<Mutex<Option<String>>>;

/// `tool` with a record of its error text in `given`: see [`RecordedTool`].
pub(super) fn recorded(tool: Arc<dyn AgentTool>, given: &Given) -> Arc<dyn AgentTool> {
    let given = given.clone();
    Arc::new(RecordedTool::new(
        tool,
        move |_: &str, error: &ToolError| {
            *given.lock().unwrap() = Some(error.to_string());
        },
    ))
}

/// A tool of a script gives no known result, and the script then makes one
/// more call. The report has three different facts for the model: the call
/// with the unknown result can have an effect, the run refused the later
/// call, and that call did not run.
///
/// Model: `reportAfterUnknownTest` in `code_mode_calls.qnt`.
#[tokio::test]
async fn platform_the_report_names_the_call_with_an_unknown_result_as_the_cause() {
    let dir = tempfile::tempdir().unwrap();
    let declared: Arc<dyn AgentTool> = Arc::new(LostDeclaration);
    let put: Arc<dyn AgentTool> = Arc::new(PutTool {
        dir: dir.path().to_owned(),
    });
    let tools = vec![SelectedTool::Native(declared), SelectedTool::Native(put)];
    let tools = RunTools::with_scripts(tools, |_| true, Arc::new(QuickJsEngine)).agent();
    let given = Given::default();
    let lost: Arc<dyn Tool> = Arc::new(LostTool);
    let bound = tools
        .into_iter()
        .map(|tool| match tool {
            SelectedTool::Native(tool) if tool.name() == EXEC => {
                SelectedTool::Native(recorded(tool, &given))
            }
            other => other,
        })
        .map(|tool| {
            if tool.name() == "lost" {
                (lost.clone(), ToolExecutionMode::Parallel)
            } else {
                tool.bind(ToolExecutionMode::Parallel)
            }
        })
        .collect();
    let script = r#"
        try {
            await tools.lost({});
        } catch (error) {
            console.log("caught: " + error.message);
        }
        await tools.put({ path: "later.txt", content: "not reached" });
    "#;
    tokio::time::timeout(
        Duration::from_secs(120),
        run_bound(dir.path(), bound, script, None, None),
    )
    .await
    .expect("the run ends");
    let text = given
        .lock()
        .unwrap()
        .clone()
        .expect("exec gave an error text");

    // The script got the unknown result as an exception, and it continued.
    assert!(
        text.contains("\n\n[console]\ncaught: tools.lost: the result of the call is not known"),
        "{text}"
    );
    // The run refused the next call, and that refusal ended the script.
    let cause = text.lines().next().unwrap_or_default();
    assert!(
        cause.starts_with("Script error at line 7, column "),
        "{text}"
    );
    assert!(
        cause.ends_with(": Error: tools.put: an earlier call of this script has no known result"),
        "{text}"
    );
    assert!(!dir.path().join("later.txt").exists());
    // The list has the call with the unknown result, and it does not have
    // the call that the run refused. The text names the first call as the
    // cause.
    assert!(
        text.contains("\n\n[tool calls]\n1. lost {}: result unknown\nA call with the state"),
        "{text}"
    );
    assert!(
        text.contains(
            "\nCall 1 has an unknown result, so an effect of such a call can exist. \
             After an unknown result, the run starts no call of the script. \
             Thus a call with the state `skipped (nested_unknown)` did not run, \
             and each later call of the script is not in this list."
        ),
        "{text}"
    );
}

#[test]
fn the_full_output_of_a_script_goes_to_the_config_directory() {
    let limits = Limits {
        max_tool_calls: 5,
        ..Limits::default()
    };
    let options = code_mode_options(limits);
    assert_eq!(options.limits, limits);
    assert_eq!(
        options.output_dir,
        Some(crate::config::paths::config_dir().join("run-code-output"))
    );
}
