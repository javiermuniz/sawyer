//! `sawyer-codebench` compares Sawyer code mode with direct tool calls.
//!
//! The harness starts the `sawyer` binary for each task, one time with code
//! mode off and one time with code mode on. It changes nothing else. A
//! deterministic [`oracle`] grades each run. See the crate `README.md` for
//! the commands.
//!
//! - [`tasks`] has the tasks and their fixture workspaces.
//! - [`oracle`] checks the final answer and the final workspace.
//! - [`runner`] starts `sawyer` and reads its JSON events.
//! - [`report`] has the result records and the summary table.

pub mod oracle;
pub mod report;
mod rng;
pub mod runner;
pub mod tasks;

use oracle::{extract_answer, Failure};
use report::{arm_name, RunRecord};
use runner::{Finished, RunConfig, Sawyer, Transcript};
use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use tasks::Task;

/// The name of the results file in the output directory.
pub const RESULTS_FILE: &str = "results.jsonl";
/// The name of the summary file in the output directory.
pub const SUMMARY_FILE: &str = "summary.md";

/// One benchmark: the binary, the arms, the tasks, and the output directory.
#[derive(Clone, Debug)]
pub struct Options {
    /// The `sawyer` binary to measure.
    pub sawyer: PathBuf,
    /// The code mode values to run for each task, in run order.
    pub arms: Vec<bool>,
    pub tasks: Vec<Task>,
    /// The number of runs of each task and arm.
    pub repeat: u32,
    pub config: RunConfig,
    /// The directory for the results file and the summary file. The harness
    /// makes it. It must not have a results file.
    pub out_dir: PathBuf,
}

/// Run the benchmark and write the results file and the summary file.
///
/// The harness writes each record to the results file when its run ends, so
/// a stopped benchmark keeps its finished runs. One line for each run goes to
/// `progress`. An `Err` is a problem with the setup, not a failed run.
pub fn run_benchmark(
    options: &Options,
    progress: &mut dyn Write,
) -> Result<Vec<RunRecord>, String> {
    if let Some(option) = runner::owned_option(&options.config.sawyer_options) {
        return Err(format!(
            "the harness sets {option} itself. Remove it from the sawyer options."
        ));
    }
    // A fixture that cannot build stops the benchmark. Find that before the
    // first run uses the model.
    for task in &options.tasks {
        task.check_host()?;
    }
    let sawyer = Sawyer::probe(&options.sawyer)?;
    check_arms(&sawyer, &options.arms)?;
    check_model_source(&sawyer, &options.config)?;

    let io_error = |what: &str, error: std::io::Error| format!("could not {what}: {error}");
    std::fs::create_dir_all(&options.out_dir)
        .map_err(|error| io_error("make the output directory", error))?;
    let results_path = options.out_dir.join(RESULTS_FILE);
    // `create_new` refuses to write over the results of an earlier benchmark.
    let mut results = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(&results_path)
        .map_err(|error| io_error(&format!("make {}", results_path.display()), error))?;

    let total = options.repeat as usize * options.tasks.len() * options.arms.len();
    let mut records = Vec::with_capacity(total);
    for repetition in 1..=options.repeat {
        for task in &options.tasks {
            for &code_mode in &options.arms {
                let record = run_one(&sawyer, &options.config, task, code_mode, repetition)
                    .map_err(|error| io_error(&format!("run {}", task.id), error))?;
                let line = serde_json::to_string(&record)
                    .map_err(|error| format!("could not write a record: {error}"))?;
                writeln!(results, "{line}")
                    .and_then(|()| results.flush())
                    .map_err(|error| io_error("write the results file", error))?;
                records.push(record);
                let record = &records[records.len() - 1];
                // The progress output is not a result. A closed pipe must not
                // stop the benchmark.
                let _ = writeln!(
                    progress,
                    "[{}/{total}] {} code mode {}: {} ({} requests, {} input tokens, {} output tokens, {:.1} s)",
                    records.len(),
                    record.task,
                    arm_name(record.code_mode),
                    record.failure.as_deref().unwrap_or("pass"),
                    record.model_requests,
                    record.input_tokens,
                    record.output_tokens,
                    record.wall_time_ms as f64 / 1000.0,
                );
            }
        }
    }
    std::fs::write(
        options.out_dir.join(SUMMARY_FILE),
        report::summary(&records),
    )
    .map_err(|error| io_error("write the summary file", error))?;
    Ok(records)
}

/// A binary with no code mode can run only the arm with code mode off.
fn check_arms(sawyer: &Sawyer, arms: &[bool]) -> Result<(), String> {
    if arms.contains(&true) && !sawyer.has_code_mode {
        return Err(format!(
            "{} ({}) does not advertise code mode with the `exec` tool and both flags. Use `--code-mode off`, or give a newer binary with `--sawyer`.",
            sawyer.program.display(),
            sawyer.version
        ));
    }
    Ok(())
}

/// Ask `sawyer` for its model list. A benchmark with no model source stops
/// here with the message of Sawyer, before the first run.
fn check_model_source(sawyer: &Sawyer, config: &RunConfig) -> Result<(), String> {
    let output = runner::command(&sawyer.program)
        .args(&config.sawyer_options)
        .arg("--list-models")
        .envs(config.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("could not start {}: {error}", sawyer.program.display()))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "sawyer has no usable model source: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

/// The failure code of a code mode run in which sawyer had no `exec` tool.
const NO_EXEC: &str = "no_exec";

/// The failure that the process and its events show, if any. The oracle
/// grades only a run with no such failure.
fn run_failure(
    finished: &Finished,
    transcript: &Transcript,
    code_mode: bool,
) -> Option<&'static str> {
    // Without `exec`, the run is a second run with code mode off. Its
    // numbers must not go into the code mode arm.
    if code_mode && runner::exec_is_missing(&finished.stderr) {
        return Some(NO_EXEC);
    }
    match finished.status {
        None => Some("timeout"),
        Some(status) if !status.success() => Some("sawyer_failed"),
        // Sawyer exits with success at the turn limit. The model did not
        // give its final message, so the run did not finish.
        Some(_) if transcript.max_turns => Some("max_turns"),
        Some(_) if !transcript.ended => Some("no_agent_end"),
        Some(_) => None,
    }
}

/// Build the fixture of `task` in a new temporary directory, run `sawyer`
/// there, and grade the run.
fn run_one(
    sawyer: &Sawyer,
    config: &RunConfig,
    task: &Task,
    code_mode: bool,
    repetition: u32,
) -> std::io::Result<RunRecord> {
    let workspace = tempfile::Builder::new()
        .prefix("sawyer-codebench-")
        .tempdir()?;
    let fixture = task.build(workspace.path())?;
    let before = fixture.oracle.state.snapshot(workspace.path())?;
    let finished = runner::run(sawyer, config, workspace.path(), code_mode, &fixture.prompt)?;
    let transcript = Transcript::parse(&finished.stdout);

    let failure = match run_failure(&finished, &transcript, code_mode) {
        Some(code) => Some(code),
        None => fixture
            .oracle
            .check(&before, workspace.path(), &transcript.final_text)?
            .err()
            .map(Failure::code),
    };
    // The stderr line that explains a failed run.
    let stderr_line = || {
        let mut lines = finished
            .stderr
            .lines()
            .rev()
            .filter(|line| !line.trim().is_empty());
        let line = match failure {
            Some(NO_EXEC) => lines.find(|line| runner::exec_is_missing(line)),
            Some(_) => lines.next(),
            None => None,
        };
        line.map(str::to_owned)
    };
    Ok(RunRecord {
        task: task.id.clone(),
        group: task.group,
        items: task.items,
        code_mode,
        repetition,
        success: failure.is_none(),
        failure: failure.map(str::to_owned),
        answer: extract_answer(&transcript.final_text),
        expected: fixture.oracle.answer.to_string(),
        input_tokens: transcript.input_tokens(),
        cache_read_tokens: transcript.cache_read_tokens,
        cache_write_tokens: transcript.cache_write_tokens,
        output_tokens: transcript.output_tokens,
        model_requests: transcript.model_requests,
        retries: transcript.retries,
        wall_time_ms: finished.wall_time.as_millis() as u64,
        error: transcript.errors.first().cloned().or_else(stderr_line),
        tool_calls: transcript.tool_calls,
        model: transcript.model,
        tools: config.tools.clone(),
        sawyer_version: sawyer.version.clone(),
        exit_code: finished.status.and_then(|status| status.code()),
    })
}

#[cfg(test)]
mod arm_tests {
    use super::*;

    #[test]
    fn a_binary_with_no_code_mode_runs_only_the_off_arm() {
        let sawyer = |has_code_mode| Sawyer {
            program: PathBuf::from("old/sawyer"),
            version: "sawyer 0.2.0".into(),
            has_code_mode,
        };
        assert_eq!(check_arms(&sawyer(false), &[false]), Ok(()));
        assert_eq!(check_arms(&sawyer(true), &[false, true]), Ok(()));
        for arms in [&[true][..], &[false, true]] {
            let error = check_arms(&sawyer(false), arms).unwrap_err();
            assert!(error.contains("old/sawyer (sawyer 0.2.0)"), "{error}");
            assert!(error.contains("code mode with the `exec` tool"), "{error}");
            assert!(error.contains("--code-mode off"), "{error}");
        }
    }
}

/// These tests use `sh` in place of `sawyer`, so they need Unix. The tests
/// of the `sawyer-cli` crate run the harness with the real binary on each
/// platform.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A fake `sawyer`: `sh` runs `script` and ignores the run arguments.
    fn run_arm(script: &str, code_mode: bool, timeout: Duration) -> RunRecord {
        let sawyer = Sawyer {
            program: PathBuf::from("sh"),
            version: "fake".into(),
            has_code_mode: false,
        };
        let config = RunConfig {
            tools: vec!["read".into()],
            sawyer_options: vec!["-c".into(), script.into(), "sh".into()],
            env: Vec::new(),
            timeout,
        };
        let task = &tasks::all()[0];
        run_one(&sawyer, &config, task, code_mode, 2).expect("the run gives a record")
    }

    fn run_script(script: &str) -> RunRecord {
        run_arm(script, false, Duration::from_secs(30))
    }

    /// Shell commands that print the events of a run with the correct final
    /// answer. `agent_end` is not in the events.
    fn correct_answer() -> String {
        let dir = tempfile::tempdir().expect("make a temporary directory");
        let fixture = tasks::all()[0]
            .build(dir.path())
            .expect("build the fixture");
        let event = serde_json::json!({"type": "message_end", "message": {
            "role": "assistant",
            "content": [{"type": "text", "text": format!("ANSWER: {}", fixture.oracle.answer)}],
            "usage": {"input": 7, "output": 3}
        }});
        format!("echo '{event}'")
    }

    const AGENT_END: &str = r#"echo '{"type":"agent_end","messages":[]}'"#;

    #[test]
    fn platform_a_run_that_exits_with_an_error_is_a_failed_run() {
        // The answer is correct, but the process failed.
        let answer = correct_answer();
        let script = format!("{answer}; {AGENT_END}; echo 'sawyer: provider is down' >&2; exit 1");
        let record = run_script(&script);
        assert!(!record.success);
        assert_eq!(record.failure.as_deref(), Some("sawyer_failed"));
        assert_eq!(record.exit_code, Some(1));
        assert_eq!(record.error.as_deref(), Some("sawyer: provider is down"));
        assert_eq!(record.answer.as_deref(), Some(record.expected.as_str()));
        assert_eq!((record.input_tokens, record.output_tokens), (7, 3));
        assert_eq!(record.repetition, 2);

        // The same output with a zero exit status passes.
        let record = run_script(&format!("{answer}; {AGENT_END}"));
        assert!(record.success, "{record:?}");
        assert_eq!(record.error, None);
    }

    #[test]
    fn platform_a_run_above_the_time_limit_is_stopped() {
        // `exec` makes `sleep` the process that the harness stops.
        let record = run_arm(
            "echo started; exec sleep 30",
            false,
            Duration::from_millis(300),
        );
        assert_eq!(record.failure.as_deref(), Some("timeout"));
        assert_eq!(record.exit_code, None);
        assert!(record.wall_time_ms < 10_000, "{record:?}");
    }

    #[test]
    fn platform_a_time_limit_above_the_clock_range_is_no_time_limit() {
        let script = format!("{}; {AGENT_END}", correct_answer());
        let record = run_arm(&script, false, Duration::MAX);
        assert!(record.success, "{record:?}");
    }

    #[test]
    fn platform_a_run_that_changes_the_workspace_fails_its_state_check() {
        // The run starts in the workspace, so this file is a change there.
        let script = format!("echo changed > note.txt; {}; {AGENT_END}", correct_answer());
        let record = run_script(&script);
        assert_eq!(record.failure.as_deref(), Some("workspace_changed"));
    }

    #[test]
    fn platform_a_run_that_did_not_finish_fails_with_a_correct_answer() {
        let answer = correct_answer();
        // The turn limit: sawyer exits with success.
        let limit = r#"echo '{"type":"max_turns","maxTurns":100}'"#;
        let record = run_script(&format!("{answer}; {limit}; {AGENT_END}"));
        assert_eq!(record.failure.as_deref(), Some("max_turns"));
        assert_eq!(record.exit_code, Some(0));
        assert_eq!(record.answer.as_deref(), Some(record.expected.as_str()));

        // The events stop before `agent_end`.
        let record = run_script(&answer);
        assert_eq!(record.failure.as_deref(), Some("no_agent_end"));
    }

    #[test]
    fn platform_a_code_mode_run_with_no_exec_is_not_a_code_mode_result() {
        let script = format!(
            "echo 'sawyer: code mode is on, but exec is not available: no tool.' >&2; \
             echo 'sawyer: a later line' >&2; {}; {AGENT_END}",
            correct_answer()
        );
        let on = run_arm(&script, true, Duration::from_secs(30));
        assert!(!on.success);
        assert_eq!(on.failure.as_deref(), Some("no_exec"));
        assert_eq!(
            on.error.as_deref(),
            Some("sawyer: code mode is on, but exec is not available: no tool.")
        );
        // The message does not matter in the arm with code mode off.
        let off = run_arm(&script, false, Duration::from_secs(30));
        assert!(off.success, "{off:?}");
    }
}
