//! The code mode benchmark harness against the real `sawyer` binary.
//!
//! A loopback provider plays the model, so no test uses a live model. The
//! tests check that the harness starts `sawyer` in the fixture workspace,
//! reads the measurements from its JSON events, grades each run with the
//! oracle, and writes the results.
use sawyer_codebench::report::RunRecord;
use sawyer_codebench::runner::{help_has_code_mode, RunConfig, DEFAULT_TOOLS, EXEC};
use sawyer_codebench::{run_benchmark, tasks, Options, RESULTS_FILE, SUMMARY_FILE};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[allow(dead_code)]
#[path = "support/headless_provider.rs"]
mod fixture;

const SAWYER: &str = env!("CARGO_BIN_EXE_sawyer");

/// One model reply with a usage report.
fn reply(delta: Value, finish: &str, input: u64, output: u64) -> String {
    let message =
        json!({"id":"fixture","choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
    let usage = json!({"id":"fixture","choices":[],"usage":{"prompt_tokens":input,"completion_tokens":output}});
    format!("data: {message}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

/// The model calls one tool. The reply reports 100 input and 10 output tokens.
fn call(name: &str, arguments: Value) -> String {
    let call = json!({"index":0,"id":"invoke","type":"function","function":{"name":name,"arguments":arguments.to_string()}});
    reply(
        json!({"role":"assistant","tool_calls":[call]}),
        "tool_calls",
        100,
        10,
    )
}

/// The model gives its final message. The reply reports 200 input and 20
/// output tokens.
fn say(text: &str) -> String {
    reply(json!({"role":"assistant","content":text}), "stop", 200, 20)
}

fn task(id: &str) -> tasks::Task {
    tasks::all()
        .into_iter()
        .find(|task| task.id == id)
        .unwrap_or_else(|| panic!("no task {id}"))
}

/// The expected answer of a task. A fixture depends only on its task, so a
/// second build gives the answer of the run.
fn expected(id: &str) -> String {
    let dir = tempfile::tempdir().expect("make a temporary directory");
    task(id)
        .build(dir.path())
        .expect("build the fixture")
        .oracle
        .answer
        .to_string()
}

/// Benchmark options that keep the settings of the user out of the runs.
fn options(
    home: &Path,
    provider: Option<&fixture::Server>,
    ids: &[&str],
    arms: &[bool],
) -> Options {
    let config = home.join("config");
    std::fs::create_dir_all(&config).expect("make the config directory");
    std::fs::write(config.join("settings.json"), "{}").expect("write the settings");
    let mut sawyer_options = vec!["--thinking".to_owned(), "off".to_owned()];
    if let Some(provider) = provider {
        sawyer_options.extend([
            "--model-catalog-url".to_owned(),
            format!("{}/agent/model-catalog", provider.url()),
        ]);
    }
    Options {
        sawyer: SAWYER.into(),
        arms: arms.to_vec(),
        tasks: ids.iter().map(|id| task(id)).collect(),
        repeat: 1,
        config: RunConfig {
            tools: DEFAULT_TOOLS.map(String::from).to_vec(),
            sawyer_options,
            env: vec![
                ("SAWYER_CONFIG_DIR".into(), config.into()),
                // An empty value is the same as no value.
                ("SAWYER_MODEL_CATALOG_URL".into(), "".into()),
            ],
            timeout: Duration::from_secs(120),
        },
        out_dir: home.join("out"),
    }
}

fn tool_names(request: &fixture::Request) -> Vec<String> {
    request.body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

/// The content of the messages with `role` in a provider request.
fn contents(request: &fixture::Request, role: &str) -> Vec<String> {
    request.body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == role)
        .map(|message| match &message["content"] {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .collect()
}

#[test]
fn platform_harness_measures_and_grades_runs_with_code_mode_off() {
    let ids = ["short-read-value", "short-find-count", "short-ls-read"];
    let answer = expected(ids[0]);
    let correct = format!("I read the file.\nANSWER: {answer}");
    let provider = fixture::Server::with_sse("openai-completions", "fixture", move |round| {
        Some(match round {
            // The first task: one tool call, then the correct answer.
            1 => call("read", json!({"path": "config/database.toml"})),
            2 => say(&correct),
            // The second task: a wrong answer.
            3 => say("ANSWER: 0"),
            // The third task: no answer line.
            _ => say("I do not know."),
        })
    });
    let home = tempfile::tempdir().unwrap();
    let options = options(home.path(), Some(&provider), &ids, &[false]);
    let mut progress = Vec::new();
    let records = run_benchmark(&options, &mut progress).expect("the benchmark runs");

    assert_eq!(records.len(), 3);
    let passed = &records[0];
    assert_eq!(
        (passed.task.as_str(), passed.code_mode, passed.repetition),
        (ids[0], false, 1)
    );
    assert!(passed.success, "{passed:?}");
    assert_eq!(passed.failure, None);
    assert_eq!(passed.answer.as_deref(), Some(answer.as_str()));
    assert_eq!(passed.expected, answer);
    assert_eq!(passed.model_requests, 2);
    assert_eq!(passed.input_tokens, 300);
    assert_eq!(passed.output_tokens, 30);
    assert_eq!(passed.tool_calls, BTreeMap::from([("read".into(), 1)]));
    assert_eq!(passed.model.as_deref(), Some("fixture"));
    assert_eq!(passed.tools, DEFAULT_TOOLS);
    assert_eq!(passed.exit_code, Some(0));
    assert_eq!(passed.error, None);
    assert!(passed.sawyer_version.starts_with("sawyer "), "{passed:?}");

    let wrong = &records[1];
    assert!(!wrong.success);
    assert_eq!(wrong.failure.as_deref(), Some("wrong_answer"));
    assert_eq!(wrong.answer.as_deref(), Some("0"));
    assert_eq!(wrong.expected, expected(ids[1]));
    assert_eq!((wrong.model_requests, wrong.input_tokens), (1, 200));
    assert!(wrong.tool_calls.is_empty());

    let silent = &records[2];
    assert_eq!(silent.failure.as_deref(), Some("no_answer"));
    assert_eq!(silent.answer, None);

    {
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        // The model gets the direct tools and the task prompt.
        assert_eq!(tool_names(&requests[0]), DEFAULT_TOOLS);
        assert!(!requests[0].body.to_string().contains("- exec:"));
        let prompts = contents(&requests[0], "user");
        assert!(prompts[0].contains("`config/database.toml`"), "{prompts:?}");
        assert!(prompts[0].contains("ANSWER: <value>"), "{prompts:?}");
        // The tool ran in the fixture workspace: its result has the answer.
        let results = contents(&requests[1], "tool");
        assert_eq!(results.len(), 1);
        assert!(
            results[0].contains(&format!("max_connections = {answer}")),
            "{results:?}"
        );
    }

    // The results file has one line for each record, in run order.
    let lines = std::fs::read_to_string(options.out_dir.join(RESULTS_FILE)).unwrap();
    let saved: Vec<RunRecord> = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(saved, records);
    let summary = std::fs::read_to_string(options.out_dir.join(SUMMARY_FILE)).unwrap();
    assert!(
        summary.contains("| short | - | off | 3 | 1/3 (33%) | 233 | 23 | 1.3 |"),
        "{summary}"
    );
    let progress = String::from_utf8(progress).unwrap();
    assert!(
        progress.contains("[1/3] short-read-value code mode off: pass (2 requests, 300 input tokens, 30 output tokens"),
        "{progress}"
    );
    assert!(
        progress.contains("[3/3] short-ls-read code mode off: no_answer"),
        "{progress}"
    );

    // A second benchmark does not write over the results.
    let error = run_benchmark(&options, &mut Vec::new()).unwrap_err();
    assert!(error.contains(RESULTS_FILE), "{error}");
    assert_eq!(provider.requests.lock().unwrap().len(), 4);
}

#[test]
fn platform_harness_stops_before_the_first_run_on_a_setup_problem() {
    let home = tempfile::tempdir().unwrap();
    let ids = ["short-read-value"];

    // No model source: the message of sawyer comes back.
    let no_source = options(home.path(), None, &ids, &[false]);
    let error = run_benchmark(&no_source, &mut Vec::new()).unwrap_err();
    assert!(error.contains("no usable model source"), "{error}");
    assert!(error.contains("no model source configured"), "{error}");

    // An option that the harness sets itself.
    let mut owned = options(home.path(), None, &ids, &[false]);
    owned.config.sawyer_options.push("--no-code-mode".into());
    let error = run_benchmark(&owned, &mut Vec::new()).unwrap_err();
    assert!(error.contains("--no-code-mode"), "{error}");

    // A binary that is not there.
    let mut missing = options(home.path(), None, &ids, &[false]);
    missing.sawyer = home.path().join("no-such-sawyer");
    let error = run_benchmark(&missing, &mut Vec::new()).unwrap_err();
    assert!(error.contains("could not start"), "{error}");

    assert!(!home.path().join("out").exists(), "no run, so no results");
}

#[test]
fn platform_harness_fails_a_code_mode_run_in_which_sawyer_has_no_exec() {
    let id = "short-read-value";
    let correct = format!("ANSWER: {}", expected(id));
    let provider = fixture::Server::with_sse("openai-completions", "fixture", move |_| {
        Some(say(&correct))
    });
    let home = tempfile::tempdir().unwrap();
    // A script can call no tool of this list, so sawyer adds no `exec`.
    let mut options = options(home.path(), Some(&provider), &[id], &[false, true]);
    options.config.tools = vec!["bash".into()];
    let records = run_benchmark(&options, &mut Vec::new()).expect("the benchmark runs");

    assert_eq!(records.len(), 2);
    assert!(records[0].success, "{records:?}");
    // The answer is correct, but the run is not a code mode run. This check
    // depends on the text of the sawyer message.
    let on = &records[1];
    assert!(on.code_mode && !on.success, "{on:?}");
    assert_eq!(on.failure.as_deref(), Some("no_exec"));
    let error = on.error.as_deref().unwrap_or_default();
    assert!(error.contains("exec is not available"), "{on:?}");
    let requests = provider.requests.lock().unwrap();
    assert_eq!(tool_names(&requests[1]), ["bash"]);
}

/// A script that applies the rule of the scaling tasks.
const REORDER_SCRIPT: &str = r#"
const found = await tools.find({ pattern: "*.txt", path: "inventory" });
const names = found.split("\n").filter((line) => line.endsWith(".txt"));
// `find` gives each path relative to the search directory.
const texts = await Promise.all(names.map((name) => tools.read({ path: "inventory/" + name })));
const field = (text, key) => Number(text.match(new RegExp(key + ": (\\d+)"))[1]);
texts.filter((text) => field(text, "quantity") < field(text, "reorder_level")).length;
"#;

// Keep the CLI help compatible with `help_has_code_mode` in crates/codebench/src/runner.rs.
#[test]
fn platform_codebench_finds_exec_and_both_flags_in_sawyer_help() {
    let output = Command::new(SAWYER).arg("--help").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help_has_code_mode(&help), "{help}");
}

#[test]
fn platform_harness_runs_the_two_arms_and_changes_only_code_mode() {
    let id = "scaling-reorder-020";
    let home = tempfile::tempdir().unwrap();

    let answer = expected(id);
    let correct = format!("ANSWER: {answer}");
    let provider = fixture::Server::with_sse("openai-completions", "fixture", move |round| {
        Some(match round {
            // Code mode off: a direct tool call.
            1 => call(
                "grep",
                json!({"pattern": "quantity|reorder_level", "path": "inventory"}),
            ),
            // Code mode on: one script.
            3 => call(EXEC, json!({"code": REORDER_SCRIPT})),
            _ => say(&correct),
        })
    });
    let options = options(home.path(), Some(&provider), &[id], &[false, true]);
    let records = run_benchmark(&options, &mut Vec::new()).expect("the benchmark runs");

    assert_eq!(records.len(), 2);
    let (off, on) = (&records[0], &records[1]);
    assert!(!off.code_mode && on.code_mode);
    assert!(off.success && on.success, "{records:?}");
    assert_eq!(off.items, Some(20));
    assert_eq!(off.tool_calls, BTreeMap::from([("grep".into(), 1)]));
    // The calls from the script are not model calls.
    assert_eq!(on.tool_calls, BTreeMap::from([(EXEC.into(), 1)]));
    assert_eq!((off.model_requests, on.model_requests), (2, 2));

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    // The arms get the same prompt and the same direct tools. Code mode adds
    // only `exec`.
    assert_eq!(
        contents(&requests[0], "user"),
        contents(&requests[2], "user")
    );
    assert_eq!(tool_names(&requests[0]), DEFAULT_TOOLS);
    let mut with_code = DEFAULT_TOOLS.map(String::from).to_vec();
    with_code.push(EXEC.into());
    assert_eq!(tool_names(&requests[2]), with_code);
    // The script found the expected answer with the real tools, so the
    // oracle agrees with the fixture files.
    let results = contents(&requests[3], "tool");
    assert_eq!(results, [answer]);

    let summary = std::fs::read_to_string(options.out_dir.join(SUMMARY_FILE)).unwrap();
    assert!(
        summary.contains("| scaling | 20 | off | 1 | 1/1 (100%) |"),
        "{summary}"
    );
    assert!(
        summary.contains("| scaling | 20 | on | 1 | 1/1 (100%) |"),
        "{summary}"
    );
}
