//! A real stored run rendered by the CLI components. Process-level fixtures
//! also cover startup, child joins and the final process status.
use super::*;
use crate::{headless_end::End, headless_output::Output};
use futures::{future, FutureExt};
use sawyer_agent::{
    composition::{Completion, CompletionHandle, StartOutcome},
    native_admission::start_native,
    native_configuration::{
        configuration, NativeControllerInputs, NativeModelSettings, NativeRunSettings,
    },
    native_session::{self, OpenedSession, SessionMode},
    AgentEvent, SessionIds, ToolExecutionMode,
};
use sawyer_ai::ApiProvider;
use serde_json::Value;

#[path = "../tests/support/headless_provider.rs"]
mod server;

const WIRES: [(&str, &str); 3] = [
    ("anthropic-messages", "stream ended before message_stop"),
    ("openai-completions", "stream ended without finish_reason"),
    (
        "openai-responses",
        "Responses stream ended before response.completed",
    ),
];

struct Capture {
    stdout: String,
    stderr: String,
    requests: Vec<Value>,
}

struct StartedCase {
    outcome: StartOutcome,
    completion: CompletionHandle,
    _session: OpenedSession,
    _temp: tempfile::TempDir,
}

async fn start_case(
    server: &server::Server,
    wire: &str,
    mode: &str,
    source: Option<&[u8]>,
    held_flag: Option<&str>,
    output: &mut Output<impl std::io::Write, impl std::io::Write>,
) -> StartedCase {
    start_at(
        server,
        wire,
        mode,
        session_directory(source),
        held_flag,
        "SYNTHETIC INPUT",
        output,
    )
    .await
}

fn session_directory(source: Option<&[u8]>) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let cwd = Path::new("/fixture");
    if let Some(bytes) = source {
        use sawyer_runtime_session::location;
        let path =
            location::image_path(&temp.path().join(location::cwd_segment(cwd)), "composition");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    temp
}

async fn wire_model(server: &server::Server, wire: &str) -> (Model, Arc<dyn ApiProvider>) {
    let base = server.url();
    let catalog =
        model_catalog::CatalogSource::new(&format!("{base}/agent/model-catalog")).unwrap();
    let model = catalog.fetch_models().await.unwrap().remove(0);
    let provider: Arc<dyn ApiProvider> = match wire {
        "anthropic-messages" => Arc::new(sawyer_ai::providers::anthropic::AnthropicProvider::new(
            &base,
            catalog.provider_client().unwrap(),
        )),
        "openai-completions" => Arc::new(OpenAiCompletionsProvider::new(&base).unwrap()),
        "openai-responses" => Arc::new(OpenAiResponsesProvider::new(&base).unwrap()),
        _ => unreachable!(),
    };
    assert_eq!(provider.api(), model.api);
    (model, provider)
}

async fn start_at(
    server: &server::Server,
    wire: &str,
    mode: &str,
    temp: tempfile::TempDir,
    held_flag: Option<&str>,
    prompt: &str,
    output: &mut Output<impl std::io::Write, impl std::io::Write>,
) -> StartedCase {
    let cwd = Path::new("/fixture");
    let (model, provider) = wire_model(server, wire).await;
    let mut argv = vec!["--mode", mode, "--resume", "composition"];
    argv.extend(held_flag);
    argv.push(prompt);
    let Parsed::Run(opts) = parse_args(&argv.into_iter().map(str::to_owned).collect::<Vec<_>>())
    else {
        panic!("valid argv")
    };
    let limits = NativeRunSettings::new(20, 1).unwrap();
    let mut session = native_session::open(temp.path(), cwd, SessionMode::from(&*opts), &limits)
        .await
        .unwrap();
    // These wire tests supply a per-server provider directly so concurrent
    // cases can exercise the same API against independent endpoints.
    crate::headless_setup::report_open(&mut session, output);
    crate::headless_setup::preflight_and_name(&session, &opts, output).unwrap();
    let inputs = NativeControllerInputs {
        model: NativeModelSettings {
            model,
            reasoning: None,
            temperature: None,
            max_tokens: None,
            session: SessionIds {
                session_id: Some(session.location.as_ref().unwrap().id.clone()),
                parent_session_id: None,
            },
            subagent_tag: None,
        },
        provider,
        tools: sawyer_agent::native_configuration::NativeTools::none(),
        tool_mode: ToolExecutionMode::Parallel,
        job_timeout: None,
        jobs: None,
        system: Arc::from("SYNTHETIC SYSTEM"),
        skills: None,
        compaction: None,
    };
    let config = configuration(
        inputs,
        Arc::new(|| 71),
        Arc::new(|_| future::ready(()).boxed()),
    );
    let prompt = UserMessage {
        content: UserContent::Text(opts.prompt.clone()),
        timestamp: 71,
    };
    let outcome = start_native(&session.composition, prompt, opts.held, config).unwrap();
    let StartOutcome::Started { completion, .. } = &outcome else {
        panic!("prompt was admitted but run did not start")
    };
    StartedCase {
        completion: completion.clone(),
        outcome,
        _session: session,
        _temp: temp,
    }
}

async fn stored_run(
    server: &server::Server,
    wire: &str,
    mode: &str,
    source: Option<&[u8]>,
    held_flag: Option<&str>,
) -> Capture {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut output = Output::new(mode == "json", &mut stdout, &mut stderr);
    let mut case = start_case(server, wire, mode, source, held_flag, &mut output).await;
    let (arrived, waiting) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    let children = async {
        assert_eq!(case.completion.read(), Completion::CompletedStored);
        arrived.send(()).unwrap();
        released.await.unwrap();
    };
    {
        let finish = output.finish_run(&mut case.outcome, children);
        tokio::pin!(finish);
        tokio::select! {
            result = &mut finish => panic!("returned before children finished: {result:?}"),
            arrived = waiting => arrived.unwrap(),
        }
        release.send(()).unwrap();
        assert_eq!(finish.await, End::Success);
    }
    let requests = server
        .requests
        .lock()
        .unwrap()
        .drain(..)
        .map(|r| {
            assert!(r.path.starts_with("/v1/"));
            assert!(!r.headers.is_empty());
            r.body
        })
        .collect();
    Capture {
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
        requests,
    }
}

fn events(lines: &str) -> Vec<Value> {
    lines
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test]
async fn platform_retry_then_success_renders_the_attempt_and_completes_stored() {
    for (wire, attempt_error) in WIRES {
        for mode in ["print", "json"] {
            for retry in [false, true] {
                let server = if retry {
                    server::Server::with_completion(wire, |attempt| attempt > 1)
                } else {
                    server::Server::new(wire, true)
                };
                let run = stored_run(&server, wire, mode, None, None).await;
                let attempts = if retry { 2 } else { 1 };
                assert_eq!(run.requests.len(), attempts);
                assert!(run
                    .requests
                    .iter()
                    .all(|r| r.to_string().contains("SYNTHETIC INPUT")));
                if mode == "print" {
                    assert_eq!(
                        run.stdout,
                        format!("{}\n", "visible partial".repeat(attempts)),
                        "{wire}/{retry}"
                    );
                    let expected = if retry {
                        format!("\n[error] {attempt_error}\n")
                    } else {
                        String::new()
                    };
                    assert_eq!(run.stderr, expected, "{wire}/{retry}");
                } else {
                    assert_eq!(run.stderr, "");
                    let events = events(&run.stdout);
                    assert_eq!(events.last().unwrap()["type"], "agent_end");
                    let replies: Vec<_> = events
                        .iter()
                        .filter(|e| {
                            e["type"] == "message_end" && e["message"]["role"] == "assistant"
                        })
                        .collect();
                    assert_eq!(replies.len(), attempts, "{wire}/{retry}");
                    if retry {
                        assert_eq!(replies[0]["message"]["errorMessage"], attempt_error);
                    }
                    assert_eq!(replies.last().unwrap()["message"]["stopReason"], "stop");
                    assert!(!events.iter().any(|e| e["type"] == "run_error"));
                }
            }
        }
    }
}

#[tokio::test]
async fn platform_unknown_tool_is_paired_once_on_each_provider_wire() {
    let source = include_bytes!("../tests/fixtures/held/unknown-held.session");
    let expected: Value = serde_json::from_str(include_str!(
        "../tests/fixtures/recovered_provider_requests.json"
    ))
    .unwrap();
    for (wire, _) in WIRES {
        let server = server::Server::new(wire, true);
        let run = stored_run(&server, wire, "json", Some(source), Some("--send-held")).await;
        assert_eq!(run.requests.len(), 1);
        assert_eq!(run.requests[0], expected[wire], "{wire}");
        assert!(run.stderr.is_empty());
        let events = events(&run.stdout);
        assert_eq!(events[0]["type"], "tool_recovery_required");
        assert_eq!(events[1]["type"], "agent_start");
    }
}

// The two writes belong to different sides of the run ownership boundary.
struct FailWrite(&'static [u8], usize);
impl std::io::Write for FailWrite {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes == self.0 {
            self.1 += 1;
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "fixture output closed",
            ))
        } else {
            Ok(bytes.len())
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn platform_failed_stdout_drains_the_stored_run_and_joins_children() {
    for (mode, failed_write) in [
        ("print", b"visible partial".as_slice()),
        ("print", b"\n".as_slice()),
        ("json", b"\n".as_slice()),
    ] {
        let mut writer = FailWrite(failed_write, 0);
        let mut stderr = Vec::new();
        let mut output = Output::new(mode == "json", &mut writer, &mut stderr);
        let server = server::Server::new("openai-completions", true);
        let mut case =
            start_case(&server, "openai-completions", mode, None, None, &mut output).await;
        let mut joined = false;
        let children = async {
            assert_eq!(case.completion.read(), Completion::CompletedStored);
            joined = true;
        };
        let end = output.finish_run(&mut case.outcome, children).await;
        assert_eq!(writer.1, 1);
        assert_eq!(end, End::Failure(None));
        assert_eq!(
            stderr,
            b"sawyer: could not write to stdout: fixture output closed\n"
        );
        assert!(joined);
        assert_eq!(case.completion.read(), Completion::CompletedStored);
    }
}

#[tokio::test]
async fn platform_saved_receipt_without_a_stream_skips_the_join_and_renders_h9() {
    use crate::headless_end::SAVED_BUT_NOT_STARTED;
    for mode in ["print", "json"] {
        let server = server::Server::new("openai-completions", true);
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut output = Output::new(mode == "json", &mut stdout, &mut stderr);
        let case = start_case(&server, "openai-completions", mode, None, None, &mut output).await;
        // Mapping fixture. The composition tests fail the real claim after
        // admission; here the receipt from an unpolled run supplies its id.
        let StartOutcome::Started {
            receipt, stream, ..
        } = case.outcome
        else {
            unreachable!()
        };
        drop(stream);
        let mut saved = StartOutcome::AcceptedButNotStarted {
            receipt,
            completion: Completion::StorageFailure,
        };
        let no_children = async { panic!("an unstarted run cannot have children") };
        assert_eq!(
            output.finish_run(&mut saved, no_children).await,
            End::Failure(Some(SAVED_BUT_NOT_STARTED.into()))
        );
        assert!(server.requests.lock().unwrap().is_empty());
        if mode == "print" {
            assert!(stdout.is_empty());
            assert_eq!(
                stderr,
                format!("sawyer: {SAVED_BUT_NOT_STARTED}\n").as_bytes()
            );
        } else {
            assert!(stderr.is_empty());
            let expected = serde_json::to_string(&AgentEvent::RunError {
                error: SAVED_BUT_NOT_STARTED.into(),
            })
            .unwrap();
            assert_eq!(stdout, format!("{expected}\n").as_bytes());
        }
    }
}

#[tokio::test]
async fn platform_failed_stderr_keeps_the_successful_retry_status() {
    let server = server::Server::with_completion("openai-completions", |attempt| attempt > 1);
    let mut stdout = Vec::new();
    let mut writer = FailWrite(b"\n[error] ", 0);
    let mut output = Output::new(false, &mut stdout, &mut writer);
    let mut case = start_case(
        &server,
        "openai-completions",
        "print",
        None,
        None,
        &mut output,
    )
    .await;
    let mut joined = false;
    let end = output
        .finish_run(&mut case.outcome, async {
            assert_eq!(case.completion.read(), Completion::CompletedStored);
            joined = true;
        })
        .await;
    assert_eq!(end, End::Success);
    assert_eq!(writer.1, 1);
    assert!(joined);
    assert_eq!(case.completion.read(), Completion::CompletedStored);
    assert_eq!(stdout, b"visible partialvisible partial\n");
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn platform_kept_partial_is_in_the_successor_request_on_each_wire() {
    let expected: Value =
        serde_json::from_str(include_str!("../tests/fixtures/kept_partial_requests.json")).unwrap();
    for (wire, _) in WIRES {
        for mode in ["print", "json"] {
            let make_output = || Output::new(mode == "json", std::io::sink(), std::io::sink());
            let server = server::Server::with_completion(wire, |attempt| attempt > 2);
            let temp = {
                let mut output = make_output();
                let mut first = start_case(&server, wire, mode, None, None, &mut output).await;
                let result = output
                    .finish_run(&mut first.outcome, future::ready(()))
                    .await;
                assert!(
                    matches!(result, End::Failure(_)),
                    "{wire}/{mode}: {result:?}"
                );
                first._temp
            };

            // A new invocation opens the same stored lane after the old lease drops.
            let mut output = make_output();
            let mut next = start_at(
                &server,
                wire,
                mode,
                temp,
                None,
                "NEW USER PROMPT",
                &mut output,
            )
            .await;
            assert_eq!(
                output
                    .finish_run(&mut next.outcome, future::ready(()))
                    .await,
                End::Success
            );
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.len(), 3, "{wire}/{mode}");
            assert_eq!(requests[0].body, expected[wire]["first"]);
            assert_eq!(
                requests[1].body, expected[wire]["first"],
                "retry on {wire}/{mode}"
            );
            assert_eq!(
                requests[2].body, expected[wire]["successor"],
                "new prompt on {wire}/{mode}"
            );
        }
    }
}

#[tokio::test]
async fn platform_cancelled_partial_reopens_with_the_same_visible_answer_on_each_wire() {
    // Generated by committing Cancel on the first text delta of a real owned
    // run. The source carries one kept partial and a terminal cancelled lane.
    let image = include_bytes!("../tests/fixtures/stopped_partial.session");
    let expected: Value =
        serde_json::from_str(include_str!("../tests/fixtures/kept_partial_requests.json")).unwrap();
    for (wire, _) in WIRES {
        for mode in ["print", "json"] {
            let server = server::Server::new(wire, true);
            let mut output = Output::new(mode == "json", std::io::sink(), std::io::sink());
            let mut run = start_at(
                &server,
                wire,
                mode,
                session_directory(Some(image)),
                None,
                "NEW USER PROMPT",
                &mut output,
            )
            .await;
            assert_eq!(
                output.finish_run(&mut run.outcome, future::ready(())).await,
                End::Success
            );
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.len(), 1, "{wire}/{mode}");
            assert_eq!(
                requests[0].body, expected[wire]["successor"],
                "{wire}/{mode}"
            );
        }
    }
}

#[path = "../tests/support/model_settings.rs"]
mod model_request_fixture;

#[tokio::test]
async fn platform_selected_settings_reach_a_real_provider_for_child_and_ephemeral_sessions() {
    use sawyer_ai::{register_api_provider_with_source, unregister_api_providers};

    // The other concurrent wire tests supply their providers directly. Only
    // this test exercises registry selection for the standard API names.
    const SOURCE: &str = "headless-startup-wire-test";
    struct Registrations;
    impl Drop for Registrations {
        fn drop(&mut self) {
            unregister_api_providers(SOURCE);
        }
    }
    for (wire, _) in WIRES {
        let server = server::Server::new(wire, true);
        let (model, provider) = wire_model(&server, wire).await;
        let _registration = Registrations;
        register_api_provider_with_source(provider, Some(SOURCE.into()));
        let models = vec![model];
        for mode in ["print", "json"] {
            for case in ["ephemeral", "child"] {
                let temp = tempfile::tempdir().unwrap();
                let root = temp.path().join("sessions");
                let cwd = temp.path();
                let settings = config::settings::Settings {
                    max_tokens: Some(149),
                    temperature: Some(0.375),
                    ..Default::default()
                };
                let mut argv = vec![
                    "--mode".to_owned(),
                    mode.into(),
                    "--thinking".into(),
                    "off".into(),
                ];
                if case == "child" {
                    let folder = root.join("--former-project--").join("subagents");
                    std::fs::create_dir_all(&folder).unwrap();
                    let path = folder.join("earlier.jsonl");
                    std::fs::write(&path, concat!(r#"{"type":"session","version":3,"id":"selected-child","cwd":"/former/project","timestamp":"2026-01-02T00:00:00Z","parentSession":"/older/parent.jsonl"}"#, "\n")).unwrap();
                    argv.extend([
                        "--session".to_owned(),
                        path.to_str().unwrap().to_owned(),
                        "--temperature".into(),
                        "0.75".into(),
                    ]);
                } else {
                    argv.push("--no-session".into());
                }
                argv.push("SYNTHETIC INPUT".into());
                let Parsed::Run(opts) = parse_args(&argv) else {
                    panic!("valid invocation")
                };
                let mut session = native_session::open(
                    &root,
                    cwd,
                    SessionMode::from(&*opts),
                    &NativeRunSettings::new(20, 1).unwrap(),
                )
                .await
                .unwrap();
                let mut output = Output::new(mode == "json", std::io::sink(), std::io::sink());
                let selected = crate::headless_setup::prepare(
                    &mut session,
                    &opts,
                    &models,
                    &settings,
                    &mut output,
                )
                .unwrap();
                let mut request = selected.settings;
                if case == "ephemeral" && wire == "openai-responses" {
                    let compat = request.model.compat.as_mut().unwrap();
                    compat.supports_responses_websocket = Some(true);
                }
                let config = configuration(
                    NativeControllerInputs {
                        model: session.inference_settings(request),
                        provider: selected.provider,
                        tools: sawyer_agent::native_configuration::NativeTools::none(),
                        tool_mode: ToolExecutionMode::Parallel,
                        job_timeout: None,
                        jobs: None,
                        system: Arc::from("SYNTHETIC SYSTEM"),
                        skills: None,
                        compaction: None,
                    },
                    Arc::new(|| 71),
                    Arc::new(|_| future::ready(()).boxed()),
                );
                let prompt = UserMessage {
                    content: UserContent::Text(opts.prompt.clone()),
                    timestamp: 71,
                };
                let mut run =
                    start_native(&session.composition, prompt, opts.held, config).unwrap();
                assert_eq!(
                    output.finish_run(&mut run, future::ready(())).await,
                    End::Success
                );
                let mut requests = server.requests.lock().unwrap();
                assert_eq!(requests.len(), 1);
                let request = requests.pop().unwrap();
                if wire.starts_with("openai-") {
                    let header = session.composition.session_metadata().unwrap().0;
                    assert_eq!(request.body["prompt_cache_key"], header.id);
                }
                model_request_fixture::assert_request(
                    wire,
                    case,
                    &request.path,
                    &request.body,
                    &request.headers,
                );
            }
        }
    }
}
