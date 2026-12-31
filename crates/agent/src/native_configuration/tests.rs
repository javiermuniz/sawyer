use super::*;
use crate::{composition::*, native_admission::*, test_support::fixture};
use futures::{executor::block_on, future, stream, FutureExt, StreamExt};
use sawyer_ai::{
    AssistantMessageEvent, AssistantMessageEventStream, Context, Message, StopReason, UserContent,
    UserMessage,
};
use sawyer_runtime::{
    protocol::*,
    store::{MemoryStore, Runtime},
};
use sawyer_runtime_host::controller::Controller;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

struct Capture {
    api: String,
    requests: Mutex<Vec<(Context, SimpleStreamOptions)>>,
    replies: Mutex<std::collections::VecDeque<AssistantMessage>>,
}
impl Capture {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            api: format!("configuration-{}", uuid::Uuid::new_v4()),
            requests: Mutex::new(Vec::new()),
            replies: Mutex::new(std::collections::VecDeque::new()),
        })
    }
}
impl ApiProvider for Capture {
    fn api(&self) -> &str {
        &self.api
    }
    fn stream(&self, _: &Model, _: &Context, _: StreamOptions) -> AssistantMessageEventStream {
        panic!("simple only")
    }
    fn stream_simple(
        &self,
        model: &Model,
        context: &Context,
        options: SimpleStreamOptions,
    ) -> AssistantMessageEventStream {
        self.requests
            .lock()
            .unwrap()
            .push((context.clone(), options));
        let message =
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| AssistantMessage {
                    api: self.api.clone(),
                    provider: model.provider.clone(),
                    model: model.id.clone(),
                    stop_reason: StopReason::Stop,
                    content: vec![sawyer_ai::AssistantContent::Text(sawyer_ai::TextContent {
                        text: "done".into(),
                        text_signature: None,
                    })],
                    ..Default::default()
                });
        let event = if message.stop_reason == StopReason::Error {
            AssistantMessageEvent::Error {
                reason: StopReason::Error,
                error: message,
            }
        } else {
            AssistantMessageEvent::Done {
                reason: message.stop_reason,
                message,
            }
        };
        AssistantMessageEventStream::new(stream::iter([event]))
    }
}

fn model(provider: &Capture) -> Model {
    let mut model = crate::test_support::host::configuration(Arc::new(
        crate::test_support::host::Provider::default(),
    ))
    .model
    .model;
    model.api = provider.api.clone();
    model.reasoning = true;
    model
}
fn inputs(provider: Arc<Capture>) -> NativeControllerInputs {
    NativeControllerInputs {
        model: NativeModelSettings {
            model: model(&provider),
            reasoning: Some(ThinkingLevel::High),
            temperature: Some(0.25),
            max_tokens: Some(137),
            session: SessionIds {
                session_id: Some("session".into()),
                parent_session_id: Some("parent".into()),
            },
            subagent_tag: Some("child".into()),
        },
        provider,
        system: Arc::from("system"),
        tools: NativeTools::none(),
        tool_mode: ToolExecutionMode::Parallel,
        job_timeout: None,
        jobs: None,
        compaction: None,
        skills: None,
    }
}
fn configured(provider: Arc<Capture>) -> Configuration {
    configuration(
        inputs(provider),
        Arc::new(|| 71),
        Arc::new(|_| future::ready(()).boxed()),
    )
}
fn prompt() -> UserMessage {
    UserMessage {
        content: UserContent::Text("question".into()),
        timestamp: 71,
    }
}
fn options(value: &StreamOptions) -> Value {
    let StreamOptions {
        temperature,
        max_tokens,
        signal,
        api_key,
        transport,
        cache_retention,
        session_id,
        parent_session_id,
        timeout_ms,
        websocket_connect_timeout_ms,
        max_retries,
        max_retry_delay_ms,
        headers,
        metadata,
        env,
    } = value;
    json!({"temperature":temperature,"max_tokens":max_tokens,"signal":signal.is_some(),"api_key":api_key,"transport":transport,"cache_retention":cache_retention,"session_id":session_id,"parent_session_id":parent_session_id,"timeout_ms":timeout_ms,"websocket_connect_timeout_ms":websocket_connect_timeout_ms,"max_retries":max_retries,"max_retry_delay_ms":max_retry_delay_ms,"headers":headers,"metadata":metadata,"env":env})
}

#[test]
fn captured_main_options_preserve_identity_and_summary_options_are_independent() {
    for tagged in [false, true] {
        for system in ["", "system"] {
            let provider = Capture::new();
            let mut selected = inputs(provider.clone());
            selected.system = Arc::from(system);
            selected.compaction = Some(CompactionSettings::default());
            if !tagged {
                selected.model.session = SessionIds::default();
                selected.model.subagent_tag = None;
            }
            let config = configuration(
                selected,
                Arc::new(|| 71),
                Arc::new(|_| future::ready(()).boxed()),
            );
            let mut expected_summary = options(&config.model.options.base);
            expected_summary["temperature"] = Value::Null;
            expected_summary["max_tokens"] = Value::Null;
            assert_eq!(options(&config.context.options), expected_summary);
            assert!(config.model.options.thinking_budgets.is_none());
            assert_eq!(config.context.reasoning, Some(ThinkingLevel::Low));
            let expected_options = options(&StreamOptions {
                session_id: tagged.then(|| "session".into()),
                parent_session_id: tagged.then(|| "parent".into()),
                headers: tagged
                    .then(|| [(crate::config::SUBAGENT_ID_HEADER.into(), "child".into())].into()),
                max_tokens: Some(137),
                temperature: Some(0.25),
                ..Default::default()
            });
            assert_eq!(options(&config.model.options.base), expected_options);
            let revision = config.tools.lists.revision();
            let settings = NativeRunSettings::new(10, 3).unwrap();
            let session = block_on(Composition::ephemeral(
                fixture::natural_with_limits(fixture::Natural::Clean, settings.limits()),
                settings.limits(),
                revision,
            ))
            .unwrap()
            .0;
            let StartOutcome::Started {
                stream, completion, ..
            } = start_native(&session, prompt(), HeldAction::Refuse, config).unwrap()
            else {
                panic!("started")
            };
            block_on(stream.collect::<Vec<_>>());
            assert_eq!(completion.read(), Completion::CompletedVolatile);
            let requests = provider.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0].0,
                Context {
                    system_prompt: (!system.is_empty()).then(|| system.to_owned()),
                    messages: vec![Message::User(prompt())],
                    tools: None,
                }
            );
            let mut actual = options(&requests[0].1.base);
            // The controller owns its operation signal; native caller supplied None.
            assert_eq!(actual["signal"], true);
            actual["signal"] = json!(false);
            assert_eq!(actual, expected_options);
            assert_eq!(requests[0].1.reasoning, Some(ThinkingLevel::High));
        }
    }
}

#[test]
fn construction_does_no_work_and_mismatch_refuses_before_admission() {
    let provider = Capture::new();
    let mut selected = inputs(provider.clone());
    selected.model.model.api = "wrong".into();
    let clock_read = Arc::new(AtomicBool::new(false));
    let read = clock_read.clone();
    let config = configuration(
        selected,
        Arc::new(move || {
            read.store(true, Ordering::SeqCst);
            71
        }),
        Arc::new(|_| panic!("no delay")),
    );
    assert!(!clock_read.load(Ordering::SeqCst));
    let revision = config.tools.lists.revision();
    let cp = fixture::natural(fixture::Natural::Clean);
    let session = block_on(Composition::ephemeral(
        cp.clone(),
        cp.limits.clone(),
        revision,
    ))
    .unwrap()
    .0;
    let before = session.held_inputs().unwrap().checkpoint;
    assert!(matches!(
        start_native(&session, prompt(), HeldAction::Refuse, config),
        Err(NativeAdmissionError::Composition(
            crate::composition::Error::Configuration(_)
        ))
    ));
    assert_eq!(*before, *session.held_inputs().unwrap().checkpoint);
    assert!(provider.requests.lock().unwrap().is_empty());
    assert!(!clock_read.load(Ordering::SeqCst));
}

#[test]
fn explicit_limits_survive_service_and_successor_and_zero_is_not_normalized() {
    for (rounds, retries) in [(0, 0), (5, 2), (usize::MAX as u64, u32::MAX)] {
        let settings = NativeRunSettings::new(rounds, retries).unwrap();
        let cp = fixture::natural_with_limits(fixture::Natural::Clean, settings.limits());
        assert_eq!(cp.limits, settings.limits());
        assert_eq!(cp.limits.tools, u64::MAX);
        assert_eq!(cp.limits.parallel, usize::MAX);
        let provider = Capture::new();
        let config = configured(provider.clone());
        let session = block_on(Composition::ephemeral(
            cp,
            settings.limits(),
            config.tools.lists.revision(),
        ))
        .unwrap()
        .0;
        let outcome = start_native(&session, prompt(), HeldAction::Refuse, config).unwrap();
        if let StartOutcome::Started { stream, .. } = outcome {
            let _ = block_on(stream.collect::<Vec<_>>());
        }
        assert_eq!(
            session.held_inputs().unwrap().checkpoint.limits,
            settings.limits()
        );
        assert_eq!(
            provider.requests.lock().unwrap().len(),
            usize::from(rounds != 0)
        );
    }
    if usize::BITS < 64 {
        assert!(matches!(
            NativeRunSettings::new(u64::MAX, 0),
            Err(NativeSettingsError::RoundLabel)
        ));
    }
    assert_eq!(crate::config::DEFAULT_MAX_TURNS, 100);
    assert_eq!(crate::config::DEFAULT_MAX_RETRIES, 3);
}

#[test]
fn classification_reuses_structured_retry_and_overflow_veto() {
    let provider = Capture::new();
    let config = configured(provider);
    for (text, structured, transient, overflow) in [
        ("overloaded", false, false, false),
        ("overloaded", true, true, false),
        ("CONTEXT LENGTH exceeded", true, false, true),
        ("billing problem", true, false, false),
    ] {
        let message = AssistantMessage {
            stop_reason: StopReason::Error,
            error_message: Some(text.into()),
            failure: structured.then(|| {
                Box::new(sawyer_ai::types::ProviderFailure {
                    class: sawyer_ai::types::FailureClass::Service,
                    status: Some(503),
                    retry_after_ms: None,
                })
            }),
            ..Default::default()
        };
        let actual = (config.model.classify_failure)(&message);
        assert_eq!((actual.transient, actual.overflow), (transient, overflow));
    }
}

struct PendingDelay(Arc<AtomicBool>);
impl Drop for PendingDelay {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}
impl std::future::Future for PendingDelay {
    type Output = ();
    fn poll(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        std::task::Poll::Pending
    }
}

#[test]
fn durable_cancel_drops_nonzero_controlled_delay_without_waiting() {
    let provider = Capture::new();
    provider
        .replies
        .lock()
        .unwrap()
        .push_back(AssistantMessage {
            stop_reason: StopReason::Error,
            error_message: Some("busy".into()),
            failure: Some(Box::new(sawyer_ai::types::ProviderFailure {
                class: sawyer_ai::types::FailureClass::Service,
                status: Some(503),
                retry_after_ms: None,
            })),
            ..Default::default()
        });
    let mut config = configured(provider.clone());
    let dropped = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(AtomicBool::new(false));
    let observed = entered.clone();
    let released = dropped.clone();
    config.delay = Arc::new(move |ms| {
        assert_eq!(ms, 2000);
        observed.store(true, Ordering::SeqCst);
        Box::pin(PendingDelay(released.clone()))
    });
    let mut cp = fixture::natural(fixture::Natural::Clean);
    cp.change_policy_revision(config.tools.lists.revision().to_string())
        .unwrap();
    fixture::admit(&mut cp, "input", ControlKind::Steer(fixture::user("input")));
    let lane = cp.lane.clone();
    let scope = cp.scope.clone();
    let runtime = Runtime::open(cp, Box::new(MemoryStore)).unwrap();
    let mut stream = Controller::new(config)
        .unwrap()
        .run_owned(runtime.claim().unwrap());
    loop {
        match stream.next().now_or_never() {
            Some(Some(_)) => {}
            None => break,
            Some(None) => panic!("ended before delay"),
        }
    }
    assert!(entered.load(Ordering::SeqCst));
    assert!(!dropped.load(Ordering::SeqCst));
    runtime
        .admit(AdmittedControl {
            id: Id("cancel".into()),
            lane,
            scope,
            principal: "fixture".into(),
            kind: ControlKind::Cancel,
        })
        .unwrap();
    let mut ended = false;
    for _ in 0..30 {
        match stream.next().now_or_never() {
            Some(Some(_)) => {}
            Some(None) => {
                ended = true;
                break;
            }
            None => panic!("cancel waited for the timer"),
        }
    }
    assert!(ended);
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert!(!runtime.snapshot_shared().unwrap().owner_active);
}

#[test]
fn owner_prompts_are_identical_and_production_zero_delay_is_ready() {
    let config = configured(Capture::new());
    let old = crate::compaction::prompts();
    let new = config.context.prompts;
    assert_eq!(
        (
            &*new.system,
            &*new.summarize,
            &*new.update,
            &*new.omitted,
            &*new.summary_prefix,
            &*new.summary_suffix
        ),
        (
            old.system,
            old.summarize,
            old.update,
            old.omitted,
            old.summary_prefix,
            old.summary_suffix
        )
    );
    let (_, delay) = production_timing();
    assert!(delay(0).now_or_never().is_some());
}

struct NamedTool {
    name: &'static str,
    mode: Option<ToolExecutionMode>,
    calls: Arc<Mutex<Vec<String>>>,
}
#[async_trait::async_trait]
impl crate::AgentTool for NamedTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "fixture"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{}})
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        self.mode
    }
    async fn execute(
        &self,
        _: &str,
        _: Value,
        signal: Option<AbortSignal>,
        _: Option<crate::ToolProgressSender>,
    ) -> Result<crate::AgentToolResult, sawyer_tools::ToolError> {
        assert!(signal.is_some());
        self.calls.lock().unwrap().push(self.name.into());
        Ok(crate::AgentToolResult::text(self.name))
    }
}

#[test]
fn selected_tool_order_modes_and_fixed_clock_reach_real_dispatch() {
    for global in [ToolExecutionMode::Parallel, ToolExecutionMode::Sequential] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let provider = Capture::new();
        provider
            .replies
            .lock()
            .unwrap()
            .push_back(AssistantMessage {
                stop_reason: StopReason::ToolUse,
                content: ["z", "a"]
                    .into_iter()
                    .map(|name| {
                        sawyer_ai::AssistantContent::ToolCall(sawyer_ai::ToolCall {
                            id: name.into(),
                            name: name.into(),
                            arguments: json!({}),
                            thought_signature: None,
                        })
                    })
                    .collect(),
                ..Default::default()
            });
        let mut selected = inputs(provider.clone());
        selected.tool_mode = global;
        let bound: Vec<_> = vec![
            sawyer_tools::native_tool::SelectedTool::Native(Arc::new(NamedTool {
                name: "z",
                mode: None,
                calls: calls.clone(),
            })),
            sawyer_tools::native_tool::SelectedTool::Native(Arc::new(NamedTool {
                name: "a",
                mode: Some(ToolExecutionMode::Sequential),
                calls: calls.clone(),
            })),
        ]
        .into_iter()
        .map(|tool| tool.bind(global))
        .collect();
        assert_eq!(
            bound
                .iter()
                .map(|(t, mode)| (t.definition().name, *mode))
                .collect::<Vec<_>>(),
            vec![
                ("z".into(), global),
                ("a".into(), ToolExecutionMode::Sequential)
            ]
        );
        selected.tools = NativeTools::fixed(bound.into_iter().map(Into::into).collect()).unwrap();
        let config = configuration(
            selected,
            Arc::new(|| 71),
            Arc::new(|_| future::ready(()).boxed()),
        );
        let cp = fixture::natural(fixture::Natural::Clean);
        let session = block_on(Composition::ephemeral(
            cp.clone(),
            cp.limits,
            config.tools.lists.revision(),
        ))
        .unwrap()
        .0;
        let StartOutcome::Started {
            stream, completion, ..
        } = start_native(&session, prompt(), HeldAction::Refuse, config).unwrap()
        else {
            panic!("started")
        };
        let events = block_on(stream.collect::<Vec<_>>());
        assert_eq!(
            completion.read(),
            Completion::CompletedVolatile,
            "{events:?}"
        );
        assert_eq!(*calls.lock().unwrap(), vec!["z", "a"]);
        let requests = provider.requests.lock().unwrap();
        assert_eq!(
            requests[0]
                .0
                .tools
                .as_ref()
                .unwrap()
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            vec!["z", "a"]
        );
        let results: Vec<_> = requests[1]
            .0
            .messages
            .iter()
            .filter_map(|m| {
                if let Message::ToolResult(result) = m {
                    Some(result)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.timestamp == 71));
    }
}

#[test]
fn platform_compaction_cutoff_ends_when_the_same_session_is_reopened() {
    use sawyer_ai::providers::faux::{faux_assistant_message, faux_text, register_faux_provider};
    let provider = Capture::new();
    let settings = CompactionSettings {
        threshold_percent: 1,
        reserve_tokens: 128,
        keep_recent_tokens: 1,
        ..Default::default()
    };
    let config = || {
        let mut selected = inputs(provider.clone());
        selected.compaction = Some(settings);
        configuration(
            selected,
            Arc::new(|| 71),
            Arc::new(|_| future::ready(()).boxed()),
        )
    };
    let root = tempfile::tempdir().unwrap();
    let cp = fixture::natural(fixture::Natural::Clean);
    let limits = cp.limits.clone();
    let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
        cp.scope.clone(),
        limits.clone(),
    ));
    let repository = || {
        sawyer_runtime::repository::native::open(
            root.path(),
            std::path::Path::new("folder"),
            "composition",
            profile.clone(),
        )
        .unwrap()
    };
    repository().create(cp).unwrap();
    let open = || {
        block_on(Composition::open(
            repository(),
            limits.clone(),
            config().tools.lists.revision(),
        ))
        .unwrap()
        .0
    };
    let turn = |session: &Composition| {
        let input = UserMessage {
            content: UserContent::Text("retained history ".repeat(100)),
            timestamp: 71,
        };
        let StartOutcome::Started {
            stream, completion, ..
        } = start_native(session, input, HeldAction::Refuse, config()).unwrap()
        else {
            panic!("not started")
        };
        let events = block_on(stream.collect::<Vec<_>>());
        assert_eq!(completion.read(), Completion::CompletedStored, "{events:?}");
        events
    };
    let main_reply = || AssistantMessage {
        usage: sawyer_ai::Usage {
            input: 2000,
            total_tokens: 2000,
            ..Default::default()
        },
        ..faux_assistant_message(vec![faux_text("normal answer")], StopReason::Stop)
    };
    let session = open();
    provider.replies.lock().unwrap().push_back(main_reply());
    turn(&session);
    for attempt in 1..=3 {
        let cutoff =
            || faux_assistant_message(vec![faux_text("partial summary")], StopReason::Length);
        provider
            .replies
            .lock()
            .unwrap()
            .extend([cutoff(), cutoff(), main_reply()]);
        let before = provider.requests.lock().unwrap().len();
        let events = turn(&session);
        assert_eq!(
            provider.requests.lock().unwrap().len() - before,
            3,
            "two summary calls and one normal call"
        );
        let errors: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                crate::AgentEvent::CompactionFailed { error } => Some(error),
                _ => None,
            })
            .collect();
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].contains("Automatic compaction disabled"),
            attempt == 3
        );
    }
    let regular_turn = || {
        provider.replies.lock().unwrap().push_back(main_reply());
        let before = provider.requests.lock().unwrap().len();
        let events = turn(&session);
        assert!(!events.iter().any(|e| matches!(
            e,
            crate::AgentEvent::CompactionStart { .. }
                | crate::AgentEvent::CompactionFailed { .. }
                | crate::AgentEvent::Compaction { .. }
        )));
        assert_eq!(provider.requests.lock().unwrap().len() - before, 1);
    };
    regular_turn();
    let manual = register_faux_provider(Default::default());
    manual.set_responses(vec![faux_assistant_message(
        vec![faux_text("manual summary")],
        StopReason::Stop,
    )
    .into()]);
    assert!(
        block_on(session.compact_idle(manual.get_model(), &settings, None))
            .unwrap()
            .is_some()
    );
    manual.unregister();
    regular_turn();
    drop(session);
    let events = turn(&open());
    assert!(
        events
            .iter()
            .any(|e| matches!(e, crate::AgentEvent::Compaction { .. })),
        "{events:?}"
    );
}

#[test]
fn configured_session_compacts_and_retries_a_size_refusal_once() {
    let provider = Capture::new();
    let overflow = || AssistantMessage {
        stop_reason: StopReason::Error,
        error_message: Some("CONTEXT LENGTH exceeded".into()),
        ..Default::default()
    };
    let summary = AssistantMessage {
        content: vec![sawyer_ai::AssistantContent::Text(sawyer_ai::TextContent {
            text: "short summary".into(),
            text_signature: None,
        })],
        stop_reason: StopReason::Stop,
        ..Default::default()
    };
    let history = [
        Message::User(UserMessage {
            content: UserContent::Text("history ".repeat(1024)),
            timestamp: 1,
        }),
        Message::Assistant(AssistantMessage {
            content: vec![sawyer_ai::AssistantContent::Text(sawyer_ai::TextContent {
                text: "prior answer".into(),
                text_signature: None,
            })],
            timestamp: 2,
            ..Default::default()
        }),
    ];
    let compaction = CompactionSettings {
        enabled: true,
        threshold_percent: 50,
        reserve_tokens: 128,
        keep_recent_tokens: 1,
    };
    let mut selected = inputs(provider.clone());
    selected.model.model.context_window = 1_000_000;
    selected.compaction = Some(compaction);
    provider
        .replies
        .lock()
        .unwrap()
        .extend([overflow(), summary, overflow()]);
    let mut source = format!(
        "{}\n",
        json!({"type":"session","version":3,"id":"overflow","cwd":"scope","timestamp":"created"})
    );
    for (n, message) in history.iter().enumerate() {
        source.push_str(&format!("{}\n",json!({"type":"message","id":format!("h{n}"),"parentId":n.checked_sub(1).map(|i|format!("h{i}")),"timestamp":"then","message":message})));
    }
    let doc = sawyer_runtime_session::session::legacy::LegacyDocument::decode(
        source.as_bytes(),
        "overflow",
    )
    .unwrap();
    let settings = NativeRunSettings::new(10, 3).unwrap();
    let cp =
        sawyer_runtime_session::runtime_import::convert(&doc, "scope", settings.limits()).unwrap();
    assert_eq!(cp.context.as_ref().unwrap().overflow_retries, 1);
    let config = configuration(
        selected,
        Arc::new(|| 71),
        Arc::new(|_| future::ready(()).boxed()),
    );
    let revision = config.tools.lists.revision();
    let (session, _) = block_on(Composition::ephemeral(cp, settings.limits(), revision)).unwrap();
    let StartOutcome::Started {
        stream, completion, ..
    } = start_native(&session, prompt(), HeldAction::Refuse, config).unwrap()
    else {
        panic!("started")
    };
    let events = block_on(stream.collect::<Vec<_>>());
    assert_eq!(
        completion.read(),
        Completion::BudgetEnd(Some(BudgetReason::ContextOverflow))
    );
    // The headless completion table maps this budget reason to failure exit;
    // it is not the clean ModelRounds/MaxTurns case and needs no RunError here.
    assert_eq!(
        provider.requests.lock().unwrap().len(),
        3,
        "main refusal, one summary, second main refusal"
    );
    assert!(events
        .iter()
        .any(|e| matches!(e, crate::AgentEvent::CompactionStart { overflow: true })));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, crate::AgentEvent::Compaction { .. }))
            .count(),
        1
    );
    assert!(!events
        .iter()
        .any(|e| matches!(e, crate::AgentEvent::RunError { .. })));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests[0].1.base.max_tokens, Some(137));
    // Context preparation budgets the summary output from the 128-token reserve.
    assert_eq!(requests[1].1.base.max_tokens, Some(102));
    assert_eq!(requests[2].1.base.max_tokens, Some(137));
    assert!(provider.replies.lock().unwrap().is_empty());
}

fn error_response(message: &str) -> AssistantMessage {
    AssistantMessage {
        stop_reason: StopReason::Error,
        error_message: Some(message.to_string()),
        ..Default::default()
    }
}

fn transient_response(message: &str) -> AssistantMessage {
    let mut response = error_response(message);
    response.failure = Some(Box::new(sawyer_ai::types::ProviderFailure {
        class: sawyer_ai::types::FailureClass::Service,
        status: Some(503),
        retry_after_ms: None,
    }));
    response
}

#[test]
fn retry_requires_structured_transient_and_rejects_permanent_errors() {
    use sawyer_ai::types::FailureClass as C;
    for text in [
        "connection error 500",
        "429 rate limit",
        "provider returned error",
    ] {
        assert!(!is_transient_error(&error_response(text)));
    }
    for text in [
        "billing",
        "insufficient_quota",
        "invalid request",
        "authentication",
        "context length",
        "model refusal",
    ] {
        assert!(!is_transient_error(&transient_response(text)));
    }
    for class in [
        C::Transport,
        C::Timeout,
        C::RateLimit,
        C::Service,
        C::Permanent,
    ] {
        let mut message = transient_response("opaque failure");
        message.failure.as_mut().unwrap().class = class;
        assert_eq!(is_transient_error(&message), class != C::Permanent);
    }
}
