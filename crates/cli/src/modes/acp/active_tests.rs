use super::super::*;
#[path = "callback_trace.rs"]
mod callback_trace;
#[path = "display_trace.rs"]
mod display_trace;
use sawyer_agent::{
    native_configuration::NativeRunSettings,
    native_session::{self, SessionMode},
};

#[tokio::test]
async fn platform_shared_run_acknowledges_committed_controls_and_rejects_a_stale_command() {
    use sawyer_agent::{
        composition::{Completion, StartOutcome},
        native_admission::{start_native, HeldAction},
        native_configuration::{
            self, NativeControllerInputs, NativeModelSettings, NativeRunSettings,
        },
        native_session::{open, SessionMode},
    };
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sessions");
    let limits = NativeRunSettings::new(4, 0).unwrap();
    let mode = || SessionMode::Resume("acp-controls".into());
    let mut acp = fixture(directory.path(), SessionMode::Ephemeral).await;
    let opened = open(&root, directory.path(), mode(), &limits)
        .await
        .unwrap();
    let (clock, delay) = native_configuration::production_timing();
    let config = native_configuration::configuration(
        NativeControllerInputs {
            provider: Arc::new(
                sawyer_ai::OpenAiCompletionsProvider::new("http://127.0.0.1:0").unwrap(),
            ),
            model: NativeModelSettings {
                model: acp.model.clone(),
                reasoning: None,
                temperature: None,
                max_tokens: None,
                session: Default::default(),
                subagent_tag: None,
            },
            system: Arc::from(""),
            tools: sawyer_agent::native_configuration::NativeTools::none(),
            tool_mode: sawyer_agent::ToolExecutionMode::Parallel,
            job_timeout: None,
            jobs: None,
            compaction: None,
            skills: None,
        },
        clock,
        delay,
    );
    let StartOutcome::Started {
        mut stream,
        completion,
        ..
    } = start_native(
        &opened.composition,
        user_message("prompt".into(), None),
        HeldAction::Refuse,
        config,
    )
    .unwrap()
    else {
        panic!("expected a running prompt")
    };

    assert_eq!(stream.pending_message_count().unwrap(), 0);
    for (command, id, expected) in [
        ("steer_current", "s", 1),
        ("follow_up", "f", 2),
        ("abort", "a", 2),
    ] {
        let method = if command == "abort" {
            "session/cancel".into()
        } else {
            format!("_dev.sawyer/{command}")
        };
        let line = json!({"jsonrpc":"2.0","method":method,"id":id,"params":{"sessionId":"s","runId":1,"message":command}});
        acp.handle_during_stream(&line.to_string(), &mut stream)
            .await;
        let ack: Value = serde_json::from_slice(&acp.out).unwrap();
        assert_eq!(ack, server::result(&json!(id), json!({})));
        acp.out.clear();
        assert_eq!(stream.pending_message_count().unwrap(), expected);
    }

    let (_tx, mut rx) = mpsc::unbounded_channel();
    acp.drive(&mut stream, &mut rx).await;
    assert_eq!(
        completion.read(),
        Completion::RunFailed("run cancelled".into())
    );
    let events: Vec<Value> = serde_json::Deserializer::from_slice(&acp.out)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e["params"]["event"]["type"] == "agent_end")
            .count(),
        1
    );
    acp.out.clear();
    acp.handle_during_stream(
        r#"{"jsonrpc":"2.0","method":"_dev.sawyer/steer_current","id":"old","params":{"sessionId":"s","runId":1,"message":"stale"}}"#,
        &mut stream,
    )
    .await;
    let refusal: Value = serde_json::from_slice(&acp.out).unwrap();
    assert_eq!(refusal["id"], "old");
    assert!(refusal.get("result").is_none());
    assert!(refusal["error"]["message"]
        .as_str()
        .unwrap()
        .contains("stale stream ticket"));

    let before = opened.composition.held_inputs().unwrap().checkpoint;
    assert_eq!(before.rounds, 0);
    assert!(!before.owner_active);
    drop(stream);
    drop(opened);
    let reopened = open(&root, directory.path(), mode(), &limits)
        .await
        .unwrap();
    let view = reopened.composition.held_inputs().unwrap();
    assert_eq!(before.controls, view.checkpoint.controls);
    assert_eq!(view.ids.len(), 2); // Reopen retains the prompt and follow-up, not the run-bound steer.
}

#[tokio::test]
async fn platform_stdin_eof_aborts_once_and_drains_the_last_event() {
    use futures::channel::oneshot;
    use sawyer_agent::AgentEventStream;

    struct WaitingPrompt {
        events: AgentEventStream,
        cancelled: Option<oneshot::Sender<()>>,
    }
    impl ActivePrompt for WaitingPrompt {
        type Events = AgentEventStream;
        fn events(&mut self) -> &mut Self::Events {
            &mut self.events
        }
        fn submit(&mut self, control: RunControl) -> Result<(), String> {
            assert!(matches!(control, RunControl::Abort));
            self.cancelled
                .take()
                .expect("exactly one abort")
                .send(())
                .unwrap();
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let mut acp = fixture(dir.path(), SessionMode::Ephemeral).await;
    let (cancelled, wait) = oneshot::channel();
    let mut prompt = WaitingPrompt {
        cancelled: Some(cancelled),
        events: AgentEventStream::new(futures::stream::once(async move {
            wait.await.unwrap();
            tokio::task::yield_now().await;
            AgentEvent::AgentEnd {
                messages: Vec::new(),
            }
        })),
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    drop(tx);
    acp.drive(&mut prompt, &mut rx).await;
    assert!(acp.stdin_closed && !acp.streaming);
    assert!(prompt.cancelled.is_none());
    assert_eq!(
        serde_json::from_slice::<Value>(&acp.out).unwrap()["params"]["event"]["type"],
        "agent_end"
    );
}

#[tokio::test]
async fn platform_prebind_run_error_reaches_acp_without_an_agent_end() {
    struct BeforeBind(sawyer_agent::AgentEventStream);
    impl ActivePrompt for BeforeBind {
        type Events = sawyer_agent::AgentEventStream;
        fn events(&mut self) -> &mut Self::Events {
            &mut self.0
        }
        fn submit(&mut self, _: RunControl) -> Result<(), String> {
            unreachable!("no command sent")
        }
    }

    // The controller entry test exercises the real mismatched revision. RPC
    // installs its own revision at admission, so exercise this wire form at
    // the stream boundary without introducing a second revision in the CLI.
    let reason = "controller policy revision does not match the session";
    let mut prompt = BeforeBind(sawyer_agent::AgentEventStream::new(futures::stream::iter(
        [AgentEvent::RunError {
            error: reason.into(),
        }],
    )));
    let dir = tempfile::tempdir().unwrap();
    let mut acp = fixture(dir.path(), SessionMode::Ephemeral).await;
    let (_tx, mut rx) = mpsc::unbounded_channel();
    let reported = acp.drive(&mut prompt, &mut rx).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&acp.out).unwrap()["params"]["event"],
        json!({"type":"run_error","error":reason})
    );
    assert_eq!(
        reported.finish(
            sawyer_agent::native_completion::NativeRunEnd::RunFailed(reason.into()),
            true
        ),
        End::Failure(None)
    );
}

#[tokio::test]
async fn platform_command_after_agent_end_waits_for_prompt_release() {
    use futures::FutureExt;
    struct Prompt(futures::channel::mpsc::UnboundedReceiver<AgentEvent>);
    impl ActivePrompt for Prompt {
        type Events = futures::channel::mpsc::UnboundedReceiver<AgentEvent>;
        fn events(&mut self) -> &mut Self::Events {
            &mut self.0
        }
        fn submit(&mut self, _: RunControl) -> Result<(), String> {
            panic!("run already ended")
        }
    }

    let home = tempfile::tempdir().unwrap();
    let mut acp = fixture(home.path(), SessionMode::Ephemeral).await;
    let (events, stream) = futures::channel::mpsc::unbounded();
    let mut prompt = Prompt(stream);
    let (commands, mut rx) = mpsc::unbounded_channel();
    let mut drive = Box::pin(acp.drive(&mut prompt, &mut rx));
    events
        .unbounded_send(AgentEvent::AgentEnd { messages: vec![] })
        .unwrap();
    assert!(drive.as_mut().now_or_never().is_none());
    let next = r#"{"jsonrpc":"2.0","method":"session/prompt","id":"after-end"}"#;
    commands.send(next.to_owned()).unwrap();
    assert!(drive.as_mut().now_or_never().is_none());
    drop(events);
    drive.await;
    assert_eq!(rx.try_recv().as_deref(), Ok(next));
}

async fn fixture(directory: &std::path::Path, mode: SessionMode) -> Session<Vec<u8>> {
    let model = Model {
        id: "restored-model".into(),
        name: "Fixture".into(),
        api: sawyer_ai::Api::from("openai-completions"),
        provider: sawyer_ai::Provider::from("local"),
        base_url: String::new(),
        reasoning: true,
        thinking_level_map: None,
        input: vec![],
        cost: sawyer_ai::ModelCost::default(),
        context_window: 8192,
        max_tokens: 4096,
        headers: None,
        compat: None,
    };
    let limits = NativeRunSettings::new(4, 1).unwrap();
    let session = native_session::open(directory, directory, mode, &limits)
        .await
        .unwrap();
    let (approvals, approval_events) = approval::Approvals::new(Default::default());
    let ask_broker = Arc::new(AskBroker::new());
    let ask_events = ask_broker.subscribe();
    let jobs = session
        .composition
        .create_job_supervisor(sawyer_agent::JobLimits::default());
    Session {
        jobs,
        job_timeout: std::time::Duration::from_secs(30),
        cwd: directory.into(),
        setup: server::Setup {
            id: json!(1),
            session: "s".into(),
            method: "session/new".into(),
            params: json!({}),
            capabilities: json!({"_meta":{"dev.sawyer/host":1}}),
            path: None,
        },
        run_id: Some(json!(1)),
        request_id: Some(json!(1)),
        steering_ids: vec![],
        callbacks: HashMap::new(),
        open_tools: Vec::new(),
        unknown_tools: Vec::new(),
        questions: HashMap::new(),
        mode: "agent".into(),
        title_set: false,
        stop: "end_turn",
        tools: vec![],
        system_prompt: String::new(),
        models: vec![model.clone()],
        model,
        reasoning: None,
        temperature: None,
        max_tokens: None,
        session,
        skills: None,
        remote: None,
        follow_up: FollowUpPacing::new(true),
        auto_compaction: true,
        compaction_settings: CompactionSettings::default(),
        out: Vec::new(),
        out_buf: Vec::new(),
        streaming: false,
        stdin_closed: false,
        woke_group: false,
        ask_broker,
        ask_events,
        approvals,
        approval_events,
    }
}
