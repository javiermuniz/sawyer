//! Controllable external outcomes for the real composition runner. The fixture
//! supplies provider/tool answers only; it never edits a checkpoint or gate.
use futures::{channel::oneshot, future::BoxFuture, stream, FutureExt};
use sawyer_ai::*;
use sawyer_runtime_host::controller::*;
use sawyer_runtime_interfaces::*;
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

pub struct Provider(pub AtomicUsize, pub bool);
impl ApiProvider for Provider {
    fn api(&self) -> &str {
        "fixture"
    }
    fn stream(&self, _: &Model, _: &Context, _: StreamOptions) -> AssistantMessageEventStream {
        assert_eq!(
            self.0.fetch_add(1, Ordering::SeqCst),
            0,
            "unknown outcome must stop before another request"
        );
        let ids = if self.1 {
            vec!["unknown", "sibling"]
        } else {
            vec!["unknown"]
        };
        let message = AssistantMessage {
            api: "fixture".into(),
            provider: "fixture".into(),
            model: "fixture".into(),
            stop_reason: StopReason::ToolUse,
            content: ids
                .into_iter()
                .map(|id| {
                    AssistantContent::ToolCall(ToolCall {
                        id: id.into(),
                        name: "controlled".into(),
                        arguments: json!({}),
                        thought_signature: None,
                    })
                })
                .collect(),
            ..Default::default()
        };
        AssistantMessageEventStream::new(stream::iter([AssistantMessageEvent::Done {
            reason: StopReason::ToolUse,
            message,
        }]))
    }
    fn stream_simple(
        &self,
        m: &Model,
        c: &Context,
        o: SimpleStreamOptions,
    ) -> AssistantMessageEventStream {
        self.stream(m, c, o.base)
    }
}
pub struct Allow;
impl Authorizer for Allow {
    fn decide<'a>(&'a self, _: AuthorizationRequest<'a>) -> BoxFuture<'a, AuthorizationDecision> {
        futures::future::ready(AuthorizationDecision::Allow {
            effect: sawyer_runtime::protocol::EffectClass::NonIdempotent,
            parallel: true,
            host: json!("fixture"),
        })
        .boxed()
    }
}
pub struct ToolFixture {
    outcomes: Mutex<BTreeMap<String, oneshot::Receiver<ToolCompletion>>>,
    pub calls: Mutex<Vec<String>>,
    pub signals: Mutex<Vec<AbortSignal>>,
    cooperative: bool,
}
impl sawyer_runtime_interfaces::Tool for ToolFixture {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "controlled".into(),
            label: "Controlled".into(),
            description: "fixture".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn execute(&self, invocation: ToolInvocation, signal: AbortSignal) -> ToolEventStream<'_> {
        self.calls.lock().unwrap().push(invocation.call_id.clone());
        self.signals.lock().unwrap().push(signal.clone());
        let receive = self
            .outcomes
            .lock()
            .unwrap()
            .remove(&invocation.call_id)
            .unwrap();
        let cooperative = self.cooperative && invocation.call_id == "sibling";
        Box::pin(stream::once(async move {
            let completion = if cooperative {
                match futures::future::select(receive, Box::pin(signal.wait())).await {
                    futures::future::Either::Left((answer, _)) => answer.unwrap(),
                    futures::future::Either::Right(((), _)) => ToolCompletion::Known {
                        output: ToolOutput::text("cooperatively stopped"),
                        error: true,
                    },
                }
            } else {
                receive.await.unwrap()
            };
            ToolEvent::Complete(completion)
        }))
    }
}
pub struct Inputs {
    pub provider: Arc<Provider>,
    pub tool: Arc<ToolFixture>,
    pub unknown: Option<oneshot::Sender<ToolCompletion>>,
    pub sibling: Option<oneshot::Sender<ToolCompletion>>,
}
impl Inputs {
    pub fn new(sibling: bool, cooperative: bool) -> Self {
        let (unknown, receive) = oneshot::channel();
        let mut outcomes = BTreeMap::from([("unknown".into(), receive)]);
        let sibling = if sibling {
            let (send, receive) = oneshot::channel();
            outcomes.insert("sibling".into(), receive);
            Some(send)
        } else {
            None
        };
        Self {
            provider: Arc::new(Provider(AtomicUsize::new(0), sibling.is_some())),
            tool: Arc::new(ToolFixture {
                outcomes: Mutex::new(outcomes),
                calls: Mutex::new(vec![]),
                signals: Mutex::new(vec![]),
                cooperative,
            }),
            unknown: Some(unknown),
            sibling,
        }
    }
    pub fn configure(&self, mut configuration: Configuration) -> Configuration {
        configuration.model.provider = self.provider.clone();
        // The policy revision of the configuration stays.
        let tools = vec![(
            self.tool.clone() as Arc<dyn sawyer_runtime_interfaces::Tool>,
            ToolExecutionMode::Parallel,
        )];
        configuration.tools.lists = ToolLists::new(
            &configuration.tools.lists.revision(),
            ToolList::unlabeled(tools),
        )
        .unwrap();
        configuration.authorization.authorizer = Arc::new(Allow);
        configuration.authorization.verify = Arc::new(|grant| grant.host == json!("fixture"));
        configuration
    }
    pub fn lose_unknown(&mut self) {
        self.unknown
            .take()
            .unwrap()
            .send(ToolCompletion::Uncertain {
                reason: "lost external result".into(),
            })
            .unwrap();
    }
    pub fn finish_sibling(&mut self) {
        self.sibling
            .take()
            .unwrap()
            .send(ToolCompletion::Known {
                output: ToolOutput::text("sibling finished"),
                error: false,
            })
            .unwrap();
    }
}
