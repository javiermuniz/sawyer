//! User-owned configuration for a single directly addressed model.
use reqwest::Url;
use sawyer_ai::providers::{
    anthropic::AnthropicProvider, openai_completions::OpenAiCompletionsProvider,
    openai_responses::OpenAiResponsesProvider,
};
use sawyer_ai::{api, ApiProvider, Modality, Model};
use serde::Deserialize;
use std::sync::Arc;

const INVALID_API: &str =
    "providerProfile.api must be openai-completions, openai-responses, or anthropic-messages.";
const INVALID_PROFILE: &str =
    "invalid providerProfile in your user settings. Check the profile field names and types.";
const INVALID_BASE: &str =
    "invalid providerProfile.baseUrl. Use an HTTP or HTTPS base URL, optionally ending in /v1.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Fields {
    #[serde(default, deserialize_with = "optional_string")]
    api: Option<String>,
    base_url: String,
    model: String,
    context_window: u64,
    max_tokens: u64,
    #[serde(default, deserialize_with = "optional_string")]
    api_key_env: Option<String>,
}

fn optional_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

pub(crate) struct DirectProfile {
    pub model: Model,
    pub key_env: Option<String>,
}

impl DirectProfile {
    pub fn provider(&self, api: &str) -> Result<Arc<dyn ApiProvider>, String> {
        let key = self
            .key_env
            .as_ref()
            .map(|name| {
                std::env::var(name).ok().filter(|s| !s.is_empty()).ok_or(
                    "providerProfile.apiKeyEnv names an unset or empty environment variable.",
                )
            })
            .transpose()?;
        let base = &self.model.base_url;
        let key = key.as_deref();
        match api {
            api::OPENAI_COMPLETIONS => Ok(Arc::new(
                OpenAiCompletionsProvider::direct(base, key).map_err(|e| e.to_string())?,
            )),
            api::OPENAI_RESPONSES => Ok(Arc::new(
                OpenAiResponsesProvider::direct(base, key).map_err(|e| e.to_string())?,
            )),
            api::ANTHROPIC_MESSAGES => Ok(Arc::new(
                AnthropicProvider::direct(base, key).map_err(|e| e.to_string())?,
            )),
            _ => Err(INVALID_API.into()),
        }
    }

    pub fn parse(raw: &serde_json::Value, api_override: Option<&str>) -> Result<Self, String> {
        if !raw.is_object() {
            return Err(INVALID_PROFILE.into());
        }
        let fields = Fields::deserialize(raw).map_err(|_| INVALID_PROFILE)?;
        if fields.model.trim().is_empty()
            || fields.api_key_env.as_ref().is_some_and(|key| {
                key.is_empty() || key.contains(['=', '\0']) || key.trim().is_empty()
            })
        {
            return Err(INVALID_PROFILE.into());
        }
        let api = api_override.or(fields.api.as_deref()).unwrap_or_default();
        let provider = match api {
            api::OPENAI_COMPLETIONS | api::OPENAI_RESPONSES => "openai",
            api::ANTHROPIC_MESSAGES => "anthropic",
            "" => "direct",
            _ => return Err(INVALID_API.into()),
        };
        if fields.context_window == 0 || fields.max_tokens == 0 {
            return Err("providerProfile.contextWindow and providerProfile.maxTokens must both be greater than zero.".into());
        }
        if fields.max_tokens > fields.context_window {
            return Err(
                "providerProfile.maxTokens must not exceed providerProfile.contextWindow.".into(),
            );
        }
        // The WHATWG parser repairs missing authority separators and discards
        // empty userinfo. A profile requires an explicit authority without credentials.
        let (_, rest) = fields.base_url.split_once("://").ok_or(INVALID_BASE)?;
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.is_empty() || authority.contains('@') || fields.base_url.contains('\\') {
            return Err(INVALID_BASE.into());
        }
        let url = Url::parse(&fields.base_url).map_err(|_| INVALID_BASE)?;
        let path = url.path().strip_suffix('/').unwrap_or(url.path());
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || path.ends_with('/')
            || path.ends_with("/v1/v1")
            || path.ends_with("/chat/completions")
            || path.ends_with("/responses")
            || path.ends_with("/messages")
        {
            return Err(INVALID_BASE.into());
        }
        let address = url.as_str().trim_end_matches('/');
        let base_url = if path.ends_with("/v1") {
            address.strip_suffix("/v1").unwrap_or(address)
        } else {
            address
        };
        Ok(Self {
            model: Model {
                id: fields.model.clone(),
                name: fields.model,
                api: api.into(),
                provider: provider.into(),
                base_url: base_url.into(),
                reasoning: false,
                thinking_level_map: None,
                input: vec![Modality::Text],
                cost: Default::default(),
                context_window: fields.context_window,
                max_tokens: fields.max_tokens,
                headers: None,
                compat: None,
            },
            key_env: fields.api_key_env,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn provider_base_preserves_the_origin_and_encoded_prefix() {
        for (input, expected) in [
            ("https://v1", "https://v1"),
            ("https://v1/v1/", "https://v1"),
            (
                "https://example.test/relay%2Fblue/",
                "https://example.test/relay%2Fblue",
            ),
            ("http://[::1]:8080/relay/v1", "http://[::1]:8080/relay"),
        ] {
            let profile=DirectProfile::parse(&json!({"api":"openai-completions","baseUrl":input,"model":"model","contextWindow":10,"maxTokens":2}), None).unwrap();
            assert_eq!(profile.model.base_url, expected);
            assert!(profile.key_env.is_none());
        }
    }

    #[test]
    fn invalid_destinations_do_not_appear_in_the_diagnostic() {
        for input in [
            "unix:///tmp/test",
            "https:example.test",
            "https:///example.test",
            "https://@example.test",
            "invalid",
            "https://name:pass@host",
            "https://host?key=fixture",
            "https://host#fragment",
            "https://host/relay/v1/v1",
            "https://host/v1/chat/completions/",
            "https://host/relay/v1/messages",
            "https://host/relay/v1/responses/",
        ] {
            let profile = json!({"api":"openai-completions","baseUrl":input,"model":"model","contextWindow":10,"maxTokens":2});
            assert_eq!(
                DirectProfile::parse(&profile, None).err().as_deref(),
                Some(INVALID_BASE)
            );
        }
    }

    #[test]
    fn effective_api_selects_the_adapter_and_model_provider() {
        let apis = [
            ("openai-completions", "openai"),
            ("openai-responses", "openai"),
            ("anthropic-messages", "anthropic"),
        ];
        let no_api = json!({"model":"test","baseUrl":"https://example.test","contextWindow":10,"maxTokens":2});
        assert!(DirectProfile::parse(&no_api, None)
            .unwrap()
            .model
            .api
            .is_empty());
        assert_eq!(
            DirectProfile::parse(&no_api, Some("openai-responses"))
                .unwrap()
                .model
                .api,
            "openai-responses"
        );
        for (configured, _) in apis {
            let raw = json!({"api":configured,"baseUrl":"https://example.test/v1/","model":"test","contextWindow":10,"maxTokens":2});
            assert_eq!(
                DirectProfile::parse(&raw, None).unwrap().model.api,
                configured
            );
            for (selected, provider) in apis {
                let profile = DirectProfile::parse(&raw, Some(selected)).unwrap();
                assert_eq!(profile.model.api, selected);
                assert_eq!(profile.model.provider, provider);
                assert_eq!(profile.provider(selected).unwrap().api(), selected);
            }
            assert!(DirectProfile::parse(&raw, Some("unknown")).is_err());
        }
    }

    proptest::proptest! {
        #[test]
        fn prop_direct_limits_and_prefix_survive_profile_parsing(
            window in 0u64..100_000, tokens in 0u64..100_000,
            prefix in "[a-z]{1,12}", versioned in proptest::bool::ANY, slash in proptest::bool::ANY,
        ) {
            let base = format!("https://example.test/{prefix}/a%2Fb");
            let address = format!("{base}{}{}", if versioned { "/v1" } else { "" }, if slash { "/" } else { "" });
            let value = json!({"api":"openai-completions","model":"test","baseUrl":address,
                              "contextWindow":window,"maxTokens":tokens,"apiKeyEnv":"EXAMPLE_KEY"});
            match DirectProfile::parse(&value, None) {
                Ok(profile) => {
                    proptest::prop_assert!(tokens > 0 && tokens <= window);
                    proptest::prop_assert_eq!(profile.model.base_url, base);
                    proptest::prop_assert_eq!((profile.model.context_window, profile.model.max_tokens), (window, tokens));
                    proptest::prop_assert_eq!(profile.key_env.as_deref(), Some("EXAMPLE_KEY"));
                }
                Err(_) => proptest::prop_assert!(tokens == 0 || tokens > window),
            }
        }
    }
}
