use super::{http, json_response, Account, Kind, Result};
use futures::{stream, StreamExt};
use sawyer_ai::providers::{
    anthropic::AnthropicProvider, chatgpt::ChatGptProvider,
    openai_completions::OpenAiCompletionsProvider, openai_responses::OpenAiResponsesProvider,
};
use sawyer_ai::{
    api, ApiProvider, AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream,
    Context, Modality, Model, ModelCompat, ModelCost, SimpleStreamOptions, StopReason,
    StreamOptions,
};
use serde_json::Value;
use std::sync::Arc;

fn has(list: &Value, field: &str) -> bool {
    list.as_array()
        .is_some_and(|a| a.iter().any(|s| s == field))
        || list.as_object().is_some_and(|a| a.contains_key(field))
}
fn cost(v: &Value) -> Option<f64> {
    let raw = v
        .as_str()
        .and_then(|v| v.parse().ok())
        .or_else(|| v.as_f64())?;
    let price = raw * 1_000_000.;
    (price.is_finite() && price >= 0.).then_some(price)
}
fn safe(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 300 && !text.chars().any(char::is_control)
}
impl Account {
    pub(crate) async fn models(&self) -> Result<Vec<Model>> {
        let token = self.credential().await?;
        if self.kind == Kind::Local {
            return Ok(vec![self.local_profile()?.model]);
        }
        let req = http()?.get(format!("{}/v1/models", self.base()));
        let req = if self.kind == Kind::Anthropic {
            req.header("x-api-key", token)
                .header("anthropic-version", "2023-06-01")
        } else if self.kind == Kind::Grok {
            req.bearer_auth(&token)
                .headers(super::grok::proxy_headers(None))
        } else {
            req.bearer_auth(token)
        };
        if self.kind == Kind::Grok {
            return self.parse_models(&grok_models(req).await?);
        }
        self.parse_models(&json_response(req).await?)
    }
    fn parse_models(&self, data: &Value) -> Result<Vec<Model>> {
        let plan = self.kind == Kind::Chatgpt;
        let router = self.kind == Kind::Openrouter;
        let rows = data[if plan { "models" } else { "data" }]
            .as_array()
            .ok_or("Malformed provider model list.")?;
        let mut models: Vec<_> = rows
            .iter()
            .filter_map(|row| {
                if plan && row["visibility"] != "list" {
                    return None;
                }
                let id = row[if plan { "slug" } else { "id" }]
                    .as_str()
                    .filter(|s| safe(s) && !s.contains(char::is_whitespace))?;
                let parameters = &row["supported_parameters"];
                if router && (!has(parameters, "tools") || row["supports_streaming"] == false) {
                    return None;
                }
                if self.kind == Kind::Openai
                    && (!["gpt-", "o1", "o3", "o4", "codex"]
                        .iter()
                        .any(|s| id.starts_with(s))
                        || ["audio", "image", "realtime", "tts", "transcribe"]
                            .iter()
                            .any(|s| id.contains(s)))
                {
                    return None;
                }
                if matches!(self.kind, Kind::Grok | Kind::Xai)
                    && (!id.starts_with("grok-")
                        || [
                            "audio",
                            "image",
                            "imagine",
                            "video",
                            "embed",
                            "tts",
                            "voice",
                            "multi-agent",
                        ]
                        .iter()
                        .any(|s| id.contains(s)))
                {
                    return None;
                }
                let display = row["display_name"]
                    .as_str()
                    .or_else(|| row["name"].as_str())
                    .filter(|s| safe(s))
                    .unwrap_or(id);
                let window = row["context_length"]
                    .as_u64()
                    .or_else(|| row["context_window"].as_u64())
                    .filter(|&n| n > 0)
                    .unwrap_or(32768);
                let limit = row["top_provider"]["max_completion_tokens"]
                    .as_u64()
                    .or_else(|| row["max_output_tokens"].as_u64())
                    .filter(|&n| n > 0)
                    .unwrap_or(4096)
                    .min(window);
                let reasoning = if router {
                    has(parameters, "reasoning") || has(parameters, "reasoning_effort")
                } else if matches!(self.kind, Kind::Grok | Kind::Xai) {
                    row.get("supported_reasoning_levels").is_some() || !id.contains("non-reasoning")
                } else {
                    plan || row.get("supported_reasoning_levels").is_some()
                        || id.starts_with("gpt-5")
                        || id.starts_with("gpt-6")
                };
                let mut input = vec![Modality::Text];
                if has(&row["architecture"]["input_modalities"], "image")
                    || has(&row["input_modalities"], "image")
                {
                    input.push(Modality::Image)
                }
                let price = &row["pricing"];
                let mut name = display.to_owned();
                let mut rates = ModelCost::default();
                if router {
                    if let (Some(i), Some(o)) = (cost(&price["prompt"]), cost(&price["completion"]))
                    {
                        rates.input = i;
                        rates.output = o;
                        rates.cache_read = cost(&price["input_cache_read"]).unwrap_or(i);
                        name.push_str(&format!(" · ${i:.3}/${o:.3} per 1M in/out"));
                    } else {
                        name.push_str(" · price unavailable")
                    }
                }
                Some(Model {
                    id: id.into(),
                    name,
                    api: self.api().into(),
                    provider: self.kind.label().into(),
                    base_url: self.base().into(),
                    reasoning,
                    thinking_level_map: None,
                    input,
                    cost: rates,
                    context_window: window,
                    max_tokens: limit,
                    headers: None,
                    compat: Some(ModelCompat {
                        supports_reasoning_effort: Some(reasoning),
                        supports_temperature: Some(
                            !plan && (!router || has(parameters, "temperature")),
                        ),
                        ..Default::default()
                    }),
                })
            })
            .collect();
        if models.is_empty() {
            return Err("No eligible models. Check your account and tool access.".into());
        }
        if let Some(id) = &self.preferred {
            let idx=models.iter().position(|m|&m.id==id).ok_or("Your saved model is unavailable. Run `sawyer auth model --clear` or select another account.")?;
            models[..=idx].rotate_right(1);
        }
        Ok(models)
    }
    async fn client(&self) -> Result<Arc<dyn ApiProvider>> {
        let token = self.credential().await?;
        let key = Some(token.as_str()).filter(|s| !s.is_empty());
        const BAD: &str = "Cannot configure the provider. Check the credential.";
        Ok(match self.kind {
            Kind::Chatgpt => Arc::new(ChatGptProvider::new(&token).map_err(|_| BAD)?),
            Kind::Grok => Arc::new(GrokProvider::new(&token).map_err(|_| BAD)?),
            Kind::Anthropic => {
                Arc::new(AnthropicProvider::direct(self.base(), key).map_err(|_| BAD)?)
            }
            Kind::Local => self.local_profile()?.provider(self.api())?,
            Kind::Openai | Kind::Xai if self.api() == api::OPENAI_RESPONSES => {
                Arc::new(OpenAiResponsesProvider::direct(self.base(), key).map_err(|_| BAD)?)
            }
            _ => Arc::new(OpenAiCompletionsProvider::direct(self.base(), key).map_err(|_| BAD)?),
        })
    }
}

// Resolve the same account on every turn. Never pick up a different active account.
impl ApiProvider for Account {
    fn api(&self) -> &str {
        Account::api(self)
    }
    fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: StreamOptions,
    ) -> AssistantMessageEventStream {
        self.stream_simple(model, context, SimpleStreamOptions::from_base(options))
    }
    fn stream_simple(
        &self,
        model: &Model,
        context: &Context,
        options: SimpleStreamOptions,
    ) -> AssistantMessageEventStream {
        let account = self.clone();
        let model = model.clone();
        let context = context.clone();
        AssistantMessageEventStream::new(
            stream::once(async move {
                match account.client().await {
                    Ok(client) => client.stream_simple(&model, &context, options),
                    Err(message) => AssistantMessageEventStream::new(stream::iter([
                        AssistantMessageEvent::Error {
                            reason: StopReason::Error,
                            error: AssistantMessage {
                                model: model.id,
                                provider: model.provider,
                                api: model.api,
                                stop_reason: StopReason::Error,
                                error_message: Some(message),
                                failure: Some(Box::new(sawyer_ai::types::ProviderFailure {
                                    class: sawyer_ai::types::FailureClass::Permanent,
                                    status: None,
                                    retry_after_ms: None,
                                })),
                                ..Default::default()
                            },
                        },
                    ])),
                }
            })
            .flatten(),
        )
    }
}
async fn grok_models(request: reqwest::RequestBuilder) -> Result<Value> {
    let response = request
        .send()
        .await
        .map_err(|_| "Provider unavailable. Check the network and try again.")?;
    if let Some(message) = super::grok::map_models_error(response.status().as_u16()) {
        return Err(message.into());
    }
    json_response_ok(response).await
}

async fn json_response_ok(mut response: reqwest::Response) -> Result<Value> {
    if !response.status().is_success() {
        return Err(match response.status().as_u16() {
            401 => "Provider denied access. Check your account and permissions.",
            429 => "Provider limit reached. Check your plan and try later.",
            _ => "Provider request failed. Check your account or try again later.",
        }
        .into());
    }
    let mut bytes = vec![];
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Provider response interrupted.")?
    {
        if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
            return Err("Provider response too large.".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "Invalid provider response.".into())
}

struct GrokProvider {
    inner: OpenAiResponsesProvider,
}

impl GrokProvider {
    fn new(token: &str) -> Result<Self> {
        Ok(Self {
            inner: OpenAiResponsesProvider::direct(super::grok::proxy_base(), Some(token))
                .map_err(|e| e.to_string())?,
        })
    }
}

impl ApiProvider for GrokProvider {
    fn api(&self) -> &str {
        self.inner.api()
    }
    fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: StreamOptions,
    ) -> AssistantMessageEventStream {
        self.stream_simple(model, context, SimpleStreamOptions::from_base(options))
    }
    fn stream_simple(
        &self,
        model: &Model,
        context: &Context,
        options: SimpleStreamOptions,
    ) -> AssistantMessageEventStream {
        let mut headers = options.base.headers.clone().unwrap_or_default();
        headers.insert("x-xai-token-auth".into(), "xai-grok-cli".into());
        headers.insert(
            "x-grok-client-version".into(),
            sawyer_ai::identity::USER_AGENT.into(),
        );
        headers.insert("x-grok-model-override".into(), model.id.clone());
        let mut options = options;
        options.base.headers = Some(headers);
        self.inner.stream_simple(model, context, options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn router_filters_tools_and_maps_limits_and_pricing() {
        let a = Account::new("work", Kind::Openrouter);
        let m=a.parse_models(&json!({"data":[{"id":"untested"},{"id":"chat","supported_parameters":["tools","reasoning"],"pricing":{"prompt":"0.000002","completion":"0.000005"},"architecture":{"input_modalities":["text","image"]},"context_length":8192,"top_provider":{"max_completion_tokens":1024}}, {"id":"basic","supported_parameters":{"tools":{}}}]})).unwrap();
        assert_eq!(m.len(), 2);
        assert!(m[0].reasoning);
        assert_eq!(m[0].input.len(), 2);
        assert_eq!(m[0].max_tokens, 1024);
        assert_eq!(m[0].cost.input, 2.);
        assert_eq!(m[1].context_window, 32768);
        assert!(m[1].name.contains("unavailable"));
        assert!(a.parse_models(&json!({"data":[{"id":"other"}]})).is_err());
    }
    #[test]
    fn plan_uses_visible_slugs_only() {
        let a = Account::new("work", Kind::Chatgpt);
        let m=a.parse_models(&json!({"models":[{"slug":"hidden"},{"slug":"ok","display_name":"Choice","visibility":"list"}]})).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].id, "ok");
        assert_eq!(m[0].name, "Choice");
    }
    #[test]
    fn grok_keeps_language_models_and_drops_media() {
        let a = Account::new("plan", Kind::Grok);
        let m = a
            .parse_models(&json!({"data":[
                {"id":"grok-imagine-image"},
                {"id":"grok-4.7","context_window":500000,"max_output_tokens":64000},
                {"id":"grok-4.20-multi-agent"},
                {"id":"other"}
            ]}))
            .unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].id, "grok-4.7");
        assert_eq!(m[0].base_url, "https://cli-chat-proxy.grok.com");
        assert!(m[0].reasoning);
        assert_eq!(m[0].api, "openai-responses");
    }
}
