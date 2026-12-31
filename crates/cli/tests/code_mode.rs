//! Code mode end to end: the `exec` tool in a real session.
//!
//! The first test uses the in-process fake provider. The other tests start
//! the `sawyer` binary against a loopback provider, so they also check the
//! `--code-mode` flag, the `codeMode` setting, and the system prompt.
use sawyer_agent::{
    composition::Completion,
    host_approval::{fixtures, ApprovalAnswer, ApprovalRequest},
    native_authorization::Policy,
};
use sawyer_codemode::{ExecTool, EXEC};
use sawyer_tools::{native_tool::SelectedTool, ExecutionEnv, NativeEnv};
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

#[allow(dead_code)]
#[path = "support/in_process_run.rs"]
mod in_process_run;
use in_process_run::{run_with, Finished};

#[allow(dead_code)]
#[path = "support/headless_provider.rs"]
mod fixture;

/// The script of the end-to-end tests. It chains `find` and `read`, and it
/// returns less text than the files have.
const SCRIPT: &str = r#"
const files = (await tools.find({ pattern: "*.txt" })).split("\n");
const texts = await Promise.all(files.map((path) => tools.read({ path })));
console.log(`read ${files.length} files`);
files.map((path, i) => `${path}: ${texts[i].split("\n")[0]}`).join("; ");
"#;
const SCRIPT_RESULT: &str = "[console]\nread 2 files\n\n[result]\na.txt: alpha; b.txt: beta";

fn write_fixture_files(dir: &Path) {
    std::fs::write(dir.join("a.txt"), "alpha\nnot returned A\n").expect("write a.txt");
    std::fs::write(dir.join("b.txt"), "beta\nnot returned B\n").expect("write b.txt");
    std::fs::write(dir.join("c.md"), "not a match\n").expect("write c.md");
}

/// Run one prompt in process, with the local tools and the default
/// `exec` tool: see [`run_with`].
async fn run_in_process(
    script: &str,
    policy: Option<Policy>,
    cancel_when_asked: Option<Arc<Mutex<Vec<ApprovalRequest>>>>,
) -> Finished {
    let dir = tempfile::tempdir().expect("a temporary directory");
    write_fixture_files(dir.path());
    let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.path()));
    let mut tools: Vec<SelectedTool> = sawyer_tools::local_tools(env)
        .into_iter()
        .map(SelectedTool::Native)
        .collect();
    let exec = ExecTool::from_selection(&tools).expect("a script API");
    tools.push(SelectedTool::Native(Arc::new(exec)));
    run_with(dir.path(), tools, script, policy, cancel_when_asked).await
}

#[tokio::test]
async fn platform_fake_provider_runs_one_exec_call_end_to_end() {
    // The policy of print mode allows each call of the script.
    let finished = run_in_process(SCRIPT, None, None).await;
    assert_eq!(finished.completion, Completion::CompletedVolatile);
    assert_eq!(finished.script_result(), (SCRIPT_RESULT.into(), false));
    // One request for the `exec` call, and one for the answer. The
    // nested calls of the script add no request.
    assert_eq!(finished.provider_calls, 2);
}

#[tokio::test]
async fn platform_the_run_checks_the_arguments_of_a_script_call_before_it_asks_the_host() {
    let (asked, policy) = fixtures::recording(&["read"], |_| async { ApprovalAnswer::Allow });
    // `path` is required. The run refuses the call with the schema of the
    // tool, and the host gets no question for it.
    let script = r#"
        let seen;
        try {
          await tools.read({ other: 1 });
        } catch (error) {
          seen = error.message;
        }
        seen;
    "#;
    let finished = run_in_process(script, Some(policy), None).await;
    let (text, is_error) = finished.script_result();
    assert!(!is_error, "{text}");
    assert!(text.starts_with("tools.read: "), "{text}");
    assert!(text.contains("path"), "{text}");
    assert!(asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn platform_a_script_cannot_reach_a_tool_outside_its_api() {
    let (asked, policy) = fixtures::recording(&["read"], |_| async { ApprovalAnswer::Allow });
    // The run has `bash`. The script API does not.
    let script = r#"[typeof tools.bash, Object.keys(tools).sort().join(",")].join(" ")"#;
    let finished = run_in_process(script, Some(policy), None).await;
    assert_eq!(
        finished.script_result(),
        ("undefined edit,find,grep,ls,read,write".into(), false)
    );
    assert!(asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn platform_each_call_of_a_script_asks_the_host_policy() {
    let (asked, policy) = fixtures::recording(&["read"], |_| async { ApprovalAnswer::Allow });
    let finished = run_in_process(SCRIPT, Some(policy), None).await;
    assert_eq!(finished.script_result(), (SCRIPT_RESULT.into(), false));
    // `find` is not a tool that the host approves. Each `read` call is.
    let mut asked = asked.lock().unwrap().clone();
    asked.sort_by(|a, b| a.tool_call_id.cmp(&b.tool_call_id));
    assert_eq!(
        asked,
        [("tc1.2", "a.txt"), ("tc1.3", "b.txt")].map(|(id, path)| ApprovalRequest {
            tool_call_id: id.into(),
            tool_name: "read".into(),
            arguments: json!({ "path": path }),
            parent: Some("tc1".into()),
        })
    );
}

#[tokio::test]
async fn platform_a_denied_call_of_a_script_is_an_exception_and_does_not_run() {
    let (asked, policy) = fixtures::recording(&["read"], |request| async move {
        match request.arguments["path"].as_str() {
            Some("b.txt") => ApprovalAnswer::Deny("b.txt is private".into()),
            _ => ApprovalAnswer::Allow,
        }
    });
    let script = r#"
        const read = async (path) => {
          try {
            return (await tools.read({ path })).split("\n")[0];
          } catch (error) {
            return error.message;
          }
        };
        [await read("a.txt"), await read("b.txt")].join("; ");
    "#;
    let finished = run_in_process(script, Some(policy), None).await;
    assert_eq!(
        finished.script_result(),
        (
            "alpha; tools.read: permission denied: b.txt is private".into(),
            false
        )
    );
    assert_eq!(asked.lock().unwrap().len(), 2);
    // The text of the denied file is not in the run.
    let all = format!("{:?}", finished.messages);
    assert!(!all.contains("beta"), "{all}");
}

#[tokio::test]
async fn platform_cancellation_during_an_approval_stops_the_script_and_dismisses_the_question() {
    let (asked, dismissed, policy) = fixtures::unanswered(&["read"]);
    let finished = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_in_process(fixture::RETRY_READ, Some(policy), Some(asked.clone())),
    )
    .await
    .expect("the cancellation ends the run");
    // One question went to the host. The cancellation dismissed it, and no
    // call ran.
    assert_eq!(asked.lock().unwrap().len(), 1);
    assert_eq!(dismissed.load(Ordering::SeqCst), 1);
    let all = format!("{:?}", finished.messages);
    assert!(!all.contains("alpha"), "{all}");
}

/// JSON mode has each call of a script in its event stream, with the id of
/// the `exec` call. Model: `specs/agent-runtime/code_mode_display.qnt`.
#[test]
fn platform_json_mode_has_the_calls_of_a_script_with_their_parent() {
    let provider = fixture::Server::with_sse("openai-completions", "fixture", |round| {
        Some(match round {
            1 => tool_call(EXEC, json!({ "code": SCRIPT })),
            _ => fixture::response("openai-completions", true),
        })
    });
    let home = tempfile::tempdir().unwrap();
    write_fixture_files(home.path());
    let extra = ["--code-mode", "--tools", "read,find,exec", "--mode", "json"];
    let output = sawyer(home.path(), &provider.url(), "{}", &extra);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON event"))
        .collect();
    let of_script = |kind: &str| {
        let found = |row: &Value| row["type"] == kind && row["toolCallId"] == "invoke";
        rows.iter()
            .position(found)
            .unwrap_or_else(|| panic!("no {kind} event: {rows:#?}"))
    };
    let (start, end) = (
        of_script("tool_execution_start"),
        of_script("tool_execution_end"),
    );
    assert_eq!(rows[start]["args"]["code"], SCRIPT);
    let nested = |row: &&Value| row["type"] == "nested_tool_call";
    // Each event of a call of the script names the script, and it is
    // between the start and the end of the script.
    for (at, row) in rows.iter().enumerate().filter(|(_, row)| nested(row)) {
        assert_eq!(row["parentToolCallId"], "invoke", "{row}");
        assert!(start < at && at < end, "{rows:#?}");
    }
    // The script calls `find`, and then `read` for each of the two files.
    // The last event of each call has its end state.
    for (number, tool) in [(1, "find"), (2, "read"), (3, "read")] {
        let id = format!("invoke.{number}");
        let last = rows
            .iter()
            .filter(nested)
            .rfind(|row| row["toolCallId"] == id.as_str())
            .unwrap_or_else(|| panic!("no event of the call {id}: {rows:#?}"));
        assert_eq!(last["toolName"], tool, "{last}");
        assert_eq!(last["status"], "completed", "{last}");
    }
}

fn tool_call(name: &str, arguments: Value) -> String {
    let call = json!({"index":0,"id":"invoke","type":"function","function":{"name":name,"arguments":arguments.to_string()}});
    let chunk = json!({"id":"fixture","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

/// Run `sawyer` in print mode in `home`, with `settings` as the user settings.
fn sawyer(home: &Path, provider: &str, settings: &str, extra: &[&str]) -> Output {
    let config = home.join("config");
    std::fs::create_dir_all(&config).expect("make the config directory");
    std::fs::write(config.join("settings.json"), settings).expect("write the settings");
    Command::new(env!("CARGO_BIN_EXE_sawyer"))
        .env_clear()
        .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", &config)
        .current_dir(home)
        .stdin(Stdio::null())
        .args([
            "--model-catalog-url",
            &format!("{provider}/agent/model-catalog"),
            "--no-session",
            "--no-context-files",
            "--no-skills",
            "--thinking",
            "off",
        ])
        .args(extra)
        .arg("summarize the text files")
        .output()
        .expect("run sawyer")
}

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn system_prompt(body: &Value) -> String {
    let system = &body["messages"][0];
    assert_eq!(system["role"], "system");
    system["content"].as_str().expect("system text").to_owned()
}

/// One run in `home` with the given settings and flags: its first provider
/// request, and its stdout and stderr.
fn first_run(home: &Path, settings: &str, extra: &[&str]) -> (Value, String, String) {
    let provider = fixture::Server::new("openai-completions", true);
    let output = sawyer(home, &provider.url(), settings, extra);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stderr}");
    let requests = provider.requests.lock().expect("captured requests");
    assert_eq!(requests.len(), 1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    (requests[0].body.clone(), stdout, stderr)
}

fn first_request(home: &Path, settings: &str, extra: &[&str]) -> Value {
    first_run(home, settings, extra).0
}

#[test]
fn platform_cli_runs_one_exec_call_end_to_end() {
    let provider = fixture::Server::with_sse("openai-completions", "fixture", |round| {
        Some(match round {
            1 => tool_call(EXEC, json!({ "code": SCRIPT })),
            _ => fixture::response("openai-completions", true),
        })
    });
    let home = tempfile::tempdir().unwrap();
    write_fixture_files(home.path());
    let output = sawyer(
        home.path(),
        &provider.url(),
        "{}",
        &["--code-mode", "--tools", "read,find,exec"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    // The model gets `exec` with the generated declarations.
    let offered = requests[0].body["tools"].as_array().unwrap();
    let exec = offered
        .iter()
        .find(|tool| tool["function"]["name"] == EXEC)
        .expect("exec is offered");
    let description = exec["function"]["description"].as_str().unwrap();
    assert!(
        description.contains("declare const tools: {"),
        "{description}"
    );
    assert!(description.contains("  read(args: {"), "{description}");
    // The second request carries only the script result.
    let messages = requests[1].body["messages"].as_array().unwrap();
    let results: Vec<_> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect();
    assert_eq!(results.len(), 1, "{messages:#?}");
    assert_eq!(results[0]["content"], SCRIPT_RESULT);
    assert_eq!(results[0]["tool_call_id"], "invoke");
    let all = requests[1].body["messages"].to_string();
    assert!(
        !all.contains("not returned"),
        "file bodies stay out of the context"
    );
}

#[test]
fn platform_code_mode_off_leaves_the_tool_list_and_the_system_prompt_unchanged() {
    // Check the fresh key before comparing all other fields in the same directory.
    let home = tempfile::tempdir().unwrap();
    let mut keys = std::collections::HashSet::new();
    let mut first_request = |settings: &str, extra: &[&str]| {
        let mut body = first_request(home.path(), settings, extra);
        assert!(keys.insert(fixture::take_cache_key(&mut body)));
        body
    };
    let off = first_request("{}", &[]);
    let off_tools = tool_names(&off);
    let off_system = system_prompt(&off);
    assert!(off_tools.iter().any(|name| name == "read"));
    assert!(!off_tools.iter().any(|name| name == EXEC));
    assert!(!off_system.contains("- exec:"));
    assert!(!off_system.contains("- Use exec "));

    // `--no-code-mode` overrides the setting. The request is the same.
    assert_eq!(
        first_request(r#"{ "codeMode": true }"#, &["--no-code-mode"]),
        off
    );
    assert_eq!(first_request(r#"{ "codeMode": false }"#, &[]), off);

    // The flag and the setting each turn code mode on.
    let on = first_request("{}", &["--code-mode"]);
    assert_eq!(first_request(r#"{ "codeMode": true }"#, &[]), on);

    // Code mode only adds: one tool, one tool list line, and the guideline.
    let on_tools = tool_names(&on);
    assert!(on_tools.iter().any(|name| name == EXEC), "{on_tools:?}");
    let without_exec_names: Vec<String> = on_tools
        .iter()
        .filter(|name| name.as_str() != EXEC)
        .cloned()
        .collect();
    assert_eq!(without_exec_names, off_tools);
    let without_exec_defs: Vec<&Value> = on["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| tool["function"]["name"].as_str() != Some(EXEC))
        .collect();
    let off_defs: Vec<&Value> = off["tools"].as_array().unwrap().iter().collect();
    assert_eq!(without_exec_defs, off_defs);
    let on_system = system_prompt(&on);
    let added: Vec<&str> = on_system
        .lines()
        .filter(|line| !off_system.lines().any(|other| other == *line))
        .collect();
    assert_eq!(
        added,
        [
            "- exec: run a JavaScript script that calls other tools and returns only its result",
            "- Use exec for many related tool calls, or to filter large tool output in a script.",
            "- Use the direct tools for a single action.",
        ]
    );
    let kept: Vec<&str> = on_system
        .lines()
        .filter(|line| !added.contains(line))
        .collect();
    assert_eq!(kept, off_system.lines().collect::<Vec<_>>());
}

#[test]
fn platform_default_search_depends_on_shell_access() {
    let home = tempfile::tempdir().unwrap();
    let request = |args: &[&str]| first_request(home.path(), "{}", args);
    let default = request(&[]);
    let names = tool_names(&default);
    let explicit = request(&["--tools", "read,bash,edit,write"]);
    assert_eq!(tool_names(&explicit), ["read", "write", "edit", "bash"]);
    let local: Vec<_> = default["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| {
            matches!(
                tool["function"]["name"].as_str(),
                Some("read" | "write" | "edit" | "bash" | "ls" | "find" | "grep")
            )
        })
        .collect();
    assert_eq!(json!(local), explicit["tools"]);
    for name in ["ask_user", "agent"] {
        assert!(names.iter().any(|n| n == name), "{names:?}");
    }
    assert!(system_prompt(&default).contains("Use bash for file operations"));
    for args in [
        &["--read-only-bash"][..],
        &["--exclude-tools", "bash"],
        &["--tools", "bash,ls,find,grep"],
    ] {
        let restricted = request(args);
        for name in ["ls", "find", "grep"] {
            assert!(!names.iter().any(|n| n == name));
            assert!(!system_prompt(&default).contains(&format!("- {name}:")));
            assert!(tool_names(&restricted).iter().any(|n| n == name));
            assert!(system_prompt(&restricted).contains(&format!("- {name}:")));
        }
    }
}

#[test]
fn platform_code_mode_obeys_the_tool_flags() {
    let home = tempfile::tempdir().unwrap();
    let first_request =
        |settings: &str, extra: &[&str]| first_request(home.path(), settings, extra);
    // An allowlist without `exec` gives no `exec`.
    let listed = first_request("{}", &["--code-mode", "--tools", "read,grep"]);
    assert_eq!(tool_names(&listed), ["read", "grep"]);

    // Only the selected tools of the default list are in the script API.
    let narrow = first_request("{}", &["--code-mode", "--tools", "read,bash,exec"]);
    assert_eq!(tool_names(&narrow), ["read", "bash", EXEC]);
    let description = narrow["tools"][2]["function"]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("  read(args: {"), "{description}");
    for hidden in ["grep", "find", "ls", "bash", "write", "edit"] {
        assert!(!description.contains(&format!("  {hidden}(")), "{hidden}");
    }

    assert!(tool_names(&first_request("{}", &["--code-mode", "--no-tools"])).is_empty());
}

#[test]
fn platform_code_mode_with_no_exec_tool_says_why_on_stderr() {
    let home = tempfile::tempdir().unwrap();
    let notice = "sawyer: code mode is on, but exec is not available: ";

    let (body, stdout, stderr) = first_run(home.path(), "{}", &["--code-mode", "--tools", "read"]);
    assert_eq!(tool_names(&body), ["read"]);
    assert!(
        stderr.contains(&format!(
            "{notice}the tool selection does not permit exec.\n"
        )),
        "{stderr}"
    );
    assert!(!stdout.contains("exec"), "{stdout}");

    // `exec` is selected, but no tool of the script API is.
    let (body, stdout, stderr) = first_run(
        home.path(),
        r#"{ "codeMode": true }"#,
        &["--tools", "bash,exec"],
    );
    assert_eq!(tool_names(&body), ["bash"]);
    assert!(
        stderr.contains(&format!("{notice}no tool is available in scripts.")),
        "{stderr}"
    );
    // The script API does not depend on host approval, so no hint names
    // `--allow-tools`.
    assert!(!stderr.contains("--allow-tools"), "{stderr}");
    assert!(!stderr.contains("approval"), "{stderr}");
    assert!(!stdout.contains("exec"), "{stdout}");

    // No notice with code mode off, and none when the tool is there.
    for flags in [&["--tools", "read"][..], &["--code-mode"][..]] {
        let (_, _, stderr) = first_run(home.path(), "{}", flags);
        assert!(!stderr.contains("code mode"), "{stderr}");
    }
}
