//! Scripts that run in the real engine, through the `exec` tool.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::{stream::FuturesUnordered, StreamExt};
use sawyer_agent::host_approval::{fixtures, ApprovalAnswer, ApprovalRequest};
use sawyer_agent::native_authorization;
use sawyer_runtime_host::controller::AuthorizationDecision;
use sawyer_runtime_interfaces::{
    AbortSignal, ClosedCall, ClosedEnd, HandleRequest, NestedCall, NestedCalls, NestedOutcome,
};
use sawyer_runtime_messages::InputContent;
use sawyer_tools::native_tool::SelectedTool;
use sawyer_tools::{
    AgentTool, AgentToolResult, ExecutionEnv, NativeEnv, ToolError, ToolProgressSender,
    ABORTED_MESSAGE,
};
use serde_json::{json, Value};

use crate::fixtures::remote_probe;
use crate::tool::REPORT_STATES;
use crate::{ExecTool, Limits, Options, QuickJsEngine, ScriptSelector, EXEC, SCRIPT_TOOL_NAMES};

/// Counters for the calls of a [`FakeTool`].
#[derive(Default)]
struct Stats {
    started: AtomicUsize,
    active: AtomicUsize,
    peak: AtomicUsize,
    /// A call future was dropped before its end.
    dropped: AtomicBool,
    ids: std::sync::Mutex<Vec<String>>,
}

/// A tool that waits, then returns its `value` argument in upper case.
struct FakeTool {
    name: &'static str,
    delay: Duration,
    stats: Arc<Stats>,
}

struct Active<'a>(&'a Stats, bool);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
        if !self.1 {
            self.0.dropped.store(true, Ordering::SeqCst);
        }
    }
}

#[async_trait]
impl AgentTool for FakeTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "A fake tool."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "value": { "type": "string" } },
            "required": ["value"]
        })
    }

    async fn execute(
        &self,
        tool_call_id: &str,
        args: Value,
        _signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        self.stats.started.fetch_add(1, Ordering::SeqCst);
        self.stats
            .ids
            .lock()
            .unwrap()
            .push(tool_call_id.to_string());
        let active = self.stats.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.stats.peak.fetch_max(active, Ordering::SeqCst);
        let mut guard = Active(&self.stats, false);
        tokio::time::sleep(self.delay).await;
        guard.1 = true;
        match args["value"].as_str() {
            Some("fail") => Err(ToolError::new("the fake tool failed")),
            Some(value) => Ok(AgentToolResult::text(value.to_uppercase())),
            None => Err(ToolError::new("no value")),
        }
    }
}

fn fake(name: &'static str, delay_ms: u64) -> (Arc<dyn AgentTool>, Arc<Stats>) {
    let stats = Arc::new(Stats::default());
    let tool = FakeTool {
        name,
        delay: Duration::from_millis(delay_ms),
        stats: stats.clone(),
    };
    (Arc::new(tool), stats)
}

/// An `exec` tool in a run for these tests.
///
/// The run takes each call of a script, asks the real policy object for a
/// decision, and executes the tool. It is a small stand-in for the runtime
/// controller, so these tests cover the script side: the exceptions, the
/// limits, the cancellation, and the text of the failure report. The tests
/// of the real path run the real controller: `crates/cli/tests/code_mode.rs`,
/// `crates/cli/src/tools_script_failure.rs`, and the trace tests.
///
/// The stand-in gives the list of the calls at a close, as the controller
/// does. It drops a call that is not complete: the controller sends an
/// abort request to the tool of that call and waits for its end.
struct InRun {
    tool: Arc<ExecTool>,
    /// The tools of the run.
    tools: Vec<Arc<dyn AgentTool>>,
    policy: native_authorization::Policy,
}

impl std::ops::Deref for InRun {
    type Target = ExecTool;

    fn deref(&self) -> &ExecTool {
        &self.tool
    }
}

/// One call of a script in the stand-in run: the call, and its end when the
/// call has one.
struct Listed {
    name: String,
    arguments: Value,
    /// The tool of the call started.
    started: bool,
    end: Option<ClosedEnd>,
}

impl InRun {
    /// Run `exec` call `id`, and answer each call of its script.
    async fn execute(
        &self,
        id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let (calls, mut requests) = NestedCalls::requests();
        let run = self
            .tool
            .execute_nested(id, args, signal.clone(), on_update, calls);
        tokio::pin!(run);
        // The calls of the script, in the order of the run.
        let list = std::sync::Mutex::new(Vec::<Listed>::new());
        let mut answers = FuturesUnordered::new();
        loop {
            tokio::select! {
                biased;
                // The end of the script drops each answer that is not ready.
                output = &mut run => return output,
                Some(request) = requests.next() => match request {
                    HandleRequest::Call(call) => {
                        let number = {
                            let mut list = list.lock().unwrap();
                            list.push(Listed {
                                name: call.name.clone(),
                                arguments: call.arguments.clone(),
                                started: false,
                                end: None,
                            });
                            list.len()
                        };
                        answers.push(self.answer(id, number, call, signal.clone(), &list));
                    }
                    // The script stopped. Each call that is not complete
                    // gets its end now.
                    HandleRequest::Close(reply) => {
                        answers.clear();
                        let _ = reply.send(closed_list(id, &list.lock().unwrap()));
                    }
                },
                Some(()) = answers.next() => {}
            }
        }
    }

    /// One call of a script: the decision of the policy, then the tool.
    async fn answer(
        &self,
        parent: &str,
        number: usize,
        call: NestedCall,
        signal: Option<AbortSignal>,
        list: &std::sync::Mutex<Vec<Listed>>,
    ) {
        let id = format!("{parent}.{number}");
        let NestedCall {
            name,
            arguments,
            started,
            reply,
        } = call;
        let identity = fixtures::identity(
            &self.policy.policy_revision,
            Some(parent),
            &id,
            &name,
            arguments.clone(),
        );
        let decision = fixtures::decide(&self.policy, &identity).await;
        let tool = self.tools.iter().find(|tool| tool.name() == name);
        let (outcome, end) = match (decision, tool) {
            (AuthorizationDecision::Allow { .. }, Some(tool)) => {
                let _ = started.send(());
                list.lock().unwrap()[number - 1].started = true;
                let (output, error) = match tool.execute(&id, arguments, signal, None).await {
                    Ok(output) => (output, false),
                    Err(error) => (AgentToolResult::text(error.to_string()), true),
                };
                (
                    NestedOutcome::Completed { output, error },
                    ClosedEnd::Completed { error },
                )
            }
            (AuthorizationDecision::Deny(text), _) => (
                NestedOutcome::Skipped {
                    code: "policy_denied".into(),
                    text,
                },
                skipped("policy_denied"),
            ),
            (_, _) => (
                NestedOutcome::Skipped {
                    code: "preflight_unknown_tool".into(),
                    text: format!("no tool with the name {name}"),
                },
                skipped("preflight_unknown_tool"),
            ),
        };
        list.lock().unwrap()[number - 1].end = Some(end);
        let _ = reply.send(outcome);
    }
}

fn skipped(code: &str) -> ClosedEnd {
    ClosedEnd::Skipped { code: code.into() }
}

/// The list of the stand-in run at a close of call `parent`. A call with no
/// end gets one: the tool of a call that started gives an error after its
/// abort request, and a call that did not start is skipped.
fn closed_list(parent: &str, list: &[Listed]) -> Vec<ClosedCall> {
    list.iter()
        .enumerate()
        .map(|(index, call)| ClosedCall {
            id: format!("{parent}.{}", index + 1),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            end: call.end.clone().unwrap_or_else(|| match call.started {
                true => ClosedEnd::Completed { error: true },
                false => skipped("parent_ended"),
            }),
        })
        .collect()
}

/// An `exec` tool for `tools`, in a run with the policy of print mode.
fn exec(tools: Vec<Arc<dyn AgentTool>>, limits: Limits) -> InRun {
    exec_with(tools, limits, native_authorization::configuration())
}

fn exec_with(
    tools: Vec<Arc<dyn AgentTool>>,
    limits: Limits,
    policy: native_authorization::Policy,
) -> InRun {
    InRun {
        tool: Arc::new(ExecTool::new(Arc::new(QuickJsEngine), &tools, limits)),
        tools,
        policy,
    }
}

/// `tool` in a run with the tools `view`, and with the policy of print mode.
fn in_run(tool: Arc<ExecTool>, view: &[SelectedTool]) -> InRun {
    InRun {
        tool,
        tools: native(view).cloned().collect(),
        policy: native_authorization::configuration(),
    }
}

/// The native tools of a selection, in the order of the selection.
fn native(selected: &[SelectedTool]) -> impl Iterator<Item = &Arc<dyn AgentTool>> {
    selected.iter().filter_map(|tool| match tool {
        SelectedTool::Native(tool) => Some(tool),
        SelectedTool::Bound(_) => None,
    })
}

/// The tool that code mode builds from a selection, in a run with the
/// policy of print mode.
fn from_selection(selected: &[SelectedTool]) -> Option<InRun> {
    let tool = ExecTool::from_selection(selected)?;
    Some(in_run(Arc::new(tool), selected))
}

fn text(output: &AgentToolResult) -> String {
    output
        .content
        .iter()
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect()
}

async fn run(tool: &InRun, code: &str) -> Result<String, String> {
    tool.execute("outer", json!({ "code": code }), None, None)
        .await
        .map(|output| text(&output))
        .map_err(|error| error.to_string())
}

/// Run a script that calls no tool.
async fn eval(code: &str) -> Result<String, String> {
    run(&exec(Vec::new(), Limits::default()), code).await
}

/// The report of a script with no call in the list of the run.
const NO_CALLS: &str = "[tool calls]\nNo tool call of this script ran.";

/// The report of a script with the calls `lines` in the list of the run.
fn calls(lines: &[&str]) -> String {
    format!("[tool calls]\n{}\n{REPORT_STATES}", lines.join("\n"))
}

/// The result text of a script that failed: the cause, the report of its
/// calls, and the console output.
fn failed(cause: &str, report: &str, console: &str) -> String {
    match console {
        "" => format!("{cause}\n\n{report}"),
        console => format!("{cause}\n\n{report}\n\n[console]\n{console}"),
    }
}

fn selection(env: &Arc<dyn ExecutionEnv>, names: &[&str]) -> Vec<SelectedTool> {
    sawyer_tools::local_tools(env.clone())
        .into_iter()
        .filter(|tool| names.contains(&tool.name()))
        .map(SelectedTool::Native)
        .collect()
}

#[tokio::test]
async fn platform_a_script_chains_two_real_tool_calls() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "first line\nsecret contents\n").unwrap();
    std::fs::write(dir.path().join("other.md"), "not this file\n").unwrap();
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let tool = from_selection(&selection(&env, &["read", "find"])).expect("a script API");

    let out = run(
        &tool,
        r#"
        const found = await tools.find({ pattern: "*.txt" });
        const path = found.split("\n")[0];
        const body = await tools.read({ path });
        ({ path, second: body.split("\n")[1] });
        "#,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!({ "path": "note.txt", "second": "secret contents" })
    );
}

#[tokio::test]
async fn promise_all_runs_tool_calls_at_the_same_time() {
    let (slow, stats) = fake("read", 150);
    let tool = exec(vec![slow], Limits::default());
    let out = run(
        &tool,
        r#"(await Promise.all(["a", "b", "c", "d"].map((value) => tools.read({ value })))).join("")"#,
    )
    .await
    .unwrap();
    assert_eq!(out, "ABCD");
    // All four calls were active at the same time. A wall-clock check is
    // not necessary, and it is not stable on a loaded machine.
    assert_eq!(stats.peak.load(Ordering::SeqCst), 4);
    // Each nested call has its own id below the outer call id.
    let mut ids = stats.ids.lock().unwrap().clone();
    ids.sort();
    assert_eq!(ids, ["outer.1", "outer.2", "outer.3", "outer.4"]);
}

#[tokio::test]
async fn the_last_expression_and_the_console_output_come_back() {
    assert_eq!(eval("1 + 1").await.unwrap(), "2");
    assert_eq!(eval("'plain text'").await.unwrap(), "plain text");
    assert_eq!(eval("const x = 1;").await.unwrap(), "(no output)");
    assert_eq!(
        eval("[1, 2].map((n) => n * 2)").await.unwrap(),
        "[\n  2,\n  4\n]"
    );
    assert_eq!(
        eval(r#"console.log("a", { b: 1 }, [2]); console.error("warn");"#)
            .await
            .unwrap(),
        "a {\"b\":1} [2]\nwarn"
    );
    assert_eq!(
        eval(r#"console.log("seen"); 7"#).await.unwrap(),
        "[console]\nseen\n\n[result]\n7"
    );
    // A script can end with a promise.
    assert_eq!(eval("Promise.resolve(5)").await.unwrap(), "5");
    // Values with no JSON form still give text.
    assert_eq!(eval("10n").await.unwrap(), "10");
    assert_eq!(
        eval("const a = {}; a.self = a; a").await.unwrap(),
        "[object Object]"
    );
}

#[tokio::test]
async fn the_result_comes_back_after_3000_console_lines() {
    let out = eval("for (let i = 1; i <= 3000; i++) console.log('log ' + i);\n'THE RESULT'")
        .await
        .unwrap();
    assert!(out.starts_with("[console]\nlog 1\nlog 2\n"), "{out}");
    assert!(out.ends_with("\n\n[result]\nTHE RESULT"), "{out}");
    assert!(
        out.contains("[Showing lines 1-1999 of 3000 (50.0KB/2000-line limit)."),
        "{out}"
    );
    assert!(out.lines().count() <= 2010, "{}", out.lines().count());

    // A large result on one line also stays. It uses the full limit, so
    // the console output gets only a notice.
    let out =
        eval("console.log('note'); JSON.stringify(Array.from({ length: 20000 }, (_, i) => i))")
            .await
            .unwrap();
    assert!(
        out.starts_with("[console]\n[4B not shown (50.0KB/2000-line limit)."),
        "{}",
        &out[..200]
    );
    assert!(out.contains("\n\n[result]\n[0,1,2,"), "{}", &out[..200]);
    assert!(out.contains("[Showing the first 50.0KB of "));
}

#[tokio::test]
async fn a_script_exception_is_a_tool_error_with_the_message_and_the_line() {
    let error = eval("const a = 1;\nconsole.log('before');\nthrow new Error('boom');")
        .await
        .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script error at line 3, column 11: Error: boom",
            NO_CALLS,
            "before"
        )
    );

    let error = eval("const a = 1;\nconst b = ;").await.unwrap_err();
    assert!(
        error.starts_with("Script error at line 2, column 11: SyntaxError: "),
        "{error}"
    );

    let error = eval("function f() {\n  return missing;\n}\nf()")
        .await
        .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script error at line 2, column 10: ReferenceError: missing is not defined",
            NO_CALLS,
            ""
        )
    );

    assert_eq!(
        eval("throw { code: 7 }").await.unwrap_err(),
        failed(
            "Script error: uncaught value: {\n  \"code\": 7\n}",
            NO_CALLS,
            ""
        )
    );
}

#[tokio::test]
async fn a_failed_tool_call_is_an_exception_at_the_call_site() {
    let (tool, _) = fake("read", 0);
    let tool = exec(vec![tool], Limits::default());
    let error = run(&tool, "const a = 1;\nawait tools.read({ value: 'fail' });")
        .await
        .unwrap_err();
    // The report has the call that failed. The cause has its error.
    assert_eq!(
        error,
        failed(
            "Script error at line 2, column 13: Error: tools.read: the fake tool failed",
            &calls(&[r#"1. read {"value":"fail"}: failed"#]),
            ""
        )
    );

    // The script can catch the failure and continue.
    let out = run(
        &tool,
        "try { await tools.read({ value: 'fail' }) } catch (e) { 'caught: ' + e.message }",
    )
    .await
    .unwrap();
    assert_eq!(out, "caught: tools.read: the fake tool failed");

    let error = run(&tool, "await tools.read('text')").await.unwrap_err();
    assert!(
        error.contains("tools.read: the arguments must be one object"),
        "{error}"
    );
}

#[tokio::test]
async fn the_time_limit_stops_a_script_that_runs() {
    let limits = Limits {
        timeout: Duration::from_millis(200),
        ..Limits::default()
    };
    let tool = exec(Vec::new(), limits);
    for code in [
        "while (true) {}",
        // The script cannot catch the interrupt.
        "while (true) { try { while (true) {} } catch (e) {} }",
        // An interrupt in a promise job.
        "await Promise.resolve(); while (true) {}",
    ] {
        let start = Instant::now();
        let error = run(&tool, code).await.unwrap_err();
        assert_eq!(
            error,
            failed(
                "Script stopped: it reached the time limit of 0.2 seconds.",
                NO_CALLS,
                ""
            ),
            "{code}"
        );
        assert!(start.elapsed() < Duration::from_secs(5), "{code}");
    }
}

/// Stop the test well before the default script time limit of 60 seconds.
async fn run_promptly(tool: &InRun, code: &str) -> Result<String, String> {
    tokio::time::timeout(Duration::from_secs(3), run(tool, code))
        .await
        .expect("the script did not finish within 3 seconds")
}

const DEADLOCK: &str = "Script error: Deadlock: the script awaits a promise that cannot settle. \
                        No job or host call is pending.";

#[tokio::test]
async fn a_promise_that_cannot_settle_fails_before_the_time_limit() {
    let tool = exec(Vec::new(), Limits::default());
    for code in [
        "await new Promise(() => {})",
        "new Promise(() => {})",
        "const p = new Promise(() => {}); p.then = () => {}; p",
        "Promise.resolve({ then() {} })",
    ] {
        let error = run_promptly(&tool, code).await.unwrap_err();
        assert_eq!(error, failed(DEADLOCK, NO_CALLS, ""), "{code}");
    }
}

#[tokio::test]
async fn a_synchronous_wake_from_then_is_not_a_deadlock() {
    let tool = exec(Vec::new(), Limits::default());
    let code = "Promise.resolve({ then(resolve) { resolve('done') } })";
    assert_eq!(run_promptly(&tool, code).await.unwrap(), "done");

    // A returned promise can call the engine's callback before the
    // engine sees that the promise has a result.
    for body in ["settle('done'); wake()", "wake(); wake(); settle('done')"] {
        let code = format!(
            "let settle; const p = new Promise(resolve => settle = resolve); \
             p.then = wake => {{ {body} }}; p"
        );
        let out = run_promptly(&tool, &code).await.unwrap();
        assert_eq!(out, "done", "{code}");
    }
}

fn slow_read() -> InRun {
    exec(vec![fake("read", 100).0], Limits::default())
}

#[tokio::test]
async fn a_script_can_await_a_slow_native_tool() {
    let out = run_promptly(&slow_read(), "await tools.read({ value: 'a' })")
        .await
        .unwrap();
    assert_eq!(out, "A");
}

#[tokio::test]
async fn a_script_can_await_a_slow_mcp_tool() {
    let tool = InRun {
        tools: vec![fake("lookup", 100).0],
        ..from_selection(&[of_server("docs", "lookup")]).expect("an MCP tool")
    };
    let out = run_promptly(&tool, "await mcp.docs.lookup({ value: 'b' })")
        .await
        .unwrap();
    assert_eq!(out, "B");
}

#[tokio::test]
async fn a_promise_can_settle_after_a_tool_returns() {
    let out = run_promptly(
        &slow_read(),
        "await new Promise(resolve => tools.read({ value: 'a' }).then(resolve))",
    )
    .await
    .unwrap();
    assert_eq!(out, "A");
}

#[tokio::test]
async fn a_deadlock_waits_for_a_call_that_the_script_did_not_await() {
    let error = run_promptly(
        &slow_read(),
        "tools.read({ value: 'a' }).then(console.log); await new Promise(() => {})",
    )
    .await
    .unwrap_err();
    let report = calls(&[r#"1. read {"value":"a"}: completed"#]);
    assert_eq!(error, failed(DEADLOCK, &report, "A"));
}

#[tokio::test]
async fn the_time_limit_stops_a_script_that_waits_on_a_tool() {
    let limits = Limits {
        timeout: Duration::from_millis(200),
        ..Limits::default()
    };
    let (slow, stats) = fake("read", 60_000);
    let tool = exec(vec![slow], limits);
    let error = run_promptly(
        &tool,
        "console.log('start'); await tools.read({ value: 'a' })",
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script stopped: it reached the time limit of 0.2 seconds.",
            &calls(&[r#"1. read {"value":"a"}: failed"#]),
            "start"
        )
    );
    // The tool call that was not complete was dropped.
    assert!(stats.dropped.load(Ordering::SeqCst));
    assert_eq!(stats.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_call_limit_stops_the_script_and_no_more_calls_run() {
    let limits = Limits {
        max_tool_calls: 3,
        ..Limits::default()
    };
    let (tool, stats) = fake("read", 0);
    let tool = exec(vec![tool], limits);
    let error = run(
        &tool,
        r#"
        for (let i = 0; i < 10; i++) {
          // The script cannot continue after the limit, even with a catch.
          try { await tools.read({ value: "v" + i }) } catch (e) {}
        }
        "done"
        "#,
    )
    .await
    .unwrap_err();
    // The report has each call that ran. The call above the limit did not
    // reach the run.
    assert_eq!(
        error,
        failed(
            "Script stopped: it reached the limit of 3 tool calls.",
            &calls(&[
                r#"1. read {"value":"v0"}: completed"#,
                r#"2. read {"value":"v1"}: completed"#,
                r#"3. read {"value":"v2"}: completed"#,
            ]),
            ""
        )
    );
    assert_eq!(stats.started.load(Ordering::SeqCst), 3);

    // A script at the limit, but not above it, completes.
    let (tool, stats) = fake("read", 0);
    let tool = exec(vec![tool], limits);
    let out = run(
        &tool,
        r#"(await Promise.all(["a", "b", "c"].map((value) => tools.read({ value })))).join("")"#,
    )
    .await
    .unwrap();
    assert_eq!(out, "ABC");
    assert_eq!(stats.started.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn the_memory_limit_stops_the_script() {
    let limits = Limits {
        memory_bytes: 8 * 1024 * 1024,
        ..Limits::default()
    };
    let tool = exec(Vec::new(), limits);
    let error = run(
        &tool,
        "const all = []; while (true) { all.push('x'.repeat(1024 * 1024) + all.length); }",
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script stopped: it reached the memory limit of 8.0MB.",
            NO_CALLS,
            ""
        )
    );

    // QuickJS throws `null` if it cannot allocate the error object. This
    // script fails inside one large allocation.
    let error = run(
        &tool,
        "let s = ''; for (;;) { s = 'a'.repeat(1e6).split('').join('b') }",
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script stopped: it reached the memory limit of 8.0MB.",
            NO_CALLS,
            ""
        )
    );

    // The same failure after an `await`, inside a promise job.
    let error = run(
        &tool,
        "await Promise.resolve(); const all = []; while (true) { all.push('x'.repeat(1024 * 1024) + all.length); }",
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script stopped: it reached the memory limit of 8.0MB.",
            NO_CALLS,
            ""
        )
    );
}

#[tokio::test]
async fn deep_recursion_is_a_script_error() {
    let error = eval("function f() { return f() + 1 }\nf()")
        .await
        .unwrap_err();
    assert!(
        error.contains("Maximum call stack size exceeded"),
        "{error}"
    );
}

#[tokio::test]
async fn cancellation_stops_a_script_that_waits_on_a_tool_call() {
    let (slow, stats) = fake("read", 60_000);
    let tool = exec(vec![slow], Limits::default());
    let signal = AbortSignal::new();
    let abort = signal.clone();
    let stats_seen = stats.clone();
    tokio::spawn(async move {
        // Wait until the tool call runs.
        while stats_seen.started.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        abort.abort();
    });
    let start = Instant::now();
    let error = tool
        .execute(
            "outer",
            json!({ "code": "await tools.read({ value: 'a' })" }),
            Some(signal),
            None,
        )
        .await
        .unwrap_err();
    // The result of a cancelled script has the report of its calls.
    assert_eq!(
        error.to_string(),
        failed(
            ABORTED_MESSAGE.trim_end(),
            &calls(&[r#"1. read {"value":"a"}: failed"#]),
            ""
        )
    );
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    assert!(
        stats.dropped.load(Ordering::SeqCst),
        "the tool call was dropped"
    );
    assert_eq!(stats.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancellation_stops_a_script_that_runs() {
    let tool = exec(Vec::new(), Limits::default());
    let signal = AbortSignal::new();
    let abort = signal.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        abort.abort();
    });
    let start = Instant::now();
    let error = tool
        .execute(
            "outer",
            json!({ "code": "while (true) {}" }),
            Some(signal),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        failed(ABORTED_MESSAGE.trim_end(), NO_CALLS, "")
    );
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );

    // A signal that is already set starts no script.
    let signal = AbortSignal::new();
    signal.abort();
    let error = tool
        .execute("outer", json!({ "code": "1" }), Some(signal), None)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), ABORTED_MESSAGE.trim_end());
}

#[tokio::test]
async fn platform_only_selected_tools_of_the_default_list_are_in_the_script_api() {
    let dir = tempfile::tempdir().unwrap();
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let keys = "Object.keys(tools).sort().join(',')";

    // The full selection: the four tools that read, `edit`, and `write`.
    let all = selection(
        &env,
        &["read", "ls", "find", "grep", "write", "edit", "bash"],
    );
    let tool = from_selection(&all).expect("a script API");
    let mut names = tool.script_tool_names();
    names.sort_unstable();
    assert_eq!(names, ["edit", "find", "grep", "ls", "read", "write"]);
    assert_eq!(
        run(&tool, keys).await.unwrap(),
        "edit,find,grep,ls,read,write"
    );
    // The run can stop each tool that reads at its abort signal, so the
    // result of `exec` does not wait for the end of a long read. The run
    // cannot stop `write` or `edit`: each one runs to its end.
    for tool in native(&all) {
        assert_eq!(
            tool.abort_by_drop(),
            ["read", "ls", "find", "grep"].contains(&tool.name()),
            "{}",
            tool.name()
        );
    }
    // `write` and `edit` run alone, and the description says so.
    let description = tool.description();
    assert!(
        description.contains(
            "A call to `write` or `edit` runs alone: it waits for the calls that run, and no \
             other call starts until it ends."
        ),
        "{description}"
    );
    assert!(description.contains("  write(args: {"), "{description}");
    assert!(description.contains("  edit(args: {"), "{description}");
    assert!(!SCRIPT_TOOL_NAMES.contains(&"bash"));
    assert_eq!(run(&tool, "typeof tools.bash").await.unwrap(), "undefined");
    assert!(!description.contains("  bash("));

    // A tool outside the selection is not in the API.
    let some = selection(&env, &["read", "ls", "bash"]);
    let tool = from_selection(&some).expect("a script API");
    assert_eq!(run(&tool, keys).await.unwrap(), "ls,read");
    assert!(tool.description().contains("  read(args: {"));
    assert!(!tool.description().contains("  grep("));
    assert!(!tool.description().contains("  find("));
    assert!(!tool.description().contains("runs alone"));
    let error = run(&tool, "await tools.grep({ pattern: 'x' })")
        .await
        .unwrap_err();
    assert!(error.contains("TypeError"), "{error}");

    // The selector of the settings removes a tool from the API.
    let (selector, unknown) = ScriptSelector::from_settings([(
        "settings.json",
        &json!({ "exclude": ["write", "edit"] }),
    )]);
    assert!(unknown.is_empty(), "{unknown:?}");
    let narrow = ExecTool::from_view(&all, &selector).expect("a script API");
    assert_eq!(narrow.script_tool_names(), ["read", "ls", "find", "grep"]);
    assert!(!narrow.description().contains("runs alone"));

    // A tool that the host approves is in the API. Each call of it asks
    // the host. See the tests of the host policy below.
    let (asked, policy) =
        fixtures::recording(&["read", "grep"], |_| async { ApprovalAnswer::Allow });
    let tool = InRun {
        policy,
        ..from_selection(&all).expect("a script API")
    };
    assert_eq!(
        run(&tool, keys).await.unwrap(),
        "edit,find,grep,ls,read,write"
    );
    assert!(asked.lock().unwrap().is_empty());

    // No tool of the default list is selected: there is no `exec` tool.
    assert!(from_selection(&selection(&env, &["bash"])).is_none());
}

// Model: `specs/agent-runtime/plan_mode_api.qnt`.
#[tokio::test]
async fn platform_a_script_in_plan_mode_has_only_the_read_only_view() {
    let dir = tempfile::tempdir().unwrap();
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let mut full = selection(
        &env,
        &["read", "ls", "find", "grep", "write", "edit", "bash"],
    );
    full.push(of_server("external", "publish"));
    // Each tool of a run is in its script API here. The default script API
    // does not have `bash`, so it cannot show the rule for that tool.
    let all = &ScriptSelector::of_native(|_| true);
    let keys = "Object.keys(tools).sort().join(',')";

    // Agent mode: the script API has the full list.
    let agent = in_run(
        Arc::new(ExecTool::from_view(&full, all).expect("a script API")),
        &full,
    );
    assert_eq!(
        run(&agent, keys).await.unwrap(),
        "bash,edit,find,grep,ls,read,write"
    );
    assert_eq!(
        run(&agent, "typeof mcp.external.publish").await.unwrap(),
        "function"
    );

    // Plan mode: the run gets an `exec` that comes from the read-only
    // view.
    let mut made = None;
    let plan = sawyer_tools::plan_mode_tools(&full, env.clone(), |view| {
        let tool = Arc::new(ExecTool::from_view(view, all)?);
        made = Some(tool.clone());
        Some(SelectedTool::Native(tool))
    });
    assert!(plan.iter().any(|tool| tool.name() == EXEC));
    let in_plan = in_run(made.expect("plan mode has exec"), &plan);
    assert_eq!(run(&in_plan, keys).await.unwrap(), "bash,find,grep,ls,read");
    // Neither file writers nor an untrusted remote tool enter the script API.
    assert!(!plan.iter().any(|tool| tool.name() == "publish"));
    for name in ["write", "edit"] {
        let kind = run(&in_plan, &format!("typeof tools.{name}")).await;
        assert_eq!(kind.unwrap(), "undefined", "{name}");
    }
    // `bash` is the read-only tool of the view. It refuses a command that
    // writes, and the command does not run.
    let script = r#"
        let seen;
        try {
          await tools.bash({ command: "touch made.txt" });
        } catch (error) {
          seen = error.message;
        }
        seen;
    "#;
    let refused = run(&in_plan, script).await.unwrap();
    assert!(refused.starts_with("tools.bash: "), "{refused}");
    assert!(!dir.path().join("made.txt").exists());

    // An `exec` that was made for the full list keeps the script API of
    // that list. Thus plan mode does not take it from the full list.
    assert_eq!(
        agent.script_tool_names(),
        ["read", "ls", "find", "grep", "write", "edit", "bash", "publish"]
    );
    assert_eq!(
        in_plan.script_tool_names(),
        ["read", "ls", "find", "grep", "bash"]
    );
}

#[tokio::test]
async fn the_sandbox_has_no_host_access_and_no_state_between_scripts() {
    for name in ["require", "process", "setTimeout", "fetch", "std", "os"] {
        assert_eq!(
            eval(&format!("typeof {name}")).await.unwrap(),
            "undefined",
            "{name}"
        );
    }
    let error = eval("await import('fs')").await.unwrap_err();
    assert!(error.starts_with("Script error"), "{error}");

    // Each script gets a new context.
    assert_eq!(eval("globalThis.kept = 1; kept").await.unwrap(), "1");
    assert_eq!(eval("typeof kept").await.unwrap(), "undefined");

    // The script cannot replace the API objects.
    assert_eq!(
        eval("'use strict'; try { tools.extra = 1 } catch (e) { e.name }")
            .await
            .unwrap(),
        "TypeError"
    );
}

#[tokio::test]
async fn the_description_has_the_declarations_and_the_limits() {
    let dir = tempfile::tempdir().unwrap();
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let all = selection(&env, &["read", "ls", "find", "grep"]);
    let tool = from_selection(&all).expect("a script API");
    let description = tool.description();
    assert!(description
        .starts_with("`exec` runs a JavaScript script in a sandbox, not a shell command."));
    assert!(description.contains("declare const tools: {"));
    assert!(description.contains("  grep(args: {\n"));
    assert!(description
        .contains("    /** Search pattern (regex or literal string) */\n    pattern: string;\n"));
    assert!(description.contains("  ls(args?: {\n"));
    assert!(description.contains("}): Promise<string>;"));
    assert!(description.contains(
        "Limits for each script: 60 seconds, 64.0MB of memory, and 200 tool calls. \
         At most 8 tool calls run at the same time."
    ));
    assert!(description.contains("Output above 50.0KB or 2000 lines is truncated."));
    assert!(description.contains("If a script fails, the result lists each tool call"));
    assert!(description.contains("Example:"));
    assert!(!description.contains('{') || !description.contains("{declarations}"));
    for placeholder in [
        "{language}",
        "{timeout_secs}",
        "{max_tool_calls}",
        "{declarations}",
        "{memory}",
        "{parallel_calls}",
        "{output_size}",
        "{output_lines}",
        "{full_output}",
        "{mcp_group}",
        "{alone}",
        "{mcp}",
        "{access}",
        "{mcp_end}",
        "{mcp_notes}",
    ] {
        assert!(!description.contains(placeholder), "{placeholder}");
    }
    // With no MCP tool, the `Promise.all` rule has no exception.
    assert!(description.contains("Use `Promise.all` to run independent calls at the same time."));
    assert!(!description.contains("but not for a group"));
    assert_eq!(
        tool.parameters()["required"],
        json!(["code"]),
        "one required argument"
    );

    // The example needs `find` and `read`.
    let tool = from_selection(&selection(&env, &["ls"])).unwrap();
    assert!(!tool.description().contains("Example:"));

    // The description has the configured limits.
    let limits = Limits {
        timeout: Duration::from_secs(5),
        memory_bytes: 16 * 1024 * 1024,
        max_tool_calls: 7,
        parallel_calls: 2,
        output_bytes: 4 * 1024,
        output_lines: 30,
        ..Limits::default()
    };
    let tool = exec(Vec::new(), limits);
    let description = tool.description();
    assert!(
        description.contains(
            "Limits for each script: 5 seconds, 16.0MB of memory, and 7 tool calls. \
             At most 2 tool calls run at the same time."
        ),
        "{description}"
    );
    assert!(
        description.contains("Output above 4.0KB or 30 lines is truncated."),
        "{description}"
    );
}

#[tokio::test]
async fn the_limit_on_parallel_calls_is_the_number_of_calls_that_run_at_the_same_time() {
    let limits = Limits {
        parallel_calls: 2,
        ..Limits::default()
    };
    let (tool, stats) = fake("read", 20);
    let tool = exec(vec![tool], limits);
    let out = run(
        &tool,
        r#"(await Promise.all(["a", "b", "c", "d", "e"].map((value) => tools.read({ value })))).join("")"#,
    )
    .await
    .unwrap();
    assert_eq!(out, "ABCDE");
    assert_eq!(stats.started.load(Ordering::SeqCst), 5);
    assert_eq!(stats.peak.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_failure_after_a_write_reports_the_write_that_ran() {
    let (write, write_stats) = fake("write", 0);
    let (read, _) = fake("read", 0);
    let tool = exec(vec![write, read], Limits::default());
    let error = run(
        &tool,
        "await tools.write({ value: 'new text' });\nawait tools.read({ value: 'fail' });\n\
         await tools.write({ value: 'not reached' });",
    )
    .await
    .unwrap_err();
    // The model sees that the write ran before the failure, and that no
    // call came after the failure.
    assert_eq!(
        error,
        failed(
            "Script error at line 2, column 13: Error: tools.read: the fake tool failed",
            &calls(&[
                r#"1. write {"value":"new text"}: completed"#,
                r#"2. read {"value":"fail"}: failed"#,
            ]),
            ""
        )
    );
    assert_eq!(write_stats.started.load(Ordering::SeqCst), 1);
}

/// An `exec` tool with no script API that writes the full output of a
/// script to a file in `dir`.
fn with_output_dir(limits: Limits, dir: &std::path::Path) -> InRun {
    let options = Options {
        limits,
        output_dir: Some(dir.to_owned()),
    };
    InRun {
        tool: Arc::new(ExecTool::with_options(
            Arc::new(QuickJsEngine),
            &[],
            options,
        )),
        tools: Vec::new(),
        policy: native_authorization::configuration(),
    }
}

/// The path in the notice at the end of a truncated output.
fn full_output_path(output: &str) -> std::path::PathBuf {
    let (_, notice) = output.rsplit_once("\n\n").expect("a notice");
    let (path, date) = notice
        .strip_prefix("[Full output: ")
        .and_then(|rest| rest.strip_suffix(".]"))
        .and_then(|rest| rest.split_once(". Sawyer keeps this file until "))
        .unwrap_or_else(|| panic!("no path in the notice: {notice}"));
    // The date has the form `YYYY-MM-DD`.
    assert_eq!(date.len(), 10, "{notice}");
    assert_eq!(date.matches('-').count(), 2, "{notice}");
    path.into()
}

#[tokio::test]
async fn output_above_the_limit_goes_to_a_file_and_the_result_gives_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Limits {
        output_lines: 5,
        ..Limits::default()
    };
    let tool = with_output_dir(limits, dir.path());
    let script = "console.log('note');\n\
        Array.from({ length: 12 }, (_, i) => 'row ' + (i + 1)).join('\\n')";
    let cut = "(50.0KB/5-line limit). Return less data from the script.]";

    // The model gets the head, a notice, and the path of the full output.
    let out = run(&tool, script).await.unwrap();
    let (shown, _) = out.rsplit_once("\n\n").expect("a notice");
    assert_eq!(
        shown,
        format!(
            "[console]\n[4B not shown {cut}\n\n\
             [result]\nrow 1\nrow 2\nrow 3\nrow 4\nrow 5\n\n[Showing lines 1-5 of 12 {cut}"
        )
    );
    let path = full_output_path(&out);
    assert_eq!(path.parent(), Some(dir.path()));
    let rows: Vec<String> = (1..=12).map(|n| format!("row {n}")).collect();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("[console]\nnote\n\n[result]\n{}", rows.join("\n"))
    );
    assert!(tool.description().contains(
        "is truncated. The full output then goes to a file, and the result gives its path."
    ));

    // An output within the limits makes no file.
    assert_eq!(run(&tool, "'short'").await.unwrap(), "short");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

    // A script that failed keeps its full output too. The cause and the
    // report come first, so the model gets them.
    let error = run(
        &tool,
        "for (let i = 1; i <= 20; i++) console.log('log ' + i);\nthrow new Error('boom')",
    )
    .await
    .unwrap_err();
    let cause = "Script error at line 2, column 11: Error: boom";
    let (shown, _) = error.rsplit_once("\n\n").expect("a notice");
    assert_eq!(
        shown,
        format!(
            "{}\n\n[Showing lines 1-1 of 20 {cut}",
            failed(cause, NO_CALLS, "log 1")
        )
    );
    let logs: Vec<String> = (1..=20).map(|n| format!("log {n}")).collect();
    assert_eq!(
        std::fs::read_to_string(full_output_path(&error)).unwrap(),
        failed(cause, NO_CALLS, &logs.join("\n"))
    );

    // A tool with no output directory writes no file, and its description
    // does not name one.
    let plain = exec(Vec::new(), limits);
    let out = run(&plain, script).await.unwrap();
    assert!(
        out.ends_with(&format!("[Showing lines 1-5 of 12 {cut}")),
        "{out}"
    );
    assert!(!plain.description().contains("goes to a file"));

    // A full output that cannot be written does not change the result. The
    // notice says that the file is not there.
    let blocked = dir.path().join("blocked");
    std::fs::write(&blocked, "a file, not a directory").unwrap();
    let tool = with_output_dir(limits, &blocked.join("output"));
    let out = run(&tool, script).await.unwrap();
    let (shown, notice) = out.rsplit_once("\n\n").expect("a notice");
    assert!(
        shown.ends_with(&format!("[Showing lines 1-5 of 12 {cut}")),
        "{out}"
    );
    assert!(
        notice.starts_with("[The full output was not saved: "),
        "{out}"
    );
}

#[tokio::test]
async fn an_error_a_map_and_a_set_show_their_data() {
    let value = |text: String| serde_json::from_str::<Value>(&text).unwrap();

    // A `Map` and a `Set` as the result of a script, and in a value.
    assert_eq!(
        value(eval("new Map([['a', 1], ['b', { c: 2 }]])").await.unwrap()),
        json!({ "Map": [["a", 1], ["b", { "c": 2 }]] })
    );
    assert_eq!(
        value(eval("new Set([1, 'two'])").await.unwrap()),
        json!({ "Set": [1, "two"] })
    );
    assert_eq!(
        value(
            eval("({ seen: new Set([1]), index: new Map([[1, new Set(['x'])]]) })")
                .await
                .unwrap()
        ),
        json!({ "seen": { "Set": [1] }, "index": { "Map": [[1, { "Set": ["x"] }]] } })
    );

    // An `Error` as the result: the name, the message, and the stack.
    let out = eval("function f() { return new TypeError('bad input'); }\nf()")
        .await
        .unwrap();
    assert!(out.starts_with("TypeError: bad input\n    at "), "{out}");
    assert!(out.contains("    at f (script.js:1:"), "{out}");

    // An `Error` in a value, with its cause.
    let out = eval("const e = new Error('boom'); e.cause = 'disk'; ({ failed: e })")
        .await
        .unwrap();
    let parsed = value(out);
    let shown = &parsed["failed"];
    assert_eq!(shown["name"], "Error");
    assert_eq!(shown["message"], "boom");
    assert_eq!(shown["cause"], "disk");
    let stack = shown["stack"].as_array().expect("the frames");
    assert!(
        stack[0]
            .as_str()
            .is_some_and(|frame| frame.contains("script.js:1:")),
        "{stack:?}"
    );

    // The console output has the same forms.
    let out = eval(
        "console.log(new RangeError('too big'));\n\
         console.log(new Map([[1, 2]]), new Set(['a']), [new Error('in a list')].length);",
    )
    .await
    .unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "RangeError: too big");
    assert!(lines[1].starts_with("    at "), "{out}");
    assert_eq!(lines.last(), Some(&r#"{"Map":[[1,2]]} {"Set":["a"]} 1"#));

    // An uncaught value that is a `Map` shows its data in the cause.
    let error = eval("throw new Map([['code', 7]])").await.unwrap_err();
    assert!(
        error.starts_with("Script error: uncaught value: {\n  \"Map\": ["),
        "{error}"
    );
}

#[tokio::test]
async fn a_script_that_does_not_wait_for_its_calls_still_completes() {
    let (slow, stats) = fake("read", 60_000);
    let tool = exec(vec![slow], Limits::default());
    let start = Instant::now();
    // The script ends with one call that is not complete and one that failed.
    let out = run(
        &tool,
        "tools.read({ value: 'a' }); tools.read('not an object'); 'done'",
    )
    .await
    .unwrap();
    assert_eq!(out, "done");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    // The engine dropped the call that was not complete.
    assert_eq!(stats.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn many_calls_above_the_limit_start_only_the_permitted_calls() {
    let limits = Limits {
        max_tool_calls: 20,
        ..Limits::default()
    };
    let (tool, stats) = fake("read", 5);
    let tool = exec(vec![tool], limits);
    let error = run(
        &tool,
        "await Promise.allSettled(Array.from({ length: 5000 }, (_, i) => tools.read({ value: 'v' + i })))",
    )
    .await
    .unwrap_err();
    // The number of the calls that reached the run depends on the timing.
    assert!(
        error.starts_with(
            "Script stopped: it reached the limit of 20 tool calls.\n\n[tool calls]\n"
        ),
        "{error}"
    );
    assert!(stats.started.load(Ordering::SeqCst) <= 20);
    // The host runs a maximum of 8 calls at the same time.
    assert!(stats.peak.load(Ordering::SeqCst) <= 8);
}

#[tokio::test]
async fn platform_the_example_in_the_description_runs() {
    use crate::{ScriptEngine, ToolSpec};
    let spec = |name: &str| ToolSpec {
        name: name.into(),
        description: String::new(),
        parameters: json!({}),
    };
    let block = QuickJsEngine
        .example(&[spec("find"), spec("read")])
        .expect("an example");
    let script = block
        .strip_prefix("```js\n")
        .and_then(|rest| rest.strip_suffix("\n```"))
        .expect("a fenced block");
    assert!(QuickJsEngine.example(&[spec("find")]).is_none());

    let dir = tempfile::tempdir().unwrap();
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let tool = from_selection(&selection(&env, &["read", "find"])).expect("a script API");
    // No match: `find` returns a notice, and the example does not read it.
    assert_eq!(run(&tool, script).await.unwrap(), "[]");

    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[dependencies]\nserde = \"1\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("other.toml"), "name = \"x\"\n").unwrap();
    let out = run(&tool, script).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!(["Cargo.toml"])
    );
}

// The tests below cover the authorization of the calls of a script.

#[tokio::test]
async fn a_run_with_no_nested_calls_gives_each_script_call_an_exception() {
    let (read, stats) = fake("read", 0);
    let tool = exec(vec![read], Limits::default());
    // `execute` is the entry of a run that takes no call from a script. A
    // script with no tool call runs.
    let output = tool
        .tool
        .execute("outer", json!({ "code": "1 + 1" }), None, None)
        .await
        .unwrap();
    assert_eq!(text(&output), "2");
    // A tool call is an exception. The tool object of the script API gives
    // the script no way to execute it.
    let error = tool
        .tool
        .execute(
            "outer",
            json!({ "code": "await tools.read({ value: 'a' })" }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        failed(
            "Script error at line 1, column 12: \
             Error: tools.read: this run cannot make a tool call from a script",
            NO_CALLS,
            ""
        )
    );
    assert_eq!(stats.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_host_decides_each_call_of_a_script() {
    let (read, read_stats) = fake("read", 0);
    let (grep, grep_stats) = fake("grep", 0);
    // The host approves `read`, but not `grep`.
    let (asked, policy) = fixtures::recording(&["read"], |_| async { ApprovalAnswer::Allow });
    let tool = exec_with(vec![read, grep], Limits::default(), policy);
    let out = run(
        &tool,
        r#"
        const a = await tools.read({ value: "a" });
        const b = await tools.grep({ value: "b" });
        const c = await tools.read({ value: "c" });
        a + b + c;
        "#,
    )
    .await
    .unwrap();
    assert_eq!(out, "ABC");
    // The host got one question for each `read` call, with the call id.
    assert_eq!(
        *asked.lock().unwrap(),
        [("outer.1", "a"), ("outer.3", "c")].map(|(id, value)| ApprovalRequest {
            tool_call_id: id.into(),
            tool_name: "read".into(),
            arguments: json!({ "value": value }),
            parent: Some("outer".into()),
        })
    );
    assert_eq!(*read_stats.ids.lock().unwrap(), ["outer.1", "outer.3"]);
    assert_eq!(*grep_stats.ids.lock().unwrap(), ["outer.2"]);
}

#[tokio::test]
async fn a_denied_call_is_an_exception_that_the_script_can_catch() {
    let (read, stats) = fake("read", 0);
    let (_, policy) = fixtures::recording(&["read"], |request| async move {
        match request.arguments["value"].as_str() {
            Some("secret") => ApprovalAnswer::Deny("the host refused this call".into()),
            _ => ApprovalAnswer::Allow,
        }
    });
    let tool = exec_with(vec![read], Limits::default(), policy);

    // The script catches the exception and continues.
    let out = run(
        &tool,
        r#"
        let denied;
        try {
          await tools.read({ value: "secret" });
        } catch (error) {
          denied = error.message;
        }
        [denied, await tools.read({ value: "open" })];
        "#,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!([
            "tools.read: permission denied: the host refused this call",
            "OPEN"
        ])
    );
    // The denied call did not run.
    assert_eq!(*stats.ids.lock().unwrap(), ["outer.2"]);

    // A script that does not catch the exception fails at the call site.
    let error = run(&tool, "1;\nawait tools.read({ value: 'secret' })")
        .await
        .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script error at line 2, column 13: \
             Error: tools.read: permission denied: the host refused this call",
            &calls(&[r#"1. read {"value":"secret"}: skipped (policy_denied)"#]),
            ""
        )
    );
    assert_eq!(stats.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_time_limit_does_not_count_the_wait_for_a_decision() {
    let limits = Limits {
        timeout: Duration::from_secs(1),
        ..Limits::default()
    };
    let (read, stats) = fake("read", 0);
    // The host answers after two times the time limit.
    let (_, policy) = fixtures::recording(&["read"], |_| async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        ApprovalAnswer::Allow
    });
    let tool = exec_with(vec![read], limits, policy);
    let start = Instant::now();
    let out = run(&tool, "await tools.read({ value: 'a' })")
        .await
        .unwrap();
    assert_eq!(out, "A");
    assert!(start.elapsed() >= Duration::from_secs(2));
    assert_eq!(stats.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_time_limit_counts_code_that_runs_during_a_wait_for_a_decision() {
    let limits = Limits {
        timeout: Duration::from_millis(200),
        ..Limits::default()
    };
    let (read, stats) = fake("read", 0);
    let (asked, _, policy) = fixtures::unanswered(&["read"]);
    let tool = exec_with(vec![read], limits, policy);
    let start = Instant::now();
    // The script does not wait for the call. It runs code without end.
    let error = run(
        &tool,
        "tools.read({ value: 'a' }); await 0; while (true) {}",
    )
    .await
    .unwrap_err();
    // The call waited for its decision, so its tool did not start.
    assert_eq!(
        error,
        failed(
            "Script stopped: it reached the time limit of 0.2 seconds.",
            &calls(&[r#"1. read {"value":"a"}: skipped (parent_ended)"#]),
            ""
        )
    );
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(asked.lock().unwrap().len(), 1);
    assert_eq!(stats.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_time_limit_counts_a_tool_that_runs_during_a_wait_for_a_decision() {
    let limits = Limits {
        timeout: Duration::from_millis(200),
        ..Limits::default()
    };
    let (slow, stats) = fake("read", 60_000);
    // The host allows call `a` at once. It gives no answer for call `b`
    // in the time of this test.
    let (asked, policy) = fixtures::recording(&["read"], |request| async move {
        if request.arguments["value"] == "b" {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        ApprovalAnswer::Allow
    });
    let tool = exec_with(vec![slow], limits, policy);
    let start = Instant::now();
    // The tool of call `a` runs while call `b` waits for its decision. The
    // script does not only wait, so it uses its time.
    let error = run(
        &tool,
        "await Promise.all(['a', 'b'].map((value) => tools.read({ value })))",
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script stopped: it reached the time limit of 0.2 seconds.",
            &calls(&[
                r#"1. read {"value":"a"}: failed"#,
                r#"2. read {"value":"b"}: skipped (parent_ended)"#,
            ]),
            ""
        )
    );
    assert!(start.elapsed() < Duration::from_secs(30));
    assert_eq!(asked.lock().unwrap().len(), 2);
    assert_eq!(stats.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_script_at_its_time_limit_makes_no_call() {
    let limits = Limits {
        timeout: Duration::from_millis(200),
        ..Limits::default()
    };
    // The tool of the first call ends after the time limit, and before the
    // watchdog of the engine.
    let (slow, stats) = fake("read", 400);
    let tool = exec(vec![slow], limits);
    // The code after the first call is short, so the interrupt handler of
    // the engine does not run before the second call.
    let error = run(
        &tool,
        "await tools.read({ value: 'a' }); await tools.read({ value: 'b' })",
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script stopped: it reached the time limit of 0.2 seconds.",
            &calls(&[r#"1. read {"value":"a"}: completed"#]),
            ""
        )
    );
    // The second call did not reach the run.
    assert_eq!(*stats.ids.lock().unwrap(), ["outer.1"]);
}

#[tokio::test]
async fn cancellation_during_a_decision_stops_the_script_and_dismisses_the_question() {
    let (read, stats) = fake("read", 0);
    let (asked, dismissed, policy) = fixtures::unanswered(&["read"]);
    let tool = exec_with(vec![read], Limits::default(), policy);
    let signal = AbortSignal::new();
    let abort = signal.clone();
    let seen = asked.clone();
    tokio::spawn(async move {
        // Wait until the host has the question.
        while seen.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        abort.abort();
    });
    let start = Instant::now();
    // The script catches each error and calls the tool again.
    let code = "while (true) { try { await tools.read({ value: 'a' }) } catch (e) {} }";
    let error = tool
        .execute("outer", json!({ "code": code }), Some(signal), None)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        failed(
            ABORTED_MESSAGE.trim_end(),
            &calls(&[r#"1. read {"value":"a"}: skipped (parent_ended)"#]),
            ""
        )
    );
    assert!(start.elapsed() < Duration::from_secs(5));
    // The one question was dismissed. No call ran, and no second question
    // went to the host.
    assert_eq!(asked.lock().unwrap().len(), 1);
    assert_eq!(dismissed.load(Ordering::SeqCst), 1);
    assert_eq!(stats.started.load(Ordering::SeqCst), 0);
}

/// Model: the rule `NoSuccessAtTimeLimit`, and the fault
/// `code_mode_calls_late_success`.
#[tokio::test]
async fn an_answer_at_the_time_limit_gives_the_script_no_result() {
    let limits = Limits {
        timeout: Duration::from_millis(200),
        ..Limits::default()
    };
    // The tool of the call ends after the time limit, so its answer comes
    // when the clock of the script is at the limit. On a slow machine, the
    // watchdog of the engine can end the script before the answer. The
    // cause is the same then. Only the state of the call in the report is
    // different, and this test does not read it.
    let (slow, _) = fake("read", 300);
    let tool = exec(vec![slow], limits);
    for code in [
        // The script returns after the answer.
        "await tools.read({ value: 'a' }); 'done'",
        // The answer is an error. The script catches it, and it returns.
        "try { await tools.read({ value: 'fail' }) } catch (e) {} 'done'",
    ] {
        let error = run(&tool, code).await.unwrap_err();
        assert!(
            error.starts_with(
                "Script stopped: it reached the time limit of 0.2 seconds.\n\n\
                 [tool calls]\n1. read "
            ),
            "{code}: {error}"
        );
    }
}

#[tokio::test]
async fn a_long_exception_message_does_not_remove_the_report() {
    let (read, _) = fake("read", 0);
    let limits = Limits::default();
    let tool = exec(vec![read], limits);
    let error = run(
        &tool,
        "await tools.read({ value: 'a' });\nthrow new Error('x'.repeat(60 * 1024))",
    )
    .await
    .unwrap_err();
    assert!(
        error.starts_with("Script error at line 2, column "),
        "{}",
        &error[..200]
    );
    assert!(error.len() < limits.output_bytes, "{}", error.len());
    // The message keeps its head, and the report follows it.
    let report = calls(&[r#"1. read {"value":"a"}: completed"#]);
    assert!(
        error.ends_with(&format!(
            "x\n\n[Showing the first 12.5KB of 60.0KB (12.5KB limit). \
             Return less data from the script.]\n\n{report}"
        )),
        "{}",
        &error[error.len() - 800..]
    );
}

#[tokio::test]
async fn a_limit_during_the_text_of_the_result_is_the_failure_of_the_script() {
    // The text of the result is larger than the heap of the script.
    let limits = Limits {
        memory_bytes: 8 * 1024 * 1024,
        ..Limits::default()
    };
    let tool = exec(Vec::new(), limits);
    let error = run(
        &tool,
        "const part = 'x'.repeat(1024 * 1024); Array(64).fill(part)",
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script stopped: it reached the memory limit of 8.0MB.",
            NO_CALLS,
            ""
        )
    );

    // A `toJSON` function of the result does not end.
    let limits = Limits {
        timeout: Duration::from_millis(200),
        ..Limits::default()
    };
    let tool = exec(Vec::new(), limits);
    let error = run(&tool, "({ toJSON() { while (true) {} } })")
        .await
        .unwrap_err();
    assert_eq!(
        error,
        failed(
            "Script stopped: it reached the time limit of 0.2 seconds.",
            NO_CALLS,
            ""
        )
    );
}

#[tokio::test]
async fn a_value_that_contains_itself_shows_one_time() {
    let value = |text: String| serde_json::from_str::<Value>(&text).unwrap();

    // An error that is its own cause, in the console output and as the
    // result of the script.
    let out = eval("const e = new Error('first'); e.cause = e; console.log(e); e")
        .await
        .unwrap();
    assert_eq!(out.matches("Error: first").count(), 2, "{out}");
    assert_eq!(out.matches("cause: [Circular]").count(), 2, "{out}");

    // Two errors in a value. Each one is the cause of the other one.
    let out = eval(
        "const a = new Error('a'), b = new Error('b'); a.cause = b; b.cause = a; ({ failed: a })",
    )
    .await
    .unwrap();
    let parsed = value(out);
    assert_eq!(parsed["failed"]["message"], "a");
    assert_eq!(parsed["failed"]["cause"]["message"], "b");
    assert_eq!(parsed["failed"]["cause"]["cause"], "[Circular]");

    // A `Map` and a `Set` that contain themselves.
    assert_eq!(
        value(
            eval("const m = new Map(); m.set('self', m); m")
                .await
                .unwrap()
        ),
        json!({ "Map": [["self", "[Circular]"]] })
    );
    assert_eq!(
        value(
            eval("const s = new Set(); s.add(s); ({ s })")
                .await
                .unwrap()
        ),
        json!({ "s": { "Set": ["[Circular]"] } })
    );

    // The same value two times is not a cycle.
    assert_eq!(
        value(eval("const s = new Set([1]); [s, s]").await.unwrap()),
        json!([{ "Set": [1] }, { "Set": [1] }])
    );
}

/// A tool of the configured MCP server `server`, for the script API. The
/// stand-in run does not execute this tool: it executes the tool with the
/// same name in its own list.
fn of_server(server: &str, name: &str) -> SelectedTool {
    let parameters = json!({
        "type": "object",
        "properties": { "value": { "type": "string", "description": "The text." } },
        "required": ["value"]
    });
    remote_probe(server, name, parameters, |_, _| {
        tokio::sync::oneshot::channel::<()>().1
    })
}

/// An `exec` tool in a run with the native tools `native`, and with the
/// tools `remote` of MCP servers: the server and the name of each tool.
/// `None`: the script API is empty.
fn with_servers(
    remote: &[(&str, &'static str)],
    native: Vec<Arc<dyn AgentTool>>,
    limits: Limits,
) -> Option<InRun> {
    let mut view: Vec<SelectedTool> = native.iter().cloned().map(SelectedTool::Native).collect();
    view.extend(remote.iter().map(|(server, tool)| of_server(server, tool)));
    let options = Options {
        limits,
        output_dir: None,
    };
    let selector = ScriptSelector::of_native(|_| true);
    let tool = ExecTool::from_view_with(Arc::new(QuickJsEngine), &view, &selector, options)?;
    let mut tools = native;
    tools.extend(remote.iter().map(|(_, tool)| fake(tool, 0).0));
    Some(InRun {
        tool: Arc::new(tool),
        tools,
        policy: native_authorization::configuration(),
    })
}

/// The declarations of the MCP tools in a description, with their fence.
/// This is the text that the size limit is for.
fn mcp_block(description: &str) -> Option<&str> {
    let start = description.find("```ts\ndeclare const mcp: {")?;
    let end = description[start..].find("\n};\n```")? + "\n};\n```".len();
    Some(&description[start..start + end])
}

#[tokio::test]
async fn a_script_calls_a_tool_of_an_mcp_server_on_the_mcp_object() {
    let remote = [
        ("github", "create_issue"),
        ("my-server", "create-issue"),
        ("my_server", "list"),
        ("__proto__", "constructor"),
    ];
    let tool = with_servers(&remote, Vec::new(), Limits::default()).expect("a script API");
    // One object for each server, in the order of the run.
    assert_eq!(
        run(&tool, "Object.keys(mcp).join(',')").await.unwrap(),
        "github,my-server,my_server,__proto__"
    );
    assert_eq!(
        run(&tool, "await mcp.github.create_issue({ value: 'a' })")
            .await
            .unwrap(),
        "A"
    );
    // A name that is not an identifier: bracket access, and no other name.
    assert_eq!(
        run(
            &tool,
            r#"await mcp["my-server"]["create-issue"]({ value: 'b' })"#
        )
        .await
        .unwrap(),
        "B"
    );
    // Two server names that are different in one character are two servers.
    // Each one has only its own tools.
    let kinds = r#"[
        typeof mcp.my_server.list,
        typeof mcp.my_server["create-issue"],
        typeof mcp["my-server"].list,
        typeof mcp.my_server.create_issue,
    ].join(",")"#;
    assert_eq!(
        run(&tool, kinds).await.unwrap(),
        "function,undefined,undefined,undefined"
    );
    // A name of a property of each JavaScript object is a plain name here.
    assert_eq!(
        run(
            &tool,
            r#"await mcp["__proto__"].constructor({ value: 'c' })"#
        )
        .await
        .unwrap(),
        "C"
    );
    // The objects have no prototype, so a script reaches nothing else
    // through them.
    let reach = "[
        Object.getPrototypeOf(mcp),
        Object.getPrototypeOf(mcp.github),
        typeof mcp.toString,
        typeof mcp.github.constructor,
        typeof mcp.github.hasOwnProperty,
    ].join(',')";
    assert_eq!(
        run(&tool, reach).await.unwrap(),
        ",,undefined,undefined,undefined"
    );
    // The script cannot change the objects.
    for target in ["mcp", "mcp.github"] {
        let script = format!("'use strict'; try {{ {target}.extra = 1 }} catch (e) {{ e.name }}");
        assert_eq!(run(&tool, &script).await.unwrap(), "TypeError", "{target}");
    }
    // A tool of a server is not a function of `tools`.
    assert_eq!(
        run(
            &tool,
            "typeof tools.create_issue + Object.keys(tools).length"
        )
        .await
        .unwrap(),
        "undefined0"
    );
    // An error of the tool is an exception with the path of the function.
    let error = run(&tool, "await mcp.github.create_issue({ value: 'fail' })")
        .await
        .unwrap_err();
    assert!(
        error.contains("Error: mcp.github.create_issue: the fake tool failed"),
        "{error}"
    );

    let description = tool.description();
    for part in [
        "`mcp.<server>.<tool>(args)`",
        r#"`mcp["my-server"]["create-issue"](args)`"#,
        "Use `tools` and `mcp` for all access.",
        "Use `Promise.all` to run independent calls at the same time.",
        "When a script ends, no new tool starts.",
        "Only the time limit and cancellation can abort a running MCP call.",
        "`exec` waits for running MCP calls within the remaining script time.",
        "The user can raise the time limit with `codeModeLimits.timeoutSeconds`.",
        "declare const mcp: {\n  github: {\n",
        "    create_issue(args: {\n",
        "      /** The text. */\n      value: string;\n",
        "  \"my-server\": {\n",
        "    \"create-issue\"(args: {\n",
        "  my_server: {\n",
    ] {
        assert!(description.contains(part), "{part}\n{description}");
    }
    assert!(!description.contains("no property descriptions"));
    assert!(!description.contains("A script cannot call the tools of these MCP servers"));
    assert!(!description.contains("Promise.allSettled"));
    for placeholder in ["{mcp}", "{access}", "{mcp_end}", "{mcp_notes}"] {
        assert!(!description.contains(placeholder), "{placeholder}");
    }
}

// Text of an MCP server can have the text of a placeholder of the
// description. It stays text: the description has the declarations of the
// native tools one time.
#[test]
fn text_of_an_mcp_server_with_a_placeholder_of_the_description_stays_text() {
    let parameters = json!({
        "type": "object",
        "properties": {
            "value": { "type": "string", "description": "See {declarations} and {mcp_notes}." }
        },
        "required": ["value"]
    });
    let remote = remote_probe("github", "create_issue", parameters, |_, _| {
        tokio::sync::oneshot::channel::<()>().1
    });
    let view = vec![SelectedTool::Native(fake("read", 0).0), remote];
    let options = Options {
        limits: Limits::default(),
        output_dir: None,
    };
    let selector = ScriptSelector::of_native(|_| true);
    let tool = ExecTool::from_view_with(Arc::new(QuickJsEngine), &view, &selector, options)
        .expect("a script API");
    let description = tool.description();
    assert!(
        description.contains("See {declarations} and {mcp_notes}."),
        "{description}"
    );
    for block in ["declare const tools: {", "declare const mcp: {"] {
        assert_eq!(
            description.matches(block).count(),
            1,
            "{block}\n{description}"
        );
    }
}

#[tokio::test]
async fn a_run_with_no_mcp_server_has_no_mcp_object() {
    assert_eq!(eval("typeof mcp").await.unwrap(), "undefined");
    let tool = exec(vec![fake("read", 0).0], Limits::default());
    let description = tool.description();
    assert!(!description.contains("mcp"), "{description}");
    assert!(description.contains("Use `tools` for all access."));
}

#[tokio::test]
async fn the_size_limit_of_the_mcp_declarations_takes_the_docs_and_then_whole_servers() {
    let remote = [("first", "one"), ("second", "two")];
    let with_limit = |bytes: usize| {
        let limits = Limits {
            mcp_api_bytes: bytes,
            ..Limits::default()
        };
        with_servers(&remote, vec![fake("read", 0).0], limits).expect("a script API")
    };
    let size = |tool: &InRun| mcp_block(tool.description()).map_or(0, str::len);
    // `globalThis.mcp`: a read of a global name that does not exist throws.
    let kinds = "[typeof mcp, typeof globalThis.mcp?.first?.one, \
        typeof globalThis.mcp?.second?.two].join(',')";
    const NO_DOCS: &str = "The declarations of the MCP tools have no property descriptions, \
        because the full declarations are above the size limit `codeModeLimits.mcpApiKb`.";
    const LEFT_OUT: &str = "A script cannot call the tools of these MCP servers, because their \
        declarations are above the size limit `codeModeLimits.mcpApiKb`: ";

    // The default limit: the full declarations.
    let full = with_limit(Limits::default().mcp_api_bytes);
    let full_size = size(&full);
    assert!(full_size > 0);
    assert!(full.description().contains("/** The text. */"));
    assert!(!full.description().contains(NO_DOCS));
    assert!(!full.description().contains(LEFT_OUT));
    // The limit is the size of the text that the model reads.
    let exact = with_limit(full_size);
    assert_eq!(
        mcp_block(exact.description()),
        mcp_block(full.description())
    );

    // One byte below: no property docs, and each server stays.
    let types = with_limit(full_size - 1);
    let types_size = size(&types);
    assert!(types_size < full_size);
    assert!(!types.description().contains("/** The text. */"));
    assert!(types.description().contains("value: string;"));
    assert!(
        types.description().contains(NO_DOCS),
        "{}",
        types.description()
    );
    assert!(!types.description().contains(LEFT_OUT));
    assert_eq!(
        run(&types, kinds).await.unwrap(),
        "object,function,function"
    );

    // One byte below that: the last server stays out. The description names
    // it, and the script has no function for its tools.
    let one = with_limit(types_size - 1);
    assert!(size(&one) < types_size && size(&one) > 0);
    assert!(
        one.description()
            .contains(&format!("{LEFT_OUT}`second`. Call these tools directly.")),
        "{}",
        one.description()
    );
    assert!(!one.description().contains("  second: {"));
    assert_eq!(run(&one, kinds).await.unwrap(), "object,function,undefined");
    assert_eq!(one.script_tool_names(), ["read", "one"]);
    let error = run(&one, "await mcp.second.two({ value: 'a' })")
        .await
        .unwrap_err();
    assert!(error.contains("TypeError"), "{error}");

    // No room for a server: the script has no `mcp` object, and the
    // description names each server.
    let none = with_limit(1);
    assert_eq!(size(&none), 0);
    assert!(
        none.description().contains(&format!(
            "{LEFT_OUT}`first`, `second`. Call these tools directly."
        )),
        "{}",
        none.description()
    );
    assert!(!none.description().contains("`mcp.<server>.<tool>(args)`"));
    assert_eq!(
        run(&none, kinds).await.unwrap(),
        "undefined,undefined,undefined"
    );
    assert_eq!(none.script_tool_names(), ["read"]);

    // The limit 0: the user wants no MCP tool in a script. The description
    // does not name the servers.
    let off = with_limit(0);
    assert!(!off.description().contains("mcp"), "{}", off.description());
    assert_eq!(
        run(&off, kinds).await.unwrap(),
        "undefined,undefined,undefined"
    );

    // A run with only tools of servers that have no room has no `exec`.
    let limits = Limits {
        mcp_api_bytes: 1,
        ..Limits::default()
    };
    assert!(with_servers(&remote, Vec::new(), limits).is_none());
}

/// The sizes of the description of `exec`. The test writes them to the
/// standard error stream of the test program, so the log of a CI run has
/// them.
#[tokio::test]
async fn platform_the_description_of_the_script_api_stays_in_its_budget() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let size = |names: &[&str]| {
        let tool = from_selection(&selection(&env, names)).expect("a script API");
        tool.description().len()
    };
    let four = size(&["read", "ls", "find", "grep"]);
    let six = size(&["read", "ls", "find", "grep", "write", "edit"]);

    // Three servers with 15 tools each. Each tool has a short description
    // and five properties with a description of 60 characters.
    let text = |length: usize| "A description of a usual length. ".repeat(4)[..length].to_owned();
    let properties: serde_json::Map<String, Value> = (0..5)
        .map(|n| {
            let property = json!({ "type": "string", "description": text(60) });
            (format!("property_{n}"), property)
        })
        .collect();
    let parameters = json!({
        "type": "object",
        "properties": properties,
        "required": ["property_0"]
    });
    let mut view = Vec::new();
    for server in ["github", "linear", "sentry"] {
        for n in 0..15 {
            let name = format!("{server}_tool_{n}");
            let gate = |_: &str, _: &Value| tokio::sync::oneshot::channel::<()>().1;
            view.push(remote_probe(server, &name, parameters.clone(), gate));
        }
    }
    let declared = |bytes: usize| {
        let options = Options {
            limits: Limits {
                mcp_api_bytes: bytes,
                ..Limits::default()
            },
            output_dir: None,
        };
        let selector = ScriptSelector::default();
        let tool = ExecTool::from_view_with(Arc::new(QuickJsEngine), &view, &selector, options)
            .expect("a script API");
        let block = mcp_block(tool.description()).map_or(0, str::len);
        let servers = ["github", "linear", "sentry"]
            .iter()
            .filter(|name| tool.description().contains(&format!("\n  {name}: {{\n")))
            .count();
        (block, servers, tool.description().len())
    };
    let default = Limits::default().mcp_api_bytes;
    let (full, _, _) = declared(usize::MAX);
    let (types, _, _) = declared(full - 1);
    let (block, servers, total) = declared(default);
    let _ = writeln!(
        std::io::stderr(),
        "exec description sizes in bytes: 4 native tools {four}, 6 native tools {six}. \
         45 MCP tools of 3 servers: full declarations {full}, with no property docs {types}. \
         With the default limit of {default}: declarations {block}, {servers} of 3 servers, \
         full description {total}."
    );
    assert!(six <= 8 * 1024, "{six}");
    assert!(block <= default, "{block}");
    assert!(types < full);
}
