//! HTTP inference for ChatGPT plans. Model and caller settings cannot change the destination or headers.
mod request;
mod response;
#[cfg(test)]
mod tests;

use super::direct::{self, Auth};
use crate::types::{FailureClass, ProviderFailure};
use crate::{
    api, ApiProvider, AssistantMessage, AssistantMessageEvent as E, AssistantMessageEventStream,
    Context, Error, Model, Result, SimpleStreamOptions, StopReason, StreamOptions,
};
use futures::{AsyncBufReadExt, StreamExt, TryStreamExt};
use serde_json::Value;
use std::time::Duration;

const ENDPOINT: &str = "https://api.openai.com/v1/responses";
const NAMESPACE: &str = "sawyer";

pub struct ChatGptProvider {
    client: reqwest::Client,
    #[cfg(test)]
    endpoint: String,
}

impl ChatGptProvider {
    pub fn new(access_token: &str) -> Result<Self> {
        if access_token.is_empty() || access_token.contains(char::is_whitespace) {
            return Err(Error::InvalidCredential);
        }
        Ok(Self {
            client: direct::client(Auth::Bearer, Some(access_token))?,
            #[cfg(test)]
            endpoint: ENDPOINT.into(),
        })
    }
}

impl ApiProvider for ChatGptProvider {
    fn api(&self) -> &str {
        api::OPENAI_RESPONSES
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
        #[cfg(not(test))]
        let endpoint = ENDPOINT;
        #[cfg(test)]
        let endpoint = self.endpoint.as_str();
        let request = self
            .client
            .post(endpoint)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .timeout(Duration::from_millis(
                options.base.timeout_ms.unwrap_or(600_000),
            ))
            .json(&request::body(model, context, options.reasoning));
        let signal = options.base.signal.unwrap_or_default();
        let mut state = response::Response::new(model, context);
        AssistantMessageEventStream::new(async_stream::stream! {
            yield state.start();
            let frames = events(request).take_until(signal.wait());
            futures::pin_mut!(frames);
            'frames: while let Some(frame) = frames.next().await {
                match frame.and_then(|event| state.apply(event)) {
                    Ok(batch) => {
                        for event in batch {
                            if signal.aborted() { break 'frames; }
                            let terminal = event.is_terminal();
                            yield event;
                            if terminal { return; }
                        }
                    }
                    Err(error) => {
                        yield error.event(state.header);
                        return;
                    }
                }
            }
            let mut message = state.header;
            message.stop_reason = StopReason::Aborted;
            message.error_message = Some("Request aborted".into());
            yield E::Error { reason: StopReason::Aborted, error: message };
        })
    }
}

struct Failure {
    text: &'static str,
    class: FailureClass,
    status: Option<u16>,
}

const INVALID: Failure = Failure::permanent("Invalid ChatGPT response");
const INTERRUPTED: Failure = Failure {
    text: "ChatGPT stream ended before completion",
    class: FailureClass::Transport,
    status: None,
};

impl Failure {
    const fn permanent(text: &'static str) -> Self {
        Self {
            text,
            class: FailureClass::Permanent,
            status: None,
        }
    }

    fn provider(value: &Value, status: Option<u16>) -> Self {
        let code = value
            .pointer("/error/code")
            .or_else(|| value.get("code"))
            .and_then(Value::as_str);
        let text = match code {
            Some("subscription_sharing_usage_limit_exceeded") => {
                "ChatGPT plan usage limit exceeded"
            }
            Some("subscription_sharing_usage_unavailable") => "ChatGPT plan usage unavailable",
            Some("context_length_exceeded") => "maximum context length exceeded",
            _ => "ChatGPT request failed",
        };
        Self {
            status,
            ..Self::permanent(text)
        }
    }

    fn event(self, mut message: AssistantMessage) -> E {
        message.stop_reason = StopReason::Error;
        message.error_message = Some(self.text.into());
        message.failure = Some(Box::new(ProviderFailure {
            class: self.class,
            status: self.status,
            retry_after_ms: None,
        }));
        E::Error {
            reason: StopReason::Error,
            error: message,
        }
    }
}

fn events(
    request: reqwest::RequestBuilder,
) -> impl futures::Stream<Item = std::result::Result<Value, Failure>> {
    async_stream::try_stream! {
        let response = request.send().await.map_err(|error| Failure {
            text: "ChatGPT connection failed",
            class: if error.is_timeout() {FailureClass::Timeout} else {FailureClass::Transport},
            status: None,
        })?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let error = response.json::<Value>().await.unwrap_or_default();
            Err(Failure::provider(&error, Some(status)))?;
        } else {
            let bytes = response.bytes_stream().map_err(std::io::Error::other).into_async_read();
            let mut lines = futures::io::BufReader::new(bytes).lines();
            let mut data = String::new();
            while let Some(line) = lines.try_next().await.map_err(|_| INTERRUPTED)? {
                if let Some(field) = line.strip_prefix("data:") {
                    data.push_str(field.trim_start());
                    data.push('\n');
                } else if line.is_empty() && !data.is_empty() {
                    if data.trim() == "[DONE]" { break; }
                    yield serde_json::from_str::<Value>(&data).map_err(|_| INVALID)?;
                    data.clear();
                }
            }
        }
        Err(INTERRUPTED)?;
    }
}
