//! Grok subscription sign-in. Tokens stay in the account store and never enter logs.
use super::{
    oauth::{browser, now, Registration},
    store::Secret,
    Result,
};
use reqwest::{StatusCode, Url};
use serde_json::Value;
use std::time::{Duration, Instant};

const ISSUER: &str = "https://auth.x.ai";
const DISCOVERY: &str = "https://auth.x.ai/.well-known/openid-configuration";
const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const PROXY: &str = "https://cli-chat-proxy.grok.com";
const TOKEN_AUTH: &str = "xai-grok-cli";
const CLIENT_ENV: &str = "SAWYER_XAI_OAUTH_CLIENT_ID";
const MISSING_CLIENT: &str = "Grok sign-in needs an xAI OAuth client ID. xAI has not issued a public Sawyer client. Set SAWYER_XAI_OAUTH_CLIENT_ID or xaiOauthClientId in user settings after xAI registers Sawyer. Until then, use `sawyer login xai` with an API key.";
const DENIED: &str = "Sign-in failed or permission was denied. No account was changed.";
const EXPIRED: &str = "Grok session unavailable. Sign in again with `sawyer login grok NAME`.";
pub(super) const INELIGIBLE: &str = "This Grok plan cannot use Sawyer. Use a SuperGrok, X Premium, or X subscription plan that includes Grok access, or run `sawyer login xai` for API billing.";
const PENDING: Duration = Duration::from_secs(600);

#[derive(Clone)]
struct Endpoints {
    discovery: String,
    device: String,
    token: String,
    revoke: String,
    userinfo: String,
    proxy: String,
    https_only: bool,
}

impl Endpoints {
    fn live() -> Self {
        Self {
            discovery: DISCOVERY.into(),
            device: format!("{ISSUER}/oauth2/device/code"),
            token: format!("{ISSUER}/oauth2/token"),
            revoke: format!("{ISSUER}/oauth2/revoke"),
            userinfo: format!("{ISSUER}/oauth2/userinfo"),
            proxy: PROXY.into(),
            https_only: true,
        }
    }
}

#[cfg(test)]
static TEST_ENDPOINTS: std::sync::Mutex<Option<Endpoints>> = std::sync::Mutex::new(None);
#[cfg(test)]
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn endpoints() -> Endpoints {
    #[cfg(test)]
    if let Ok(guard) = TEST_ENDPOINTS.lock() {
        if let Some(endpoints) = guard.clone() {
            return endpoints;
        }
    }
    Endpoints::live()
}

pub(super) fn proxy_base() -> &'static str {
    PROXY
}

pub(super) fn client_id() -> Result<String> {
    if let Ok(value) = std::env::var(CLIENT_ENV) {
        return parse_client(&value);
    }
    let Some(dir) = crate::config::paths::user_config_dir() else {
        return Err(MISSING_CLIENT.into());
    };
    let path = dir.join("settings.json");
    let Ok(bytes) = std::fs::read(&path) else {
        return Err(MISSING_CLIENT.into());
    };
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| MISSING_CLIENT)?;
    match value.get("xaiOauthClientId").and_then(Value::as_str) {
        Some(id) => parse_client(id),
        None => Err(MISSING_CLIENT.into()),
    }
}

fn parse_client(value: &str) -> Result<String> {
    let id = value.trim();
    if id.len() < 8
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err("Invalid xAI OAuth client ID.".into());
    }
    Ok(id.into())
}

fn oauth_host(host: &str) -> bool {
    host == "x.ai" || host.ends_with(".x.ai")
}

fn trusted_oauth(url: &str) -> Result<Url> {
    let parsed = Url::parse(url).map_err(|_| DENIED)?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !oauth_host(parsed.host_str().unwrap_or_default())
    {
        return Err(DENIED.into());
    }
    Ok(parsed)
}

fn http(https_only: bool) -> Result<reqwest::Client> {
    sawyer_ai::identity::client_builder()
        .https_only(https_only)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| "Cannot create a secure provider client.".into())
}

async fn read_json(mut response: reqwest::Response) -> Result<(StatusCode, Value)> {
    let status = response.status();
    let mut bytes = vec![];
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Provider response interrupted.")?
    {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return Err("Provider response too large.".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok((status, value))
}

fn oauth_error(status: StatusCode, body: &Value) -> String {
    match body.get("error").and_then(Value::as_str) {
        Some("invalid_client") => MISSING_CLIENT.into(),
        Some("access_denied" | "authorization_denied") => DENIED.into(),
        Some("expired_token") => "Sign-in timed out. Start a new login.".into(),
        Some("invalid_grant") => EXPIRED.into(),
        _ if status.as_u16() == 403 || status.as_u16() == 402 => INELIGIBLE.into(),
        _ => DENIED.into(),
    }
}

async fn discover() -> Result<Endpoints> {
    let current = endpoints();
    if !current.https_only {
        return Ok(current);
    }
    let response = http(true)?
        .get(&current.discovery)
        .send()
        .await
        .map_err(|_| "Provider unavailable. Check the network and try again.")?;
    let (status, doc) = read_json(response).await?;
    if !status.is_success() || doc["issuer"] != ISSUER {
        return Err(DENIED.into());
    }
    let device = trusted_oauth(text(&doc, "device_authorization_endpoint")?)?;
    let token = trusted_oauth(text(&doc, "token_endpoint")?)?;
    let revoke = trusted_oauth(text(&doc, "revocation_endpoint")?)?;
    let userinfo = trusted_oauth(text(&doc, "userinfo_endpoint")?)?;
    Ok(Endpoints {
        discovery: current.discovery,
        device: device.into(),
        token: token.into(),
        revoke: revoke.into(),
        userinfo: userinfo.into(),
        proxy: current.proxy,
        https_only: true,
    })
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DENIED.into())
}

async fn form(url: &str, fields: &[(&str, &str)], https_only: bool) -> Result<(StatusCode, Value)> {
    let response = http(https_only)?
        .post(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(fields)
        .send()
        .await
        .map_err(|_| "Provider unavailable. Check the network and try again.")?;
    read_json(response).await
}

fn grant(data: &Value, previous: Option<&Secret>) -> Result<Secret> {
    if !text(data, "token_type")?.eq_ignore_ascii_case("bearer") {
        return Err(DENIED.into());
    }
    let lifetime = data["expires_in"]
        .as_u64()
        .filter(|&s| s > 0)
        .ok_or(DENIED)?;
    let refresh = match data.get("refresh_token") {
        Some(_) => text(data, "refresh_token")?,
        None => previous.and_then(|s| s.refresh.as_deref()).ok_or(DENIED)?,
    };
    Ok(Secret {
        access: text(data, "access_token")?.into(),
        refresh: Some(refresh.into()),
        scope: data
            .get("scope")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| previous.and_then(|s| s.scope.clone()))
            .or_else(|| Some(SCOPE.into())),
        expires: Some(now().checked_add(lifetime).ok_or(DENIED)?),
    })
}

fn positive_seconds(value: &Value, default: u64) -> u64 {
    value.as_u64().filter(|&s| s > 0).unwrap_or(default)
}

pub(super) async fn login(remote: bool) -> Result<(Secret, Registration)> {
    let client = client_id()?;
    let endpoints = discover().await?;
    let (status, device) = form(
        &endpoints.device,
        &[("client_id", &client), ("scope", SCOPE)],
        endpoints.https_only,
    )
    .await?;
    if !status.is_success() {
        return Err(oauth_error(status, &device));
    }
    let user_code = text(&device, "user_code")?;
    let verification = if endpoints.https_only {
        trusted_oauth(text(&device, "verification_uri")?)?
    } else {
        Url::parse(text(&device, "verification_uri")?).map_err(|_| DENIED)?
    };
    let complete = device
        .get("verification_uri_complete")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|url| {
            if endpoints.https_only {
                trusted_oauth(url)
            } else {
                Url::parse(url).map_err(|_| DENIED.into())
            }
        })
        .transpose()?;
    let open = complete.as_ref().unwrap_or(&verification);
    eprintln!("Open this link on a trusted device. Keep the link and code out of chat and logs.");
    eprintln!("{verification}");
    eprintln!("Enter code: {user_code}");
    if !remote {
        eprintln!("Complete sign-in in your browser. Press Ctrl+C to cancel.");
        let _ = browser(open);
    } else {
        eprintln!("Sawyer is waiting for approval. Press Ctrl+C to cancel.");
    }
    let secret = poll(&endpoints, &client, text(&device, "device_code")?, &device).await?;
    let subject = identity(&endpoints, &secret.access).await?;
    eligible(&endpoints, &secret.access).await?;
    Ok((secret, Registration { client, subject }))
}

async fn poll(
    endpoints: &Endpoints,
    client: &str,
    device_code: &str,
    device: &Value,
) -> Result<Secret> {
    let lifetime = positive_seconds(&device["expires_in"], 300).min(PENDING.as_secs());
    let mut interval = positive_seconds(&device["interval"], 5).max(1);
    let deadline = Instant::now() + Duration::from_secs(lifetime);
    loop {
        if Instant::now() >= deadline {
            return Err("Sign-in timed out. Start a new login.".into());
        }
        let (status, body) = form(
            &endpoints.token,
            &[
                ("grant_type", DEVICE_GRANT),
                ("client_id", client),
                ("device_code", device_code),
            ],
            endpoints.https_only,
        )
        .await?;
        if status.is_success() {
            return grant(&body, None);
        }
        match body.get("error").and_then(Value::as_str) {
            Some("authorization_pending") => {}
            Some("slow_down") => interval = interval.saturating_add(5),
            _ => return Err(oauth_error(status, &body)),
        }
        let remain = deadline.saturating_duration_since(Instant::now());
        tokio::time::sleep(Duration::from_secs(interval).min(remain)).await;
    }
}

async fn identity(endpoints: &Endpoints, access: &str) -> Result<String> {
    let response = http(endpoints.https_only)?
        .get(&endpoints.userinfo)
        .bearer_auth(access)
        .send()
        .await
        .map_err(|_| DENIED)?;
    let (status, body) = read_json(response).await?;
    if !status.is_success() {
        return Err(DENIED.into());
    }
    Ok(text(&body, "sub")?.into())
}

pub(super) fn proxy_headers(model: Option<&str>) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "x-xai-token-auth",
        reqwest::header::HeaderValue::from_static(TOKEN_AUTH),
    );
    headers.insert(
        "x-grok-client-version",
        reqwest::header::HeaderValue::from_str(sawyer_ai::identity::USER_AGENT)
            .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static("sawyer")),
    );
    if let Some(model) = model {
        if let Ok(value) = reqwest::header::HeaderValue::from_str(model) {
            headers.insert("x-grok-model-override", value);
        }
    }
    headers
}

async fn eligible(endpoints: &Endpoints, access: &str) -> Result<()> {
    let response = http(endpoints.https_only)?
        .get(format!("{}/v1/models", endpoints.proxy))
        .bearer_auth(access)
        .headers(proxy_headers(None))
        .send()
        .await
        .map_err(|_| "Provider unavailable. Check the network and try again.")?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    Err(match status.as_u16() {
        402 | 403 => INELIGIBLE.into(),
        401 => EXPIRED.into(),
        _ => "Provider request failed. Check your account or try again later.".into(),
    })
}

pub(super) async fn refresh(secret: &Secret, registration: &Registration) -> Result<Secret> {
    let endpoints = discover().await?;
    let (status, body) = form(
        &endpoints.token,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &registration.client),
            ("refresh_token", secret.refresh.as_deref().ok_or(EXPIRED)?),
        ],
        endpoints.https_only,
    )
    .await?;
    if !status.is_success() {
        return Err(oauth_error(status, &body));
    }
    grant(&body, Some(secret))
}

pub(super) async fn revoke(secret: &Secret, registration: &Registration) -> Result<()> {
    let endpoints = discover().await?;
    let (status, _) = form(
        &endpoints.revoke,
        &[
            ("token", secret.refresh.as_deref().ok_or(EXPIRED)?),
            ("token_type_hint", "refresh_token"),
            ("client_id", &registration.client),
        ],
        endpoints.https_only,
    )
    .await?;
    if status.is_success() {
        Ok(())
    } else {
        Err(EXPIRED.into())
    }
}

pub(super) fn map_models_error(status: u16) -> Option<&'static str> {
    match status {
        402 | 403 => Some(INELIGIBLE),
        _ => None,
    }
}

#[cfg(test)]
pub(super) fn set_test_endpoints(base: &str) {
    *TEST_ENDPOINTS.lock().unwrap() = Some(Endpoints {
        discovery: format!("{base}/discovery"),
        device: format!("{base}/device"),
        token: format!("{base}/token"),
        revoke: format!("{base}/revoke"),
        userinfo: format!("{base}/userinfo"),
        proxy: base.into(),
        https_only: false,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[test]
    fn client_id_and_grant_rotation_are_checked() {
        assert!(parse_client("short").is_err());
        assert!(parse_client("bad id value").is_err());
        assert_eq!(
            parse_client(" sawyer-test-client ").unwrap(),
            "sawyer-test-client"
        );
        let first = grant(
            &json!({"token_type":"bearer","expires_in":300,"refresh_token":"first","access_token":"a"}),
            None,
        )
        .unwrap();
        let rotated = grant(
            &json!({"token_type":"Bearer","expires_in":120,"refresh_token":"next","access_token":"b"}),
            Some(&first),
        )
        .unwrap();
        assert_eq!(rotated.refresh.as_deref(), Some("next"));
        let kept = grant(
            &json!({"token_type":"bearer","expires_in":120,"access_token":"c"}),
            Some(&rotated),
        )
        .unwrap();
        assert_eq!(kept.refresh.as_deref(), Some("next"));
        assert!(grant(
            &json!({"token_type":"bearer","expires_in":120,"access_token":"c"}),
            None
        )
        .is_err());
        assert!(trusted_oauth("http://auth.x.ai/oauth2/token").is_err());
        assert!(trusted_oauth("https://evil.example/oauth2/token").is_err());
        assert!(trusted_oauth("https://accounts.x.ai/oauth2/device").is_ok());
        assert_eq!(map_models_error(403), Some(INELIGIBLE));
    }

    async fn serve(listener: TcpListener, replies: Vec<(String, u16, Value)>) {
        for (path, status, body) in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]);
            assert!(request.contains(&path), "{request}");
            assert!(!request
                .to_ascii_lowercase()
                .contains("authorization: bearer first"));
            let payload = body.to_string();
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    }

    #[tokio::test]
    async fn refresh_stores_a_rotated_token_and_hides_secrets() {
        let _guard = TEST_LOCK.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        set_test_endpoints(&base);
        let server = tokio::spawn(serve(
            listener,
            vec![(
                "POST /token".into(),
                200,
                json!({"token_type":"bearer","expires_in":90,"refresh_token":"rotated","access_token":"fresh"}),
            )],
        ));
        let previous = Secret {
            access: "old".into(),
            refresh: Some("first".into()),
            expires: Some(1),
            scope: Some(SCOPE.into()),
        };
        let registration = Registration {
            client: "sawyer-test-client".into(),
            subject: "user".into(),
        };
        let next = refresh(&previous, &registration).await.unwrap();
        assert_eq!(next.access, "fresh");
        assert_eq!(next.refresh.as_deref(), Some("rotated"));
        server.await.unwrap();
        *TEST_ENDPOINTS.lock().unwrap() = None;
    }
}
