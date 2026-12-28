//! Sawyer model catalog and its configured network connection.
//! Catalog producers can use the same fixture to check their output.
//!
//! Version 1 endpoint contract: a model's baseUrl is an advertised hint. The
//! reader replaces it before provider construction with the connection base
//! of the launcher-supplied catalog URL (remove /agent/model-catalog, preserving
//! scheme, authority and any forwarding path prefix). It must not dial a bind
//! address such as 0.0.0.0 or replace its relay address with a server hint.
use sawyer_ai::Model;
#[cfg(test)]
use sawyer_ai::ModelCompat;
use serde::{Deserialize, Serialize};

fn has_credentials(url: &reqwest::Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

/// One configured source serves startup and later interactive refreshes.
pub(crate) struct CatalogSource {
    url: reqwest::Url,
    display_url: reqwest::Url,
    api_override: Option<String>,
    default_api: Option<String>,
    provider_base: String,
    client: reqwest::Client,
}

pub(crate) enum ModelSource {
    Catalog(Box<CatalogSource>),
    Direct(Box<crate::provider_profile::DirectProfile>),
    Account(std::sync::Arc<crate::accounts::Account>),
}

impl ModelSource {
    pub fn select(
        direct: bool,
        url: Option<String>,
        raw_profile: Option<&serde_json::Value>,
        api_override: Option<&str>,
        default_api: Option<&str>,
    ) -> Result<Self, String> {
        if let Some(url) = url.as_deref().filter(|_| !direct) {
            let mut catalog = CatalogSource::new(url)?;
            catalog.api_override = api_override.map(str::to_owned);
            catalog.default_api = default_api.map(str::to_owned);
            return Ok(Self::Catalog(Box::new(catalog)));
        }
        if !direct && raw_profile.is_none() {
            if let Some(account) = crate::accounts::active()? {
                return Ok(Self::Account(std::sync::Arc::new(
                    account.select(api_override)?,
                )));
            }
        }
        let raw = raw_profile.ok_or(if direct {
            "--direct-provider requires providerProfile in your user settings."
        } else if crate::accounts::managed() {
            "no model source configured. Set providerProfile in your user settings or pass --model-catalog-url <url>."
        } else {
            "no model source configured. Run `sawyer login` in a terminal, set providerProfile in your user settings or pass --model-catalog-url <url>."
        })?;
        let mut raw = raw.clone();
        if let Some(fields) = raw.as_object_mut() {
            if let Some(api) = api_override {
                fields.insert("api".into(), api.into());
            } else if let Some(api) = default_api {
                fields.entry("api").or_insert_with(|| api.into());
            }
        }
        crate::provider_profile::DirectProfile::parse(&raw, api_override)
            .map(|profile| Self::Direct(Box::new(profile)))
    }

    /// Show only the catalog host. Even a URL without userinfo can contain a secret in its path.
    pub fn display_label(&self) -> String {
        match self {
            Self::Account(account) => {
                let name = account.name();
                let kind = account.kind_label();
                if name == kind {
                    kind.to_owned()
                } else {
                    format!("{name} ({kind})")
                }
            }
            Self::Direct(profile) => format!("direct ({})", profile.model.provider),
            Self::Catalog(catalog) => match catalog.display_url.host_str() {
                Some(host) => format!("catalog ({host})"),
                None => "catalog".into(),
            },
        }
    }

    pub fn provider_base(&self) -> &str {
        match self {
            Self::Catalog(catalog) => catalog.provider_base(),
            Self::Account(account) => account.base(),
            Self::Direct(profile) => &profile.model.base_url,
        }
    }

    pub fn key_env(&self) -> Option<&str> {
        match self {
            Self::Catalog(_) => None,
            Self::Account(account) => account.key_env(),
            Self::Direct(profile) => profile.key_env.as_deref(),
        }
    }

    pub async fn fetch_models(&self) -> Result<Vec<Model>, String> {
        match self {
            Self::Catalog(catalog) => catalog.fetch_models().await,
            Self::Account(account) => account.models().await,
            Self::Direct(profile) => Ok(vec![profile.model.clone()]),
        }
    }

    pub async fn initial_models(&self) -> Result<Vec<Model>, String> {
        match self {
            Self::Catalog(catalog) => catalog.initial_models().await,
            Self::Account(account) => account.models().await,
            Self::Direct(profile) => Ok(vec![profile.model.clone()]),
        }
    }
}

impl CatalogSource {
    pub(crate) fn new(address: &str) -> Result<Self, String> {
        let url = reqwest::Url::parse(address).map_err(|_| "invalid model catalog URL")?;
        if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
            return Err("invalid model catalog URL".into());
        }
        let mut display_url = url.clone();
        display_url
            .set_username("")
            .map_err(|_| "invalid model catalog URL")?;
        display_url
            .set_password(None)
            .map_err(|_| "invalid model catalog URL")?;
        display_url.set_query(None);
        display_url.set_fragment(None);
        let provider_base = display_url
            .as_str()
            .strip_suffix("/agent/model-catalog")
            .ok_or("the model catalog URL must end in /agent/model-catalog.")?
            .to_owned();
        let client = if has_credentials(&url) {
            // reqwest's default redirect filtering compares host and port. Authenticate
            // only within the configured origin, which includes the scheme as well.
            sawyer_ai::identity::client_builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| format!("could not reach the model catalog at {display_url}."))?
        } else {
            sawyer_ai::identity::client()
                .map_err(|_| format!("could not reach the model catalog at {display_url}."))?
        };
        Ok(Self {
            url,
            display_url,
            api_override: None,
            default_api: None,
            provider_base,
            client,
        })
    }

    pub(crate) fn provider_base(&self) -> &str {
        &self.provider_base
    }

    /// Reuse the ordinary pool. A catalog with Basic credentials has its own
    /// redirect policy, while provider requests retain Sawyer's HTTP defaults.
    pub(crate) fn provider_client(&self) -> Result<reqwest::Client, sawyer_ai::Error> {
        if has_credentials(&self.url) {
            sawyer_ai::identity::client()
        } else {
            Ok(self.client.clone())
        }
    }

    pub(crate) async fn initial_models(&self) -> Result<Vec<Model>, String> {
        let models = self.fetch_models().await?;
        if models.is_empty() {
            return Err(format!(
                "the model catalog at {} returned no models.",
                self.display_url
            ));
        }
        Ok(models)
    }

    async fn response(&self) -> Result<reqwest::Response, String> {
        use reqwest::header::{AUTHORIZATION, LOCATION};
        let unreachable = || format!("could not reach the model catalog at {}.", self.display_url);
        let get = self.client.get(self.url.clone());
        if !has_credentials(&self.url) {
            return get.send().await.map_err(|_| unreachable());
        }
        let mut request = get.build().map_err(|_| unreachable())?;
        // The request builder has already decoded userinfo into the Basic header.
        let mut auth = request.headers().get(AUTHORIZATION).cloned();
        let mut redirects = 0;
        loop {
            let response = self
                .client
                .execute(request)
                .await
                .map_err(|_| unreachable())?;
            if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                return Ok(response);
            }
            let Some(location) = response.headers().get(LOCATION) else {
                return Ok(response);
            };
            let next = response
                .url()
                .join(location.to_str().map_err(|_| unreachable())?)
                .map_err(|_| unreachable())?;
            if redirects == 10 || !matches!(next.scheme(), "http" | "https") {
                return Err(unreachable());
            }
            redirects += 1;
            request = self
                .redirect_get(next, &mut auth)
                .map_err(|()| unreachable())?
                .build()
                .map_err(|_| unreachable())?;
        }
    }

    fn redirect_get(
        &self,
        mut next: reqwest::Url,
        auth: &mut Option<reqwest::header::HeaderValue>,
    ) -> Result<reqwest::RequestBuilder, ()> {
        if next.origin() != self.url.origin() {
            *auth = None;
        }
        // Remove any userinfo from the redirect URL so only the original origin supplies auth.
        next.set_username("")?;
        next.set_password(None)?;
        let get = self.client.get(next);
        Ok(match auth.as_ref() {
            Some(value) => get.header(reqwest::header::AUTHORIZATION, value),
            None => get,
        })
    }

    pub(crate) async fn fetch_models(&self) -> Result<Vec<Model>, String> {
        let response = self.response().await?;
        if !response.status().is_success() {
            return Err(format!(
                "model catalog request returned HTTP {}.",
                response.status().as_u16()
            ));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|_| "invalid model catalog")?;
        let mut catalog = ModelCatalog::parse(&bytes).map_err(|err| match err {
            CatalogError::UnsupportedVersion(_) => err.to_string(),
            CatalogError::Json(_) => "invalid model catalog".into(),
        })?;
        for model in &mut catalog.models {
            model.base_url.clone_from(&self.provider_base);
            if let Some(api) = self
                .api_override
                .as_ref()
                .or_else(|| self.default_api.as_ref().filter(|_| model.api.is_empty()))
            {
                model.api.clone_from(api);
            }
        }
        Ok(catalog.models)
    }
}

#[test]
fn source_labels_exclude_credentials_endpoints_and_key_names() {
    let url =
        "https://reader:secret@catalog.example:8443/private/agent/model-catalog?key=value#frag";
    let catalog = ModelSource::select(false, Some(url.into()), None, None, None).unwrap();
    assert_eq!(catalog.display_label(), "catalog (catalog.example)");

    let profile = serde_json::json!({
        "api": "openai-responses", "baseUrl": "https://example.test/private",
        "model": "fixture", "contextWindow": 100, "maxTokens": 10, "apiKeyEnv": "FIXTURE_KEY"
    });
    let direct = ModelSource::select(true, None, Some(&profile), None, None).unwrap();
    assert_eq!(direct.display_label(), "direct (openai)");
}

#[tokio::test]
async fn catalog_credentials_are_bound_to_one_origin_for_the_whole_redirect_chain() {
    use reqwest::header::{HeaderValue, AUTHORIZATION};
    let url = "https://reader:example@catalog.example:8443/agent/model-catalog";
    let source = CatalogSource::new(url).unwrap();
    for other in [
        "http://catalog.example:8443/models",
        "https://catalog.example:9443/models",
        "https://relay.example:8443/models",
    ] {
        let mut auth = Some(HeaderValue::from_static("Basic Zml4dHVyZTpleGFtcGxl"));
        for (target, expected) in [
            ("https://catalog.example:8443/next", true),
            (other, false),
            ("https://ignored:example@catalog.example:8443/return", false),
        ] {
            let request = source
                .redirect_get(target.parse().unwrap(), &mut auth)
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(request.headers().contains_key(AUTHORIZATION), expected);
            assert!(!has_credentials(request.url()));
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelCatalog {
    version: u32,
    models: Vec<Model>,
}

#[derive(Debug)]
enum CatalogError {
    Json(serde_json::Error),
    UnsupportedVersion(u32),
}
impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(error) => write!(f, "invalid model catalog: {error}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported model catalog version: {version}")
            }
        }
    }
}
impl ModelCatalog {
    fn parse(bytes: &[u8]) -> Result<Self, CatalogError> {
        // Serde also accepts a struct as a positional array. Catalog versions
        // are identified by a named field in a JSON object.
        if bytes.trim_ascii_start().first() == Some(&b'[') {
            return Err(CatalogError::Json(serde::de::Error::custom(
                "expected a model catalog object",
            )));
        }
        let catalog: Self = serde_json::from_slice(bytes).map_err(|error| {
            // A future version can replace the models field or its element type.
            // Keep the ordinary v1 parse to one pass and retain its exact errors.
            #[derive(Deserialize)]
            struct Version {
                version: u32,
            }
            match serde_json::from_slice::<Version>(bytes) {
                Ok(Version { version }) if version != 1 => {
                    CatalogError::UnsupportedVersion(version)
                }
                _ => CatalogError::Json(error),
            }
        })?;
        if catalog.version != 1 {
            return Err(CatalogError::UnsupportedVersion(catalog.version));
        }
        Ok(catalog)
    }
}

#[test]
fn unknown_catalog_version_can_change_the_payload_shape() {
    for bytes in [
        br#"{"models":[{"new_field":"future model"}],"version":2}"#.as_slice(),
        br#"{"version":2,"entries":[]}"#,
    ] {
        let error = ModelCatalog::parse(bytes).unwrap_err();
        assert!(matches!(error, CatalogError::UnsupportedVersion(2)));
        assert_eq!(error.to_string(), "unsupported model catalog version: 2");
    }
}

#[test]
fn invalid_catalogs_keep_the_v1_or_json_error() {
    for bytes in [
        br#"{"models":[{}],"version":1}"#.as_slice(),
        br#"{"version":1,"models":[],"extra":true}"#,
        br#"{"version":2,"version":1,"models":[]}"#,
        br#"{"models":[]}"#,
        br#"{"version":"2","models":[]}"#,
        br#"{"version":2,"entries":["#,
    ] {
        let expected = serde_json::from_slice::<ModelCatalog>(bytes).unwrap_err();
        let Err(CatalogError::Json(error)) = ModelCatalog::parse(bytes) else {
            panic!("expected a catalog JSON error");
        };
        assert_eq!(error.to_string(), expected.to_string());
    }
    for bytes in [b" [1,[]]".as_slice(), b"[2,[]]", b"[2]"] {
        assert!(matches!(
            ModelCatalog::parse(bytes),
            Err(CatalogError::Json(_))
        ));
    }
}

#[test]
fn neutral_catalog_golden_is_the_typed_sawyer_contract() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../tests/fixtures/model_catalog.json")).unwrap();
    let expected = &fixture["expected"];
    let catalog = ModelCatalog::parse(&serde_json::to_vec(expected).unwrap()).unwrap();
    assert_eq!(serde_json::to_value(&catalog).unwrap(), *expected);
    for model in &catalog.models {
        // Every added field requires a catalog decision, even an optional field
        // that would otherwise disappear during a golden round trip.
        let Model {
            id: _,
            name: _,
            api: _,
            provider: _,
            base_url: _,
            reasoning: _,
            thinking_level_map: _,
            input: _,
            cost: _,
            context_window: _,
            max_tokens: _,
            headers: _,
            compat,
        } = model;
        let ModelCompat {
            supports_store: _,
            supports_developer_role: _,
            supports_reasoning_effort: _,
            supports_usage_in_streaming: _,
            max_tokens_field: _,
            requires_tool_result_name: _,
            requires_assistant_after_tool_result: _,
            requires_thinking_as_text: _,
            requires_reasoning_content_on_assistant_messages: _,
            thinking_format: _,
            open_router_routing: _,
            vercel_gateway_routing: _,
            zai_tool_stream: _,
            supports_strict_mode: _,
            cache_control_format: _,
            send_session_id_header: _,
            supports_long_cache_retention: _,
            supports_responses_websocket: _,
            supports_eager_tool_input_streaming: _,
            send_session_affinity_headers: _,
            supports_cache_control_on_tools: _,
            supports_temperature: _,
            force_adaptive_thinking: _,
            allow_empty_signature: _,
        } = compat.as_ref().unwrap();
    }
}

#[test]
fn neutral_catalog_refuses_unknown_version_and_envelope_fields() {
    assert_eq!(
        ModelCatalog::parse(br#"{"version":2,"models":[]}"#)
            .unwrap_err()
            .to_string(),
        "unsupported model catalog version: 2"
    );
    assert!(matches!(
        ModelCatalog::parse(br#"{"version":1,"models":[],"extra":true}"#),
        Err(CatalogError::Json(_))
    ));
    assert!(matches!(
        ModelCatalog::parse(br#"{"models":[]}"#),
        Err(CatalogError::Json(_))
    ));
}

#[cfg(test)]
proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(128))]
    #[test]
    fn prop_catalog_forwarding_prefix_excludes_credentials_and_query(
        prefix in "[a-z]{1,12}", segment in "[a-z]{1,12}", port in 10000u16..20000,
        trailing_slash in proptest::bool::ANY
    ) {
        let authority = format!("example.test:{port}");
        let path = format!("/{prefix}/a%2Fb/{segment}");
        let suffix = if trailing_slash { "/agent/model-catalog/" } else { "/agent/model-catalog" };
        let address = format!("https://fixture:secret@{authority}{path}{suffix}?secret=fixture#fragment");
        match CatalogSource::new(&address) {
            Ok(source) => {
                proptest::prop_assert!(!trailing_slash);
                proptest::prop_assert_eq!(source.provider_base(), format!("https://{authority}{path}"));
                proptest::prop_assert_eq!(source.display_url.as_str(), format!("https://{authority}{path}{suffix}"));
            }
            Err(error) => {
                proptest::prop_assert!(trailing_slash);
                proptest::prop_assert_eq!(error, "the model catalog URL must end in /agent/model-catalog.");
            }
        }
    }

    #[test]
    fn prop_catalog_version_is_closed(version in proptest::prelude::any::<u32>()) {
        let bytes = serde_json::to_vec(&serde_json::json!({"version":version,"models":[]})).unwrap();
        match ModelCatalog::parse(&bytes) {
            Ok(catalog) => proptest::prop_assert_eq!(catalog.version, 1),
            Err(CatalogError::UnsupportedVersion(found)) => {
                proptest::prop_assert_eq!(found, version);
                proptest::prop_assert_ne!(version, 1);
            }
            Err(CatalogError::Json(error)) => proptest::prop_assert!(false, "{error}"),
        }
    }
}
