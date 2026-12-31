use crate::ToolProgressSender;
use crate::{AgentTool, AgentToolResult, ToolExecutionMode};
use async_trait::async_trait;
use futures::{executor::block_on, future::poll_fn};
use futures::{FutureExt, StreamExt};
use proptest::prelude::*;
use sawyer_runtime_interfaces::{AbortSignal, Tool, ToolCompletion, ToolEvent, ToolInvocation};
use sawyer_tools::native_tool::adapt_native_tool;
use sawyer_tools::ToolError;
use serde_json::{json, Value};
use std::sync::Arc;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    task::Poll,
};

struct Script {
    batches: Vec<Vec<String>>,
    closed_waits: usize,
    final_batch: Vec<String>,
    fail: bool,
    calls: AtomicUsize,
    polls: AtomicUsize,
    retained: Mutex<Option<ToolProgressSender>>,
    keep_sender: bool,
    mode: Option<ToolExecutionMode>,
}
impl Script {
    fn new(batches: Vec<Vec<String>>, final_batch: Vec<String>, fail: bool) -> Self {
        Self {
            batches,
            final_batch,
            fail,
            closed_waits: 0,
            calls: AtomicUsize::new(0),
            polls: AtomicUsize::new(0),
            retained: Mutex::new(None),
            keep_sender: false,
            mode: None,
        }
    }
}
#[async_trait]
impl AgentTool for Script {
    fn name(&self) -> &str {
        "fixture"
    }
    fn label(&self) -> &str {
        "Fixture label"
    }
    fn description(&self) -> &str {
        "Fixture description"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"n":{"type":"integer"}},"required":["n"]})
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        self.mode
    }
    async fn execute(
        &self,
        id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        mut sender: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(id, "call");
        assert_eq!(args, json!({"n":7}));
        assert!(signal.is_some());
        let mut step = 0;
        poll_fn(|cx| {
            self.polls.fetch_add(1, Ordering::SeqCst);
            if let Some(batch) = self.batches.get(step) {
                for text in batch {
                    sender
                        .as_ref()
                        .unwrap()
                        .unbounded_send(AgentToolResult::text(text))
                        .unwrap();
                }
                step += 1;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if step < self.batches.len() + self.closed_waits {
                sender.take();
                step += 1;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            for text in &self.final_batch {
                sender
                    .as_ref()
                    .unwrap()
                    .unbounded_send(AgentToolResult::text(text))
                    .unwrap();
            }
            if self.keep_sender {
                *self.retained.lock().unwrap() = sender.take();
            }
            if self.fail {
                Poll::Ready(Err(ToolError::new("fixture failure")))
            } else {
                let mut output = AgentToolResult::image("YWJj", "image/png").terminating();
                output.details = json!({"typed":[true,7,"value"]});
                Poll::Ready(Ok(output))
            }
        })
        .await
    }
}
fn invocation() -> ToolInvocation {
    ToolInvocation {
        call_id: "call".into(),
        job_id: None,
        arguments: json!({"n":7}),
    }
}
fn collect(tool: &dyn Tool) -> Vec<ToolEvent> {
    block_on(async {
        let mut stream = tool.execute(invocation(), AbortSignal::new());
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event);
        }
        assert!(stream.next().await.is_none());
        assert!(stream.next().await.is_none());
        events
    })
}
fn wire(events: &[ToolEvent]) -> Value {
    Value::Array(
        events
            .iter()
            .map(|event| match event {
                ToolEvent::Progress(output) => json!({"progress":output}),
                ToolEvent::Complete(ToolCompletion::Known { output, error }) => {
                    json!({"complete":output,"error":error})
                }
                ToolEvent::Complete(ToolCompletion::Uncertain { reason }) => {
                    json!({"unknown":reason})
                }
            })
            .collect(),
    )
}

proptest! {
    #[test]
    fn prop_poll_schedules_deliver_all_progress_then_one_final(
        batches in prop::collection::vec(prop::collection::vec(".{0,24}",0..5),0..12),
        final_batch in prop::collection::vec(".{0,24}",0..5),
        fail in any::<bool>(), keep in any::<bool>(), closed_waits in 0usize..8,
    ) {
        // Closing progress early forbids subsequent sends by construction.
        let final_batch=if closed_waits>0 {vec![]} else {final_batch};
        let expected:Vec<_>=batches.iter().flatten().chain(&final_batch).cloned().collect();
        let mut script=Script::new(batches,final_batch,fail);script.closed_waits=closed_waits;script.keep_sender=keep;
        let script=Arc::new(script);let (adapter,_)=adapt_native_tool(script.clone(),ToolExecutionMode::Parallel);
        let events=collect(adapter.as_ref());prop_assert_eq!(events.len(),expected.len()+1);
        for (event,text) in events.iter().zip(expected) {
            let ToolEvent::Progress(output)=event else {prop_assert!(false,"early final");return Ok(());};
            prop_assert_eq!(serde_json::to_value(output).unwrap(),serde_json::to_value(AgentToolResult::text(text)).unwrap());
        }
        prop_assert!(matches!(events.last(),Some(ToolEvent::Complete(ToolCompletion::Known{error,..})) if *error==fail), "final is known with native status");
        prop_assert_eq!(script.calls.load(Ordering::SeqCst),1);
    }
}

#[test]
fn exact_definition_and_mode_fallback() {
    for (requested, fallback, expected) in [
        (
            None,
            ToolExecutionMode::Sequential,
            ToolExecutionMode::Sequential,
        ),
        (
            Some(ToolExecutionMode::Parallel),
            ToolExecutionMode::Sequential,
            ToolExecutionMode::Parallel,
        ),
    ] {
        let mut script = Script::new(vec![], vec![], false);
        script.mode = requested;
        let script = Arc::new(script);
        let (adapter, mode) = adapt_native_tool(script.clone(), fallback);
        assert_eq!(mode, expected);
        let d = adapter.definition();
        assert_eq!(d.name, script.name());
        assert_eq!(d.label, script.label());
        assert_eq!(d.description, script.description());
        assert_eq!(d.parameters, script.parameters());
        assert_eq!(
            adapter.check(&json!({})).unwrap().effect,
            sawyer_runtime_interfaces::ToolEffect::NonIdempotent
        );
    }
}

#[test]
fn adapter_keeps_ordered_progress_image_details_and_error() {
    for fail in [false, true] {
        let mut expected: Vec<_> = ["one", "two", "three"]
            .into_iter()
            .map(|text| ToolEvent::Progress(AgentToolResult::text(text)))
            .collect();
        let output = if fail {
            AgentToolResult::text("fixture failure")
        } else {
            let mut output = AgentToolResult::image("YWJj", "image/png").terminating();
            output.details = json!({"typed":[true,7,"value"]});
            output
        };
        expected.push(ToolEvent::Complete(ToolCompletion::Known {
            output,
            error: fail,
        }));
        let (adapter, _) = adapt_native_tool(
            Arc::new(Script::new(
                vec![vec!["one".into()], vec![]],
                vec!["two".into(), "three".into()],
                fail,
            )),
            ToolExecutionMode::Parallel,
        );
        assert_eq!(wire(&collect(adapter.as_ref())), wire(&expected));
    }
}

#[test]
fn pre_abort_and_unpolled_drop_never_invoke_native() {
    let script = Arc::new(Script::new(vec![], vec![], false));
    let (adapter, _) = adapt_native_tool(script.clone(), ToolExecutionMode::Parallel);
    drop(adapter.execute(invocation(), AbortSignal::new()));
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
    let signal = AbortSignal::new();
    signal.abort();
    let events = block_on(adapter.execute(invocation(), signal).collect::<Vec<_>>());
    assert_eq!(
        wire(&events),
        json!([{"complete":AgentToolResult::text(sawyer_tools::ABORTED_MESSAGE.trim_end()),"error":true}])
    );
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
}

/// A tool that ends with the error that the test gave it.
struct Fails(ToolError);
#[async_trait]
impl AgentTool for Fails {
    fn name(&self) -> &str {
        "fails"
    }
    fn description(&self) -> &str {
        "Ends with an error"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object"})
    }
    async fn execute(
        &self,
        _: &str,
        _: Value,
        _: Option<AbortSignal>,
        _: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        Err(self.0.clone())
    }
}

// Model: `specs/agent-runtime/code_mode_calls.qnt`, the rules
// `ErrorAfterEffectIsUnknown` and `ErrorBeforeEffectIsKnown`. The adapter is
// the one place that makes an unknown result from an error of a tool.
#[test]
fn an_unknown_error_is_an_unknown_result_and_each_other_error_is_a_known_error() {
    let events = |error: ToolError| {
        let (adapter, _) = adapt_native_tool(Arc::new(Fails(error)), ToolExecutionMode::Parallel);
        wire(&collect(adapter.as_ref()))
    };
    assert_eq!(
        events(ToolError::unknown("the write did not complete")),
        json!([{"unknown":"the write did not complete"}])
    );
    assert_eq!(
        events(ToolError::new("no such file")),
        json!([{"complete":AgentToolResult::text("no such file"),"error":true}])
    );
}

/// A tool that never ends, and that does not read its abort signal.
struct Deaf {
    by_drop: bool,
    calls: AtomicUsize,
}
#[async_trait]
impl AgentTool for Deaf {
    fn name(&self) -> &str {
        "deaf"
    }
    fn description(&self) -> &str {
        "Never ends"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object"})
    }
    fn abort_by_drop(&self) -> bool {
        self.by_drop
    }
    async fn execute(
        &self,
        _: &str,
        _: Value,
        _: Option<AbortSignal>,
        _: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        futures::future::pending().await
    }
}

#[test]
fn only_a_tool_that_permits_it_stops_at_the_abort_signal() {
    for by_drop in [true, false] {
        let tool = Arc::new(Deaf {
            by_drop,
            calls: AtomicUsize::new(0),
        });
        let (adapter, _) = adapt_native_tool(tool.clone(), ToolExecutionMode::Parallel);
        let signal = AbortSignal::new();
        let mut stream = adapter.execute(invocation(), signal.clone());
        // The tool runs, and it gives no event.
        assert!(stream.next().now_or_never().is_none());
        assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
        signal.abort();
        let event = stream.next().now_or_never();
        if by_drop {
            // The adapter gives the aborted error, and the stream ends.
            assert_eq!(
                wire(&[event.flatten().expect("a final event")]),
                json!([{"complete":AgentToolResult::text(sawyer_tools::ABORTED_MESSAGE.trim_end()),"error":true}])
            );
            assert!(block_on(stream.next()).is_none());
        } else {
            // The adapter waits for the end of the tool.
            assert!(event.is_none());
        }
    }
}

use crate::test_support::{fixture, host as configuration_fixture};

struct Allow;
impl sawyer_runtime_host::controller::Authorizer for Allow {
    fn decide<'a>(
        &'a self,
        _: sawyer_runtime_host::controller::AuthorizationRequest<'a>,
    ) -> futures::future::BoxFuture<'a, sawyer_runtime_host::controller::AuthorizationDecision>
    {
        futures::future::ready(
            sawyer_runtime_host::controller::AuthorizationDecision::Allow {
                effect: sawyer_runtime::protocol::EffectClass::NonIdempotent,
                parallel: true,
                host: json!("adapter fixture"),
            },
        )
        .boxed()
    }
}
struct BatchProvider {
    count: usize,
}
impl sawyer_ai::ApiProvider for BatchProvider {
    fn api(&self) -> &str {
        "fixture"
    }
    fn stream(
        &self,
        _: &sawyer_ai::Model,
        _: &sawyer_ai::Context,
        _: sawyer_ai::StreamOptions,
    ) -> sawyer_ai::AssistantMessageEventStream {
        let message = sawyer_ai::AssistantMessage {
            api: "fixture".into(),
            provider: "fixture".into(),
            model: "fixture".into(),
            stop_reason: sawyer_ai::StopReason::ToolUse,
            content: (0..self.count)
                .map(|n| {
                    sawyer_ai::AssistantContent::ToolCall(sawyer_ai::ToolCall {
                        id: format!("call-{n}"),
                        name: "batch".into(),
                        arguments: json!({"n":"7"}),
                        thought_signature: None,
                    })
                })
                .collect(),
            ..Default::default()
        };
        sawyer_ai::AssistantMessageEventStream::new(futures::stream::iter([
            sawyer_ai::AssistantMessageEvent::Done {
                reason: sawyer_ai::StopReason::ToolUse,
                message,
            },
        ]))
    }
    fn stream_simple(
        &self,
        m: &sawyer_ai::Model,
        c: &sawyer_ai::Context,
        o: sawyer_ai::SimpleStreamOptions,
    ) -> sawyer_ai::AssistantMessageEventStream {
        self.stream(m, c, o.base)
    }
}
struct BatchTool {
    receivers: Mutex<std::collections::BTreeMap<String, futures::channel::oneshot::Receiver<()>>>,
    entered: Mutex<Vec<String>>,
    signals: Mutex<Vec<AbortSignal>>,
    mode: ToolExecutionMode,
}
#[async_trait]
impl AgentTool for BatchTool {
    fn name(&self) -> &str {
        "batch"
    }
    fn description(&self) -> &str {
        "controlled native batch"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"n":{"type":"integer"}},"required":["n"]})
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(self.mode)
    }
    async fn execute(
        &self,
        id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        _: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        assert_eq!(
            args,
            json!({"n":7}),
            "controller must pass the coerced arguments"
        );
        self.entered.lock().unwrap().push(id.into());
        self.signals.lock().unwrap().push(signal.unwrap());
        let receive = self.receivers.lock().unwrap().remove(id).unwrap();
        receive.await.unwrap();
        Ok(AgentToolResult::text(id).terminating())
    }
}

#[test]
fn real_composition_runs_native_parallel_batch_and_sequential_override_with_fresh_signal() {
    run_native_batch(false, false);
}

#[test]
fn native_authorization_keeps_sequential_restriction_and_installs_local_revision() {
    run_native_batch(true, false);
}

#[test]
fn native_authorization_settles_waiting_source_before_a_new_native_run() {
    run_native_batch(true, true);
}

fn run_native_batch(native_policy: bool, interrupted_wait: bool) {
    use crate::composition::{Completion, Composition, HeldChoice, StartOutcome};
    use sawyer_runtime::protocol::*;
    for mode in [ToolExecutionMode::Parallel, ToolExecutionMode::Sequential] {
        let count = 8;
        let mut receivers = std::collections::BTreeMap::new();
        let mut senders = Vec::new();
        for n in 0..count {
            let (send, receive) = futures::channel::oneshot::channel();
            receivers.insert(format!("call-{n}"), receive);
            senders.push(send);
        }
        let tool = Arc::new(BatchTool {
            receivers: Mutex::new(receivers),
            entered: Mutex::new(vec![]),
            signals: Mutex::new(vec![]),
            mode,
        });
        let limits = Limits {
            rounds: 2,
            parallel: usize::MAX,
            tools: u64::MAX,
            model_retries: 3,
            nested: 1000,
        };
        let mut initial = fixture::natural_with_limits(fixture::Natural::Clean, limits.clone());
        if interrupted_wait {
            use sawyer_runtime::checkpoint::{Effect, ToolState};
            fixture::admit(
                &mut initial,
                "earlier-input",
                ControlKind::Steer(fixture::user("earlier")),
            );
            let mut owner = initial.claim_owner().unwrap();
            assert!(initial.start_successor(&mut owner).unwrap());
            let Effect::PrepareContext(request) = initial.advance(&owner).unwrap() else {
                panic!("prepare context")
            };
            assert!(initial
                .context_result(&request, sawyer_runtime::context::ContextAnswer::Unchanged)
                .unwrap());
            let Effect::Model {
                operation,
                run,
                round,
                ..
            } = initial.advance(&owner).unwrap()
            else {
                panic!("model")
            };
            let message = sawyer_runtime_host::codec::encode(
                Id(format!("{run}:{round}:assistant")),
                &sawyer_ai::Message::Assistant(sawyer_ai::AssistantMessage {
                    content: vec![sawyer_ai::AssistantContent::ToolCall(sawyer_ai::ToolCall {
                        id: "earlier-call".into(),
                        name: "batch".into(),
                        arguments: json!({"n":7}),
                        thought_signature: None,
                    })],
                    stop_reason: sawyer_ai::StopReason::ToolUse,
                    ..Default::default()
                }),
            )
            .unwrap();
            initial
                .model_result(
                    &operation,
                    ModelResult {
                        message,
                        truncated: false,
                        usage: json!({}),
                    },
                )
                .unwrap();
            let Effect::Authorize {
                operation,
                policy_revision,
                ..
            } = initial.advance(&owner).unwrap()
            else {
                panic!("authorize")
            };
            initial.wait_approval(&operation, &policy_revision).unwrap();
            assert!(matches!(initial.tools[0].state, ToolState::WaitingApproval));
            initial.validate().unwrap();
        }
        let revision = if native_policy {
            crate::native_authorization::configuration().policy_revision
        } else {
            Arc::from("local")
        };
        let (session, report) =
            block_on(Composition::ephemeral(initial, limits, revision.clone())).unwrap();
        assert!(report.unknown.is_empty());
        assert!(tool.entered.lock().unwrap().is_empty());
        if interrupted_wait {
            let view = session.held_inputs().unwrap();
            assert_eq!(view.checkpoint.policy_revision, revision.as_ref());
            assert!(view.checkpoint.tools.iter().all(|t| !matches!(
                t.state,
                sawyer_runtime::checkpoint::ToolState::WaitingApproval
            )));
        }
        let policy_changes_before = session
            .held_inputs()
            .unwrap()
            .checkpoint
            .events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::PolicyChanged { .. }))
            .count();
        let mut config = configuration_fixture::configuration(Arc::new(
            configuration_fixture::Provider::default(),
        ));
        config.model.provider = Arc::new(BatchProvider { count });
        let tools = vec![adapt_native_tool(tool.clone(), ToolExecutionMode::Parallel)];
        config.authorization.authorizer = Arc::new(Allow);
        config.authorization.verify = Arc::new(|g| g.host == json!("adapter fixture"));
        let mut policy_revision = config.tools.lists.revision();
        if native_policy {
            let native = crate::native_authorization::configuration();
            config.authorization = native.authorization();
            policy_revision = native.policy_revision;
            if !interrupted_wait {
                assert_ne!(
                    session.held_inputs().unwrap().checkpoint.policy_revision,
                    policy_revision.as_ref()
                );
            }
        }
        config.tools.lists = configuration_fixture::lists(&policy_revision, tools);
        let expected_revision = config.tools.lists.revision();
        // This caller value is stale and already aborted. Composition must not
        // hand it to the controller or any native tool.
        config.tools.signal.abort();
        let StartOutcome::Started {
            mut stream,
            completion,
            ..
        } = session
            .start(
                AdmittedControl {
                    id: Id("input".into()),
                    lane: Id("composition".into()),
                    scope: "fixture".into(),
                    principal: "fixture".into(),
                    kind: ControlKind::Steer(fixture::user("input")),
                },
                HeldChoice::None,
                config,
            )
            .unwrap()
        else {
            panic!("run must start")
        };
        assert_eq!(
            session.held_inputs().unwrap().checkpoint.policy_revision,
            expected_revision.as_ref()
        );
        let policy_changes_after = session
            .held_inputs()
            .unwrap()
            .checkpoint
            .events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::PolicyChanged { .. }))
            .count();
        assert_eq!(
            policy_changes_after - policy_changes_before,
            usize::from(!interrupted_wait)
        );
        let mut events = Vec::new();
        for (index, sender) in senders.into_iter().enumerate() {
            loop {
                match stream.next().now_or_never() {
                    Some(Some(event)) => events.push(event),
                    Some(None) => panic!("ended before pending tool final"),
                    None => break,
                }
            }
            assert_eq!(
                tool.entered.lock().unwrap().len(),
                if mode == ToolExecutionMode::Parallel {
                    count
                } else {
                    index + 1
                }
            );
            assert!(tool.signals.lock().unwrap().iter().all(|s| !s.aborted()));
            sender.send(()).unwrap();
        }
        events.extend(block_on(stream.collect::<Vec<_>>()));
        assert_eq!(completion.read(), Completion::CompletedVolatile);
        assert_eq!(tool.entered.lock().unwrap().len(), count);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, crate::AgentEvent::ToolExecutionEnd { .. }))
                .count(),
            count
        );
        assert!(!events
            .iter()
            .any(|e| matches!(e, crate::AgentEvent::RunError { .. })));
    }
}

#[test]
fn real_running_intent_with_unpolled_adapter_recovers_as_unknown_without_execution() {
    use sawyer_runtime::{
        checkpoint::{Effect, ToolState},
        protocol::*,
    };
    let script = Arc::new(Script::new(vec![], vec![], false));
    let (adapter, _) = adapt_native_tool(script.clone(), ToolExecutionMode::Parallel);
    let mut cp = fixture::natural(fixture::Natural::Clean);
    fixture::admit(&mut cp, "input", ControlKind::Steer(fixture::user("input")));
    let mut owner = cp.claim_owner().unwrap();
    assert!(cp.start_successor(&mut owner).unwrap());
    let Effect::PrepareContext(request) = cp.advance(&owner).unwrap() else {
        panic!("prepare context")
    };
    assert!(cp
        .context_result(&request, sawyer_runtime::context::ContextAnswer::Unchanged)
        .unwrap());
    let Effect::Model { operation, .. } = cp.advance(&owner).unwrap() else {
        panic!("model")
    };
    let message = sawyer_runtime_host::codec::encode(
        Id("answer".into()),
        &sawyer_ai::Message::Assistant(sawyer_ai::AssistantMessage {
            content: vec![sawyer_ai::AssistantContent::ToolCall(sawyer_ai::ToolCall {
                id: "call".into(),
                name: "fixture".into(),
                arguments: json!({"n":7}),
                thought_signature: None,
            })],
            stop_reason: sawyer_ai::StopReason::ToolUse,
            ..Default::default()
        }),
    )
    .unwrap();
    cp.model_result(
        &operation,
        ModelResult {
            message,
            truncated: false,
            usage: json!({}),
        },
    )
    .unwrap();
    let Effect::Authorize {
        operation,
        policy_revision,
        run,
        round,
        epoch,
        scope,
        call,
    } = cp.advance(&owner).unwrap()
    else {
        panic!("authorize")
    };
    cp.authorize(Grant {
        authorization: operation,
        policy_revision,
        run,
        round,
        epoch,
        scope,
        call,
        effect: EffectClass::NonIdempotent,
        parallel: true,
        host: Value::Null,
    })
    .unwrap();
    assert!(matches!(cp.advance(&owner).unwrap(), Effect::Execute(_)));
    assert!(matches!(cp.tools[0].state, ToolState::Running(_)));
    drop(adapter.execute(invocation(), AbortSignal::new()));
    cp.recover().unwrap();
    cp.validate().unwrap();
    assert!(matches!(cp.tools[0].state, ToolState::Uncertain { .. }));
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
}

struct WaitingTool {
    entered: AtomicUsize,
    dropped: Arc<AtomicUsize>,
    cooperative: bool,
}
struct Dropped(Arc<AtomicUsize>);
impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
#[async_trait]
impl AgentTool for WaitingTool {
    fn name(&self) -> &str {
        "waiting"
    }
    fn description(&self) -> &str {
        "wait fixture"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object"})
    }
    async fn execute(
        &self,
        _: &str,
        _: Value,
        signal: Option<AbortSignal>,
        progress: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let _guard = Dropped(self.dropped.clone());
        self.entered.fetch_add(1, Ordering::SeqCst);
        progress
            .unwrap()
            .unbounded_send(AgentToolResult::text("entered"))
            .unwrap();
        if self.cooperative {
            signal.unwrap().wait().await;
            Err(ToolError::new("native cancellation"))
        } else {
            futures::future::pending().await
        }
    }
}
#[test]
fn running_abort_awaits_native_receipt_and_drop_releases_pending_future() {
    for cooperative in [false, true] {
        let dropped = Arc::new(AtomicUsize::new(0));
        let native = Arc::new(WaitingTool {
            entered: AtomicUsize::new(0),
            dropped: dropped.clone(),
            cooperative,
        });
        let (adapter, _) = adapt_native_tool(native.clone(), ToolExecutionMode::Parallel);
        let signal = AbortSignal::new();
        let mut stream = adapter.execute(invocation(), signal.clone());
        assert!(matches!(
            block_on(stream.next()),
            Some(ToolEvent::Progress(_))
        ));
        assert_eq!(native.entered.load(Ordering::SeqCst), 1);
        assert_eq!(dropped.load(Ordering::SeqCst), 0);
        signal.abort();
        if cooperative {
            let Some(ToolEvent::Complete(ToolCompletion::Known { output, error })) =
                block_on(stream.next())
            else {
                panic!("native error receipt")
            };
            assert!(error);
            assert_eq!(
                serde_json::to_value(output).unwrap(),
                serde_json::to_value(AgentToolResult::text("native cancellation")).unwrap()
            );
            assert_eq!(dropped.load(Ordering::SeqCst), 1);
            assert!(block_on(stream.next()).is_none());
        } else {
            assert!(
                stream.next().now_or_never().is_none(),
                "signal is not an invented receipt"
            );
            assert_eq!(dropped.load(Ordering::SeqCst), 0);
        }
        drop(stream);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn completion_closes_retained_sender_and_later_polls_do_no_work() {
    let mut script = Script::new(vec![], vec!["queued at final".into()], false);
    script.keep_sender = true;
    let script = Arc::new(script);
    let (adapter, _) = adapt_native_tool(script.clone(), ToolExecutionMode::Parallel);
    let mut stream = adapter.execute(invocation(), AbortSignal::new());
    assert!(matches!(
        block_on(stream.next()),
        Some(ToolEvent::Progress(_))
    ));
    assert!(matches!(
        block_on(stream.next()),
        Some(ToolEvent::Complete(_))
    ));
    assert!(script
        .retained
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .unbounded_send(AgentToolResult::text("late"))
        .is_err());
    let before = script.polls.load(Ordering::SeqCst);
    for _ in 0..3 {
        assert!(block_on(stream.next()).is_none());
    }
    assert_eq!(script.polls.load(Ordering::SeqCst), before);
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
}

struct MarkerPolicy {
    marker: Value,
    effect: sawyer_runtime::protocol::EffectClass,
}
impl sawyer_runtime_host::controller::Authorizer for MarkerPolicy {
    fn decide<'a>(
        &'a self,
        _: sawyer_runtime_host::controller::AuthorizationRequest<'a>,
    ) -> futures::future::BoxFuture<'a, sawyer_runtime_host::controller::AuthorizationDecision>
    {
        Box::pin(async {
            sawyer_runtime_host::controller::AuthorizationDecision::Allow {
                effect: self.effect.clone(),
                parallel: true,
                host: self.marker.clone(),
            }
        })
    }
}

#[test]
fn native_authorization_refuses_bad_marker_or_effect_before_native_invocation() {
    use crate::composition::{Composition, HeldChoice, StartOutcome};
    use sawyer_runtime::protocol::*;
    let revision = crate::native_authorization::configuration().policy_revision;
    for (marker, effect) in [
        (Value::Null, EffectClass::NonIdempotent),
        (json!({}), EffectClass::NonIdempotent),
        (json!({"policy": 1}), EffectClass::NonIdempotent),
        (json!({"policy": "foreign"}), EffectClass::NonIdempotent),
        (
            json!({"policy": revision.as_ref(), "extra": true}),
            EffectClass::NonIdempotent,
        ),
        (json!({"policy": revision.as_ref()}), EffectClass::ReadOnly),
    ] {
        let tool = Arc::new(BatchTool {
            receivers: Mutex::new(Default::default()),
            entered: Mutex::new(Vec::new()),
            signals: Mutex::new(Vec::new()),
            mode: ToolExecutionMode::Parallel,
        });
        let limits = Limits {
            rounds: 1,
            tools: 1,
            parallel: 1,
            model_retries: 0,
            nested: 1,
        };
        let (session, _) = block_on(Composition::ephemeral(
            fixture::natural_with_limits(fixture::Natural::Clean, limits.clone()),
            limits,
            revision.clone(),
        ))
        .unwrap();
        let mut config = configuration_fixture::configuration(Arc::new(
            configuration_fixture::Provider::default(),
        ));
        config.model.provider = Arc::new(BatchProvider { count: 1 });
        config.tools.lists = configuration_fixture::lists(
            &revision,
            vec![adapt_native_tool(tool.clone(), ToolExecutionMode::Parallel)],
        );
        config.authorization = crate::native_authorization::configuration().authorization();
        config.authorization.authorizer = Arc::new(MarkerPolicy { marker, effect });
        let StartOutcome::Started { stream, .. } = session
            .start(
                AdmittedControl {
                    id: Id("input".into()),
                    lane: Id("composition".into()),
                    scope: "fixture".into(),
                    principal: "fixture".into(),
                    kind: ControlKind::Steer(fixture::user("input")),
                },
                HeldChoice::None,
                config,
            )
            .unwrap()
        else {
            panic!("started")
        };
        let diagnostics = stream.diagnostics();
        let events = block_on(stream.collect::<Vec<_>>());
        assert!(tool.entered.lock().unwrap().is_empty());
        assert_eq!(diagnostics.read().dispatch_mismatches, 1);
        assert!(events.iter().any(|event| matches!(
            event,
            crate::AgentEvent::ToolExecutionEnd { is_error: true, .. }
        )));
    }
}
