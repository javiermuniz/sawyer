//! Sawyer session headers and cache retention for the shared Anthropic Messages client.
use super::direct::{self, Auth, Mode, ProviderHook, SawyerProvider};
use crate::{CacheRetention, Model, Result, StreamOptions};
use sawyer_runtime_providers::anthropic::{AnthropicOptions, AnthropicProvider as Client};

/// Request hook that injects Sawyer headers and Anthropic cache retention.
pub struct AnthropicHook;

impl ProviderHook for AnthropicHook {
    fn configure(model: &Model, options: &mut StreamOptions) {
        options.headers = crate::identity::request_headers(model, options);
        options.cache_retention = Some(resolve_cache_retention(options));
    }
}

pub type AnthropicProvider = SawyerProvider<Client, AnthropicHook>;

impl AnthropicProvider {
    pub fn new(base_url: &str, client: reqwest::Client) -> Self {
        Self::from_inner(
            Client::new(base_url, client, AnthropicOptions::default()),
            Mode::Proxy,
        )
    }

    pub fn direct(base_url: &str, key: Option<&str>) -> Result<Self> {
        let client = direct::client(Auth::Anthropic, key)?;
        Ok(Self::from_inner(
            Client::new(base_url, client, AnthropicOptions::default()),
            Mode::Direct,
        ))
    }
}

fn resolve_cache_retention(options: &StreamOptions) -> CacheRetention {
    if let Some(r) = options.cache_retention {
        return r;
    }
    let env_long = options
        .env
        .as_ref()
        .and_then(|m| m.get("SAWYER_CACHE_RETENTION").cloned())
        .or_else(|| std::env::var("SAWYER_CACHE_RETENTION").ok())
        .as_deref()
        == Some("long");
    if env_long {
        CacheRetention::Long
    } else {
        CacheRetention::Short
    }
}
