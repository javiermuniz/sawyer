//! Sawyer identity and default configuration for the shared OpenAI Responses client.
use super::direct::{self, Auth, Mode, SawyerProvider};
use crate::Result;
use sawyer_runtime_providers::openai_responses::{
    OpenAiResponsesProvider as Client, ResponsesOptions,
};

pub const TRANSPORT_ENV: &str = "SAWYER_RESPONSES_TRANSPORT";

pub type OpenAiResponsesProvider = SawyerProvider<Client>;

impl OpenAiResponsesProvider {
    pub fn new(base_url: impl Into<String>) -> Result<Self> {
        Ok(Self::with_client(base_url, crate::identity::client()?))
    }

    pub fn with_client(base_url: impl Into<String>, client: reqwest::Client) -> Self {
        Self::from_inner(
            Client::new(
                base_url,
                client,
                ResponsesOptions {
                    http_only: std::env::var(TRANSPORT_ENV).is_ok_and(|v| v == "sse"),
                    websocket_user_agent: Some(crate::identity::USER_AGENT.into()),
                    session_header: Some("x-lattis-responses-session".into()),
                    reconnect_codes: Some(["lattis_websocket_reconnect".into()].into()),
                    http_fallback_codes: Some(["lattis_websocket_unavailable".into()].into()),
                },
            ),
            Mode::Proxy,
        )
    }

    pub fn direct(base_url: &str, key: Option<&str>) -> Result<Self> {
        let client = direct::client(Auth::Bearer, key)?;
        Ok(Self::from_inner(
            Client::new(
                base_url,
                client,
                ResponsesOptions {
                    http_only: true,
                    ..Default::default()
                },
            ),
            Mode::Direct,
        ))
    }

    pub fn base_url(&self) -> &str {
        self.inner().base_url()
    }
}
