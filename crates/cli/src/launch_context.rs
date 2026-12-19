//! Fetch the current branch brief for each provider request, not for session history.
use futures::{stream, StreamExt};
use sawyer_ai::{
    ApiProvider, AssistantMessageEventStream, Context, Model, SimpleStreamOptions, StreamOptions,
};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};

#[derive(Deserialize)]
struct Block {
    source: String,
    text: String,
}

#[derive(Clone)]
pub struct BriefSource {
    client: reqwest::Client,
    address: String,
    credential: String,
}

impl BriefSource {
    pub fn new(credential: Option<String>) -> Option<Self> {
        let credential = credential?;
        let address = std::env::var("SAWYER_CONTEXT_URL")
            .ok()
            .filter(|s| !s.is_empty())?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(700))
            .timeout(Duration::from_millis(1500))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok()?;
        Some(Self {
            client,
            address,
            credential,
        })
    }

    async fn fetch(&self) -> Option<String> {
        let reply = self
            .client
            .get(&self.address)
            .bearer_auth(&self.credential)
            .send()
            .await
            .ok()?;
        if reply.status() != reqwest::StatusCode::OK {
            return None;
        }
        let block: Block = reply.json().await.ok()?;
        (block.source == "sawyer:branch-brief" && !block.text.trim().is_empty())
            .then_some(block.text)
    }

    pub fn wrap(&self, inner: Arc<dyn ApiProvider>) -> Arc<dyn ApiProvider> {
        Arc::new(BriefProvider {
            source: self.clone(),
            inner,
        })
    }
}

struct BriefProvider {
    source: BriefSource,
    inner: Arc<dyn ApiProvider>,
}

impl BriefProvider {
    fn request(
        &self,
        context: &Context,
        send: impl FnOnce(&dyn ApiProvider, &Context) -> AssistantMessageEventStream + Send + 'static,
    ) -> AssistantMessageEventStream {
        let source = self.source.clone();
        let inner = self.inner.clone();
        let mut context = context.clone();
        AssistantMessageEventStream::new(
            stream::once(async move {
                if let Some(text) = source.fetch().await {
                    let prompt = context.system_prompt.get_or_insert_with(String::new);
                    prompt.push_str("\n\n<project_instructions path=\"sawyer:branch-brief\">\n");
                    prompt.push_str(&text);
                    prompt.push_str("\n</project_instructions>");
                }
                send(inner.as_ref(), &context)
            })
            .flatten(),
        )
    }
}

impl ApiProvider for BriefProvider {
    fn api(&self) -> &str {
        self.inner.api()
    }
    fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: StreamOptions,
    ) -> AssistantMessageEventStream {
        let model = model.clone();
        self.request(context, move |inner, ctx| {
            inner.stream(&model, ctx, options)
        })
    }
    fn stream_simple(
        &self,
        model: &Model,
        context: &Context,
        options: SimpleStreamOptions,
    ) -> AssistantMessageEventStream {
        let model = model.clone();
        self.request(context, move |inner, ctx| {
            inner.stream_simple(&model, ctx, options)
        })
    }
}
