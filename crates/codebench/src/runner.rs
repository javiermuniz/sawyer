//! Start the `sawyer` binary for one run and read its JSON events.
//!
//! The harness uses the JSON mode of the binary that users run. Thus the
//! system prompt, the tool set, and the provider are the real ones, and the
//! two arms of a comparison differ only in one flag.

use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// The tool that code mode adds.
pub const EXEC: &str = "exec";

/// The direct tools of a run if the user gives no list. They are the tools
/// that a script can call in the first version of code mode. All of them are
/// read-only.
pub const DEFAULT_TOOLS: [&str; 4] = ["read", "ls", "find", "grep"];

/// Sawyer options that the harness sets for each run. A user must not pass
/// them, because a second value can change one arm only.
const OWNED_OPTIONS: [&str; 29] = [
    "--code-mode",
    "--no-code-mode",
    "--tools",
    "-t",
    "--exclude-tools",
    "-xt",
    "--no-tools",
    "-nt",
    "--no-builtin-tools",
    "-nbt",
    // These options make sawyer print text and stop, so no run starts.
    "--help",
    "-h",
    "--version",
    "-V",
    "--mode",
    "--json",
    "-p",
    "--print",
    "-i",
    "--interactive",
    "-C",
    "--cwd",
    "-c",
    "--continue",
    "-r",
    "--resume",
    "--session",
    "--no-session",
    "--list-models",
];

/// The first option in `options` that the harness sets itself, if any.
///
/// The check compares each word, so it also refuses an option value that is
/// the same text as one of these options.
pub fn owned_option(options: &[String]) -> Option<&str> {
    options
        .iter()
        .map(String::as_str)
        .find(|option| OWNED_OPTIONS.contains(option))
}

/// A new `sawyer` process.
///
/// The workspace builds each process with `subprocess_command`, which can
/// keep the provider key out of the process. `sawyer` needs that key to call
/// the model, so the harness removes no variable.
pub(crate) fn command(program: &Path) -> Command {
    sawyer_tools::native_env::subprocess_command(program, None)
}

/// A `sawyer` binary and what the harness knows about it.
#[derive(Clone, Debug)]
pub struct Sawyer {
    pub program: PathBuf,
    /// The output of `sawyer --version`.
    pub version: String,
    /// True if the binary advertises `exec` and both code mode flags.
    pub has_code_mode: bool,
}

/// The path that starts `program` from each directory.
///
/// Each run starts in its own workspace, so a relative path must become
/// absolute. A name with no directory stays as it is: the system finds it on
/// the `PATH`.
pub fn program_path(program: &Path) -> io::Result<PathBuf> {
    if program.is_relative() && program.components().count() > 1 {
        std::path::absolute(program)
    } else {
        Ok(program.to_owned())
    }
}

impl Sawyer {
    /// Ask the binary at `program` for its version and its options.
    pub fn probe(program: &Path) -> Result<Self, String> {
        let program = &program_path(program)
            .map_err(|error| format!("could not find {}: {error}", program.display()))?;
        let ask = |flag: &str| {
            let output = command(program)
                .arg(flag)
                .stdin(Stdio::null())
                .output()
                .map_err(|error| format!("could not start {}: {error}", program.display()))?;
            if !output.status.success() {
                return Err(format!("{} {flag} failed", program.display()));
            }
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        };
        Ok(Self {
            program: program.to_owned(),
            version: ask("--version")?.trim().to_owned(),
            has_code_mode: help_has_code_mode(&ask("--help")?),
        })
    }
}

/// Older binaries have both flags but use a different tool in the allowlist.
/// `platform_codebench_finds_exec_and_both_flags_in_sawyer_help` in crates/cli/tests/code_mode_benchmark.rs checks the CLI help.
pub fn help_has_code_mode(help: &str) -> bool {
    help.lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some("--code-mode") && words.any(|word| word == EXEC)
    }) && help.split_whitespace().any(|word| word == "--no-code-mode")
}

/// The settings that are the same for each run of one benchmark.
#[derive(Clone, Debug)]
pub struct RunConfig {
    /// The direct tools. The harness adds [`EXEC`] to this list for the
    /// two arms. With code mode off, the name selects no tool.
    pub tools: Vec<String>,
    /// More `sawyer` options, for example the model and the provider.
    pub sawyer_options: Vec<String>,
    /// More environment variables for `sawyer`. Tests use them to keep the
    /// user settings out of a run.
    pub env: Vec<(OsString, OsString)>,
    /// The time limit of one run.
    pub timeout: Duration,
}

/// The `sawyer` arguments of one run.
///
/// The two arms get the same arguments but for one flag. A binary with no
/// code mode gets no flag, because it can run only with code mode off.
pub fn arguments(
    sawyer: &Sawyer,
    config: &RunConfig,
    workspace: &Path,
    code_mode: bool,
    prompt: &str,
) -> Vec<OsString> {
    let mut tools = config.tools.clone();
    if !tools.iter().any(|tool| tool == EXEC) {
        tools.push(EXEC.to_owned());
    }
    let mut arguments: Vec<OsString> = config.sawyer_options.iter().map(OsString::from).collect();
    arguments.extend(
        [
            "--mode",
            "json",
            "--no-session",
            "--no-context-files",
            "--no-skills",
        ]
        .map(OsString::from),
    );
    arguments.extend([OsString::from("--cwd"), workspace.as_os_str().to_owned()]);
    arguments.extend([OsString::from("--tools"), OsString::from(tools.join(","))]);
    if sawyer.has_code_mode {
        arguments.push(OsString::from(if code_mode {
            "--code-mode"
        } else {
            "--no-code-mode"
        }));
    }
    arguments.push(OsString::from(prompt));
    arguments
}

/// What one finished `sawyer` process gave.
#[derive(Debug)]
pub struct Finished {
    pub stdout: String,
    pub stderr: String,
    /// `None` if the harness stopped the process at the time limit.
    pub status: Option<ExitStatus>,
    pub wall_time: Duration,
}

/// Run `sawyer` in `workspace` and wait for it, to a maximum of
/// `config.timeout`.
pub fn run(
    sawyer: &Sawyer,
    config: &RunConfig,
    workspace: &Path,
    code_mode: bool,
    prompt: &str,
) -> io::Result<Finished> {
    let started = Instant::now();
    let mut child = command(&sawyer.program)
        .args(arguments(sawyer, config, workspace, code_mode, prompt))
        .envs(config.env.iter().map(|(key, value)| (key, value)))
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Read the two pipes on threads, so that a full pipe cannot stop sawyer.
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                // A read error leaves the bytes that came before it.
                let _ = pipe.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = reader(child.stdout.take().map(|pipe| Box::new(pipe) as _));
    let stderr = reader(child.stderr.take().map(|pipe| Box::new(pipe) as _));

    // A time limit too large for the clock is no time limit.
    let deadline = started.checked_add(config.timeout);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            // The process can end between the two calls. Then `kill` fails,
            // and `wait` still gives its status.
            let _ = child.kill();
            child.wait()?;
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let wall_time = started.elapsed();
    Ok(Finished {
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
        status,
        wall_time,
    })
}

/// True if `stderr` has the message that sawyer prints when code mode is on
/// but it cannot add the `exec` tool. Sawyer then runs with the direct
/// tools only, so the run is not a code mode run.
pub fn exec_is_missing(stderr: &str) -> bool {
    stderr.contains("exec is not available")
}

/// The measurements in the JSON events of one run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Transcript {
    /// The number of assistant messages. Each one is the result of one model
    /// request.
    pub model_requests: u64,
    /// Requests that Sawyer sent again after a provider error. They are not
    /// in `model_requests`, and they have no token counts.
    pub retries: u64,
    /// Input tokens that were not in the provider cache.
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    /// The number of calls of each tool that the model made. A call from a
    /// script is not a model call, so it is not here.
    pub tool_calls: BTreeMap<String, u64>,
    /// The model id of the last assistant message.
    pub model: Option<String>,
    /// The text of the last assistant message.
    pub final_text: String,
    /// True if the run got to its `agent_end` event.
    pub ended: bool,
    /// True if the run stopped at the `--max-turns` limit.
    pub max_turns: bool,
    /// The error texts of the run, in event order.
    pub errors: Vec<String>,
}

impl Transcript {
    /// Read the JSON events in the standard output of `sawyer --mode json`.
    /// A line that is not a JSON event is ignored.
    pub fn parse(stdout: &str) -> Self {
        let mut transcript = Self::default();
        for line in stdout.lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            transcript.event(&event);
        }
        transcript
    }

    /// All input tokens: the tokens from the cache, the tokens that went into
    /// the cache, and the other input tokens.
    pub fn input_tokens(&self) -> u64 {
        self.uncached_input_tokens + self.cache_read_tokens + self.cache_write_tokens
    }

    fn event(&mut self, event: &Value) {
        let text = |key: &str| event[key].as_str().map(str::to_owned);
        match event["type"].as_str() {
            Some("message_end") if event["message"]["role"] == "assistant" => {
                self.assistant(&event["message"]);
            }
            Some("tool_execution_start") => {
                if let Some(name) = text("toolName") {
                    *self.tool_calls.entry(name).or_default() += 1;
                }
            }
            Some("retry") => self.retries += 1,
            Some("max_turns") => self.max_turns = true,
            Some("agent_end") => self.ended = true,
            Some("run_error") => self.errors.extend(text("error")),
            Some("run_blocked") => self.errors.extend(text("reason")),
            // The last line of a failed run is `{"error": "..."}`, with no type.
            None => self.errors.extend(text("error")),
            Some(_) => {}
        }
    }

    fn assistant(&mut self, message: &Value) {
        let count = |key: &str| message["usage"][key].as_u64().unwrap_or(0);
        self.model_requests += 1;
        self.uncached_input_tokens += count("input");
        self.cache_read_tokens += count("cacheRead");
        self.cache_write_tokens += count("cacheWrite");
        self.output_tokens += count("output");
        if let Some(model) = message["model"].as_str() {
            self.model = Some(model.to_owned());
        }
        if let Some(error) = message["errorMessage"]
            .as_str()
            .filter(|error| !error.is_empty())
        {
            self.errors.push(error.to_owned());
        }
        self.final_text = message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sawyer(has_code_mode: bool) -> Sawyer {
        Sawyer {
            program: PathBuf::from("sawyer"),
            version: "sawyer 0.0.0".into(),
            has_code_mode,
        }
    }

    fn config(tools: &[&str], options: &[&str]) -> RunConfig {
        RunConfig {
            tools: tools.iter().map(|tool| tool.to_string()).collect(),
            sawyer_options: options.iter().map(|option| option.to_string()).collect(),
            env: Vec::new(),
            timeout: Duration::from_secs(1),
        }
    }

    #[test]
    fn the_two_arms_differ_in_one_argument() {
        let config = config(&DEFAULT_TOOLS, &["--model", "m1", "--thinking", "off"]);
        let workspace = Path::new("work");
        let off = arguments(&sawyer(true), &config, workspace, false, "the prompt");
        let on = arguments(&sawyer(true), &config, workspace, true, "the prompt");
        let different: Vec<_> = off.iter().zip(&on).filter(|(off, on)| off != on).collect();
        assert_eq!(off.len(), on.len());
        assert_eq!(
            different,
            [(
                &OsString::from("--no-code-mode"),
                &OsString::from("--code-mode")
            )]
        );
        let expected = [
            "--model",
            "m1",
            "--thinking",
            "off",
            "--mode",
            "json",
            "--no-session",
            "--no-context-files",
            "--no-skills",
            "--cwd",
            "work",
            "--tools",
            "read,ls,find,grep,exec",
            "--code-mode",
            "the prompt",
        ];
        assert_eq!(on, expected.map(OsString::from));
    }

    #[test]
    fn a_binary_with_no_code_mode_gets_no_code_mode_flag() {
        let config = config(&["read", "exec"], &[]);
        let arguments = arguments(&sawyer(false), &config, Path::new("work"), false, "go");
        assert!(!arguments
            .iter()
            .any(|argument| argument == "--no-code-mode"));
        // `exec` is in the list one time.
        assert!(arguments.contains(&OsString::from("read,exec")));
    }

    #[test]
    fn help_text_shows_if_the_binary_has_code_mode() {
        assert!(help_has_code_mode(
            "        --code-mode           Experimental: add the exec tool\n        --no-code-mode        Turn code mode off\n"
        ));
        assert!(!help_has_code_mode(
            "        --no-tools            Disable all tools\n"
        ));
        assert!(!help_has_code_mode(
            "        --code-mode-x\n        --no-code-mode\n"
        ));
    }

    #[test]
    fn both_flags_without_the_exec_tool_do_not_enable_code_mode() {
        let help =
            "--code-mode  Add the old tool\n--no-code-mode  Turn code mode off\n--other  exec";
        assert!(!help_has_code_mode(help));
    }

    #[test]
    fn a_relative_program_path_becomes_absolute_and_a_name_stays() {
        let here = std::env::current_dir().unwrap();
        for relative in ["./sawyer", "target/debug/sawyer"] {
            let path = program_path(Path::new(relative)).unwrap();
            assert!(path.is_absolute(), "{relative}");
            assert!(path.starts_with(&here), "{relative}");
            assert!(path.ends_with("sawyer"), "{relative}");
        }
        // The system looks for a name on the PATH.
        assert_eq!(
            program_path(Path::new("sawyer")).unwrap(),
            Path::new("sawyer")
        );
        assert_eq!(
            program_path(&here.join("sawyer")).unwrap(),
            here.join("sawyer")
        );
    }

    #[test]
    fn the_missing_exec_message_is_found() {
        assert!(exec_is_missing(
            "sawyer: code mode is on, but exec is not available: no tool is available in scripts.\n"
        ));
        assert!(!exec_is_missing(
            "sawyer: warning: this run had internal errors\n"
        ));
        assert!(!exec_is_missing(""));
    }

    #[test]
    fn owned_options_are_found() {
        let options = |list: &[&str]| {
            list.iter()
                .map(|option| option.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            owned_option(&options(&["--model", "m1", "--thinking", "off"])),
            None
        );
        assert_eq!(
            owned_option(&options(&["-m", "m1", "--code-mode"])),
            Some("--code-mode")
        );
        assert_eq!(
            owned_option(&options(&["--tools", "read"])),
            Some("--tools")
        );
        assert_eq!(owned_option(&options(&["-C", "dir"])), Some("-C"));
        // The short names of the tool options, and the options that stop
        // sawyer before a run.
        for option in [
            "-t",
            "-xt",
            "-nt",
            "-nbt",
            "-h",
            "--help",
            "-V",
            "--version",
        ] {
            assert_eq!(owned_option(&options(&["-m", "m1", option])), Some(option));
        }
    }

    fn assistant(content: Value, usage: Value) -> Value {
        json!({"type": "message_end", "message": {
            "role": "assistant", "content": content, "model": "m1", "usage": usage, "stopReason": "stop"
        }})
    }

    #[test]
    fn transcript_adds_the_usage_of_each_assistant_message() {
        let events = [
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "user", "content": "question"}}),
            assistant(
                json!([{"type": "toolCall", "id": "1", "name": "read", "arguments": {}}]),
                json!({"input": 100, "output": 10, "cacheRead": 0, "cacheWrite": 50}),
            ),
            json!({"type": "tool_execution_start", "toolCallId": "1", "toolName": "read", "args": {}}),
            json!({"type": "tool_execution_start", "toolCallId": "2", "toolName": "read", "args": {}}),
            json!({"type": "tool_execution_start", "toolCallId": "3", "toolName": "grep", "args": {}}),
            json!({"type": "message_end", "message": {"role": "toolResult", "content": []}}),
            json!({"type": "retry", "attempt": 1, "maxAttempts": 3, "delayMs": 1, "errorMessage": "busy"}),
            assistant(
                json!([
                    {"type": "thinking", "thinking": "ANSWER: 1"},
                    {"type": "text", "text": "Done."},
                    {"type": "text", "text": "ANSWER: 7"}
                ]),
                json!({"input": 20, "output": 5, "cacheRead": 150, "cacheWrite": 0}),
            ),
            json!({"type": "agent_end", "messages": []}),
        ];
        let stdout: String = events.iter().map(|event| format!("{event}\n")).collect();
        let transcript = Transcript::parse(&format!("not JSON\n{stdout}"));
        assert_eq!(
            transcript,
            Transcript {
                model_requests: 2,
                retries: 1,
                uncached_input_tokens: 120,
                cache_read_tokens: 150,
                cache_write_tokens: 50,
                output_tokens: 15,
                tool_calls: BTreeMap::from([("grep".into(), 1), ("read".into(), 2)]),
                model: Some("m1".into()),
                final_text: "Done.\nANSWER: 7".into(),
                ended: true,
                max_turns: false,
                errors: Vec::new(),
            }
        );
        assert_eq!(transcript.input_tokens(), 320);
    }

    #[test]
    fn transcript_keeps_errors_and_the_turn_limit() {
        let mut failed = assistant(json!([]), json!({}));
        failed["message"]["errorMessage"] = json!("provider error");
        let events = [
            failed,
            json!({"type": "max_turns", "maxTurns": 3}),
            json!({"type": "run_error", "error": "stream closed"}),
            json!({"error": "the run stopped before it finished"}),
        ];
        let stdout: String = events.iter().map(|event| format!("{event}\n")).collect();
        let transcript = Transcript::parse(&stdout);
        assert!(!transcript.ended);
        assert!(transcript.max_turns);
        assert_eq!(transcript.model_requests, 1);
        assert_eq!(transcript.input_tokens(), 0);
        assert_eq!(transcript.final_text, "");
        assert_eq!(
            transcript.errors,
            [
                "provider error",
                "stream closed",
                "the run stopped before it finished"
            ]
        );
    }
}
