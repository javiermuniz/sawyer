use futures::{future::BoxFuture, stream, FutureExt};
use sawyer_ai::*;
use sawyer_runtime_host::controller::*;
use sawyer_runtime_interfaces::ToolExecutionMode;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct Provider {
    pub requests: Mutex<Vec<Context>>,
}
impl ApiProvider for Provider {
    fn api(&self) -> &str {
        "fixture"
    }
    fn stream(
        &self,
        _: &Model,
        context: &Context,
        _: StreamOptions,
    ) -> AssistantMessageEventStream {
        self.requests.lock().unwrap().push(context.clone());
        AssistantMessageEventStream::new(stream::iter([AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message: AssistantMessage {
                api: "fixture".into(),
                provider: "fixture".into(),
                model: "fixture".into(),
                stop_reason: StopReason::Stop,
                content: vec![AssistantContent::Text(TextContent {
                    text: "done".into(),
                    ..Default::default()
                })],
                ..Default::default()
            },
        }]))
    }
    fn stream_simple(
        &self,
        model: &Model,
        context: &Context,
        options: SimpleStreamOptions,
    ) -> AssistantMessageEventStream {
        self.stream(model, context, options.base)
    }
}
struct Deny;
impl Authorizer for Deny {
    fn decide<'a>(&'a self, _: AuthorizationRequest<'a>) -> BoxFuture<'a, AuthorizationDecision> {
        futures::future::ready(AuthorizationDecision::Deny("fixture denies".into())).boxed()
    }
}
/// One tool list that does not change. Its policy revision is `policy`.
pub fn lists(
    policy: &str,
    tools: Vec<(Arc<dyn sawyer_runtime_interfaces::Tool>, ToolExecutionMode)>,
) -> ToolLists {
    ToolLists::new(policy, ToolList::unlabeled(tools)).unwrap()
}
pub fn configuration(provider: Arc<dyn ApiProvider>) -> Configuration {
    Configuration {
        model: ModelConfiguration {
            provider,
            model: Model {
                id: "fixture".into(),
                name: "fixture".into(),
                api: "fixture".into(),
                provider: "fixture".into(),
                base_url: "http://unused.invalid".into(),
                reasoning: false,
                thinking_level_map: None,
                input: vec![],
                cost: ModelCost::default(),
                context_window: 4096,
                max_tokens: 512,
                headers: None,
                compat: None,
            },
            system: Arc::from(""),
            options: SimpleStreamOptions::default(),
            truncated_calls: TruncatedCalls::Allow,
            classify_failure: |_| FailureKind {
                transient: false,
                overflow: false,
            },
        },
        tools: ToolConfiguration {
            lists: lists("local", vec![]),
            mode: ToolExecutionMode::Parallel,
            signal: AbortSignal::new(),
            job_timeout: None,
            sync_grace: std::time::Duration::ZERO,
            jobs: None,
        },
        authorization: AuthorizationConfiguration {
            authorizer: Arc::new(Deny),
            verify: Arc::new(|_| false),
        },
        context: ContextConfiguration {
            settings: None,
            options: StreamOptions::default(),
            reasoning: None,
            prompts: Arc::new(SummaryPrompts {
                system: Arc::from(""),
                summarize: Arc::from(""),
                update: Arc::from(""),
                retry: Arc::from("shorter"),
                omitted: Arc::from(""),
                summary_prefix: Arc::from(""),
                summary_suffix: Arc::from(""),
            }),
            extract_file_operations: |_, _| {},
        },
        skills: None,
        clock: Arc::new(|| 7),
        delay: Arc::new(|_| futures::future::ready(()).boxed()),
    }
}
