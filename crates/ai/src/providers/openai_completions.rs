//! Sawyer identity and default configuration for the shared OpenAI Completions client.
use super::direct::{self, Auth, Mode, SawyerProvider};
use crate::Result;
use sawyer_runtime_providers::openai_completions::{
    CompletionsOptions, OpenAiCompletionsProvider as Client,
};

pub type OpenAiCompletionsProvider = SawyerProvider<Client>;

impl OpenAiCompletionsProvider {
    pub fn new(base_url: impl Into<String>) -> Result<Self> {
        Ok(Self::with_client(base_url, crate::identity::client()?))
    }

    pub fn with_client(base_url: impl Into<String>, client: reqwest::Client) -> Self {
        Self::from_inner(
            Client::new(
                base_url,
                client,
                CompletionsOptions {
                    transport_error_api: Some("lattis".into()),
                    encrypted_reasoning_prefix: Some("lattis1:".into()),
                },
            ),
            Mode::Proxy,
        )
    }

    /// Direct provider credentials live in a dedicated HTTP client. The wire
    /// always posts to its fixed base and redirects are disabled.
    pub fn direct(base_url: &str, key: Option<&str>) -> Result<Self> {
        let client = direct::client(Auth::Bearer, key)?;
        Ok(Self::from_inner(
            Client::new(base_url, client, CompletionsOptions::default()),
            Mode::Direct,
        ))
    }

    pub fn base_url(&self) -> &str {
        self.inner().base_url()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{FailureClass, ProviderFailure};
    use crate::{
        AssistantMessage, AssistantMessageDiagnostic, AssistantMessageEvent,
        AssistantMessageEventStream, StopReason,
    };
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn prop_direct_error_drops_provider_text_and_keeps_retry_classification(
            suffix in "[A-Z0-9]{1,60}",
            status in proptest::option::of(400u16..600),
            delay in proptest::option::of(0u64..60000),
            overflow in any::<bool>(),
            veto in any::<bool>(),
            direct in any::<bool>(),
        ) {
            let private = format!("PRIVATE-{suffix}");
            let reason = format!("{} {} {private}",
                if veto { "INVALID API KEY" } else { "upstream busy" },
                if overflow { "MAXIMUM CONTEXT LENGTH" } else { "" });
            let message = AssistantMessage {
                stop_reason: StopReason::Error,
                error_message: Some(reason),
                diagnostics: Some(vec![AssistantMessageDiagnostic {
                    kind: "provider".into(), timestamp: 1, error: None,
                    details: Some(serde_json::json!({"raw": private})),
                }]),
                failure: Some(Box::new(ProviderFailure { class: FailureClass::Transport, status, retry_after_ms: delay })),
                ..Default::default()
            };
            let provider = if direct {
                OpenAiCompletionsProvider::direct("https://example.test", None).unwrap()
            } else {
                OpenAiCompletionsProvider::new("https://example.test").unwrap()
            };
            let event = AssistantMessageEvent::Error { reason: StopReason::Error, error: message.clone() };
            let stream = AssistantMessageEventStream::new(futures::stream::iter([event]));
            let result = futures::executor::block_on(provider.events(stream).into_message());
            if direct {
                let expected = match (status, overflow) {
                    (Some(status), true) => format!("provider returned HTTP {status}: maximum context length exceeded"),
                    (Some(status), false) => format!("provider returned HTTP {status}"),
                    (None, true) => "maximum context length exceeded".into(),
                    (None, false) => "provider request failed".into(),
                };
                prop_assert_eq!(result.error_message.as_deref(), Some(expected.as_str()));
                prop_assert!(result.diagnostics.is_none());
                prop_assert!(!serde_json::to_string(&result).unwrap().contains(&private));
                let failure = result.failure.unwrap();
                prop_assert_eq!(failure.class, if veto { FailureClass::Permanent } else { FailureClass::Transport });
                prop_assert_eq!((failure.status, failure.retry_after_ms), (status, delay));
            } else {
                prop_assert_eq!(result, message);
            }
        }
    }
}
