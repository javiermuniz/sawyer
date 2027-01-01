//! Browser authorization for explicitly selected, standalone accounts.
use super::{
    http, json_response,
    store::{random, Secret},
    Kind, Result,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use reqwest::Url;
use ring::{digest, signature};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

const ISSUER: &str = "https://auth.openai.com";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const RESOURCE: &str = "https://api.openai.com/v1";
const DIRECT: &str = "chatgpt.tokens.use.direct";
const DYNAMIC: &str = "dynamic_agent_client";
const DENIED: &str = "Sign-in failed or permission was denied. No account was changed.";
const INVALID: &str = "Invalid OpenAI identity or permission. Sign in again.";
const EXPIRED: &str =
    "ChatGPT session unavailable. Sign in again with `sawyer login chatgpt NAME`.";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Registration {
    pub client: String,
    pub subject: String,
}
pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Flow {
    Browser,
    Remote,
}

struct Attempt {
    state: String,
    nonce: String,
    verifier: String,
    redirect: String,
}
impl Attempt {
    fn new(port: u16) -> Result<Self> {
        Ok(Self {
            state: B64.encode(random::<32>()?),
            nonce: B64.encode(random::<32>()?),
            verifier: B64.encode(random::<32>()?),
            redirect: format!("http://127.0.0.1:{port}/auth/callback"),
        })
    }
    fn authorize(
        &self,
        kind: Kind,
        host: &str,
        saved: Option<&Registration>,
        flow: Flow,
    ) -> Result<Url> {
        let chat = kind == Kind::Chatgpt;
        let mut url = Url::parse(if chat {
            "https://auth.openai.com/api/accounts/authorize"
        } else {
            "https://openrouter.ai/auth"
        })
        .map_err(|_| DENIED)?;
        let challenge = B64.encode(digest::digest(&digest::SHA256, self.verifier.as_bytes()));
        let mut query = url.query_pairs_mut();
        if chat || flow == Flow::Browser {
            query.append_pair("state", &self.state);
        }
        query
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        if chat {
            query
                .append_pair("client_id", saved.map_or(DYNAMIC, |r| r.client.as_str()))
                .append_pair("ext_agent_host_id", host)
                .append_pair("nonce", &self.nonce)
                .append_pair("response_type", "code")
                .append_pair("resource", RESOURCE)
                .append_pair("redirect_uri", &self.redirect)
                .append_pair(
                    "scope",
                    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
                );
            if saved.is_none() {
                query.append_pair("agent_name_hint", "Sawyer");
            }
        } else {
            // Without a callback, OpenRouter shows a single-use code bound to the verifier.
            if flow == Flow::Browser {
                query.append_pair("callback_url", &self.redirect);
            }
            query.append_pair("key_label", "Sawyer");
        }
        drop(query);
        Ok(url)
    }
    fn parse(&self, request: &str) -> Result<HashMap<String, String>> {
        let mut lines = request.lines();
        let mut parts = lines.next().ok_or(DENIED)?.split_ascii_whitespace();
        if parts.next() != Some("GET") {
            return Err(DENIED.into());
        }
        let address = parts
            .next()
            .and_then(|x| x.strip_prefix("/auth/callback?"))
            .ok_or(DENIED)?;
        let expected = self
            .redirect
            .trim_start_matches("http://")
            .trim_end_matches("/auth/callback");
        let hosts = lines
            .take_while(|s| !s.is_empty())
            .filter_map(|s| s.split_once(':'))
            .filter(|(k, _)| k.eq_ignore_ascii_case("host"))
            .map(|(_, v)| v.trim())
            .collect::<Vec<_>>();
        if hosts != [expected] {
            return Err(DENIED.into());
        }
        self.callback(address)
    }

    fn callback(&self, address: &str) -> Result<HashMap<String, String>> {
        if address.is_empty()
            || address.len() > 16384
            || address.contains('#')
            || address.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(DENIED.into());
        }
        let url = Url::parse(&format!("{}?{address}", self.redirect)).map_err(|_| DENIED)?;
        let mut values = HashMap::new();
        for (key, value) in url.query_pairs() {
            if values
                .insert(key.into_owned(), value.into_owned())
                .is_some()
            {
                return Err(DENIED.into());
            }
        }
        if values.get("state") != Some(&self.state)
            || values.contains_key("error")
            || values.get("code").is_none_or(String::is_empty)
        {
            return Err(DENIED.into());
        }
        Ok(values)
    }
    fn remote_fields(&self, kind: Kind, input: &str) -> Result<HashMap<String, String>> {
        let input = input.trim();
        if input.is_empty() {
            return Err("Sign-in cancelled.".into());
        }
        match kind {
            Kind::Chatgpt => {
                // Never connect to a pasted URL. Only parse the exact redirect for this attempt.
                let query = input
                    .strip_prefix(&self.redirect)
                    .and_then(|s| s.strip_prefix('?'))
                    .ok_or(DENIED)?;
                self.callback(query)
            }
            Kind::Openrouter
                if input.len() <= 4096
                    && input.bytes().all(|b| b.is_ascii_graphic())
                    && !input.starts_with("sk-")
                    && !input.contains("://") =>
            {
                Ok(HashMap::from([("code".into(), input.to_owned())]))
            }
            _ => Err(DENIED.into()),
        }
    }

    fn remote_prompt(&self, kind: Kind, url: &Url) -> Result<HashMap<String, String>> {
        let prompt = match kind {
            Kind::Chatgpt => "After consent, the 127.0.0.1 page may not load. Copy the full address from your browser.\r\nPaste the callback URL (hidden): ",
            Kind::Openrouter => "Set a spending limit and expiry before approval. Do not paste an API key.\r\nPaste the one-time code (hidden): ",
            _ => return Err(DENIED.into()),
        };
        let input = super::remote::read(url, prompt)?;
        self.remote_fields(kind, &input)
    }

    async fn receive(&self, listener: TcpListener) -> Result<HashMap<String, String>> {
        loop {
            let (mut socket, _) = listener.accept().await.map_err(|_| DENIED)?;
            let mut data = Vec::new();
            let read = async {
                let mut buf = [0; 1024];
                while data.len() < 16384 {
                    let n = socket.read(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    data.extend_from_slice(&buf[..n]);
                    if data.windows(4).any(|x| x == b"\r\n\r\n") {
                        break;
                    }
                }
                Ok::<_, std::io::Error>(())
            };
            if !matches!(timeout(Duration::from_secs(3), read).await, Ok(Ok(()))) {
                continue;
            }
            let text = std::str::from_utf8(&data).unwrap_or_default();
            if !text.starts_with("GET /auth/callback?") {
                continue;
            }
            let result = self.parse(text);
            let _=socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nConnection: close\r\n\r\nReturn to the Sawyer terminal to check sign-in.").await;
            return result;
        }
    }
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| INVALID.into())
}
fn issued(saved: Option<&Registration>, returned: Option<&String>) -> Result<String> {
    let id = returned
        .or_else(|| saved.map(|s| &s.client))
        .ok_or(INVALID)?;
    if id == DYNAMIC || id.is_empty() || saved.is_some_and(|s| s.client != *id) {
        return Err(INVALID.into());
    }
    Ok(id.clone())
}
fn decode(value: &str) -> Result<Vec<u8>> {
    B64.decode(value).map_err(|_| INVALID.into())
}
fn check_claims(
    claims: &Value,
    client: &str,
    nonce: &str,
    previous: Option<&Registration>,
) -> Result<Registration> {
    let aud = &claims["aud"];
    let audience = aud == client
        || aud.as_array().is_some_and(|a| {
            a.iter().any(|v| v == client) && (a.len() == 1 || claims["azp"] == client)
        });
    if claims["iss"] != ISSUER
        || claims["nonce"] != nonce
        || !audience
        || claims.get("azp").is_some_and(|v| v != client)
        || claims["exp"].as_u64().is_none_or(|t| t <= now())
        || claims["nbf"].as_u64().is_some_and(|t| t > now())
    {
        return Err(INVALID.into());
    }
    let registration = Registration {
        client: client.into(),
        subject: text(claims, "sub")?.into(),
    };
    if previous.is_some_and(|r| r != &registration) {
        return Err(INVALID.into());
    }
    Ok(registration)
}
fn identity(
    jwt: &str,
    jwks: &Value,
    client: &str,
    nonce: &str,
    previous: Option<&Registration>,
) -> Result<Registration> {
    let (input, sig) = jwt.rsplit_once('.').ok_or(INVALID)?;
    let (header, claims) = input.split_once('.').ok_or(INVALID)?;
    let header: Value = serde_json::from_slice(&decode(header)?).map_err(|_| INVALID)?;
    if header["alg"] != "RS256" || header.get("crit").is_some() {
        return Err(INVALID.into());
    }
    let kid = text(&header, "kid")?;
    let key = jwks["keys"]
        .as_array()
        .and_then(|a| {
            a.iter().find(|k| {
                k["kid"] == kid
                    && k["kty"] == "RSA"
                    && k.get("use").is_none_or(|v| v == "sig")
                    && k.get("alg").is_none_or(|v| v == "RS256")
            })
        })
        .ok_or(INVALID)?;
    signature::RsaPublicKeyComponents {
        n: decode(text(key, "n")?)?,
        e: decode(text(key, "e")?)?,
    }
    .verify(
        &signature::RSA_PKCS1_2048_8192_SHA256,
        input.as_bytes(),
        &decode(sig)?,
    )
    .map_err(|_| INVALID)?;
    let claims = serde_json::from_slice(&decode(claims)?).map_err(|_| INVALID)?;
    check_claims(&claims, client, nonce, previous)
}
async fn discovery(name: &str) -> Result<Url> {
    let doc =
        json_response(http()?.get("https://auth.openai.com/.well-known/openid-configuration"))
            .await?;
    let url = Url::parse(text(&doc, name)?).map_err(|_| INVALID)?;
    if doc["issuer"] != ISSUER
        || url.origin().ascii_serialization() != ISSUER
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(INVALID.into());
    }
    Ok(url)
}
fn grant(data: &Value, previous: Option<&Secret>) -> Result<Secret> {
    let scope = data
        .get("scope")
        .map(|v| v.as_str().unwrap_or_default())
        .or_else(|| previous?.scope.as_deref())
        .ok_or(INVALID)?;
    if !scope.split_ascii_whitespace().any(|v| v == DIRECT)
        || !text(data, "token_type")?.eq_ignore_ascii_case("bearer")
    {
        return Err(INVALID.into());
    }
    let lifetime = data["expires_in"]
        .as_u64()
        .filter(|&s| s > 0)
        .ok_or(INVALID)?;
    let refresh = match data.get("refresh_token") {
        Some(_) => text(data, "refresh_token")?,
        None => previous.and_then(|s| s.refresh.as_deref()).ok_or(INVALID)?,
    };
    Ok(Secret {
        access: text(data, "access_token")?.into(),
        refresh: Some(refresh.into()),
        scope: Some(scope.into()),
        expires: Some(now().checked_add(lifetime).ok_or(INVALID)?),
    })
}
#[cfg(windows)]
pub(super) fn browser(url: &Url) -> std::io::Result<()> {
    use std::ptr::null;
    let wide: Vec<u16> = url.as_str().encode_utf16().chain([0]).collect();
    // SAFETY: The URL is a live, null-terminated UTF-16 string. Other arguments are optional.
    let result = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            null(),
            wide.as_ptr(),
            null(),
            null(),
            1,
        )
    };
    if result as isize <= 32 {
        return Err(std::io::Error::other("browser unavailable"));
    }
    Ok(())
}

#[cfg(not(windows))]
pub(super) fn browser(url: &Url) -> std::io::Result<()> {
    use std::process::Stdio;
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "/usr/bin/xdg-open"
    };
    let mut command = sawyer_tools::native_env::subprocess_command(opener, None);
    command.env_clear().env("PATH", "/usr/bin:/bin");
    for key in [
        "HOME",
        "LANG",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "XAUTHORITY",
        "XDG_CURRENT_DESKTOP",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let mut child = command
        .arg(url.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub(super) async fn login(
    kind: Kind,
    host: &str,
    saved: Option<&Registration>,
    flow: Flow,
) -> Result<(Secret, Option<Registration>)> {
    let (attempt, fields) = match flow {
        Flow::Browser => {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .map_err(|_| "Cannot open loopback callback.")?;
            let attempt = Attempt::new(listener.local_addr().map_err(|_| DENIED)?.port())?;
            let url = attempt.authorize(kind, host, saved, flow)?;
            eprintln!("Complete sign-in in your browser. Press Ctrl+C to cancel.");
            browser(&url).map_err(|_| {
                "Cannot open the system browser. Use --remote in a private terminal."
            })?;
            let fields = timeout(Duration::from_secs(180), attempt.receive(listener))
                .await
                .map_err(|_| "Sign-in timed out.")??;
            (attempt, fields)
        }
        Flow::Remote => {
            // The redirect is on the browser device. Do not listen on the remote host.
            let port = 49152 | u16::from_be_bytes(random::<2>()?);
            let attempt = Attempt::new(port)?;
            let url = attempt.authorize(kind, host, saved, flow)?;
            let fields = attempt.remote_prompt(kind, &url)?;
            (attempt, fields)
        }
    };
    let code = &fields["code"];
    if kind == Kind::Openrouter {
        let response = json_response(http()?.post("https://openrouter.ai/api/v1/auth/keys").json(
            &json!({"code":code,"code_verifier":attempt.verifier,"code_challenge_method":"S256"}),
        ))
        .await?;
        return Ok((Secret::key(text(&response, "key")?.into()), None));
    }
    let client = issued(saved, fields.get("client_id"))?;
    let response = json_response(http()?.post(TOKEN).form(&[
        ("grant_type", "authorization_code"),
        ("client_id", &client),
        ("code", code),
        ("code_verifier", &attempt.verifier),
        ("redirect_uri", &attempt.redirect),
        ("resource", RESOURCE),
    ]))
    .await?;
    let secret = grant(&response, None)?;
    let jwks = json_response(http()?.get(discovery("jwks_uri").await?)).await?;
    Ok((
        secret,
        Some(identity(
            text(&response, "id_token")?,
            &jwks,
            &client,
            &attempt.nonce,
            saved,
        )?),
    ))
}
impl Secret {
    pub fn key(access: String) -> Self {
        Self {
            access,
            refresh: None,
            expires: None,
            scope: None,
        }
    }
    pub async fn refresh(&self, registration: &Registration) -> Result<Self> {
        let response = json_response(http()?.post(TOKEN).form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &registration.client),
            ("refresh_token", self.refresh.as_deref().ok_or(EXPIRED)?),
            ("resource", RESOURCE),
        ]))
        .await
        .map_err(|_| EXPIRED)?;
        grant(&response, Some(self))
    }
    pub async fn revoke(&self, registration: &Registration) -> Result<()> {
        let endpoint = discovery("revocation_endpoint").await?;
        let http = http()?;
        for attempt in 0..2 {
            let result = http
                .post(endpoint.clone())
                .form(&[
                    ("token", self.refresh.as_deref().ok_or(EXPIRED)?),
                    ("token_type_hint", "refresh_token"),
                    ("client_id", &registration.client),
                ])
                .send()
                .await;
            match result {
                Ok(r) if r.status() == 200 => return Ok(()),
                Ok(r) if !r.status().is_server_error() => break,
                _ if attempt == 0 => tokio::time::sleep(Duration::from_millis(500)).await,
                _ => break,
            }
        }
        Err(EXPIRED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_is_bound_to_this_attempt_and_host() {
        let a = Attempt::new(3141).unwrap();
        let b = Attempt::new(3141).unwrap();
        let r = format!(
            "GET /auth/callback?state={}&code=test HTTP/1.1\r\nHost: 127.0.0.1:3141\r\n\r\n",
            a.state
        );
        assert!(a.parse(&r).is_ok());
        assert!(b.parse(&r).is_err());
        for wrong in [
            r.replace("3141", "3142"),
            r.replace("code=", "error=access_denied&code="),
            r.replace("code=", "code=x&code="),
        ] {
            assert!(a.parse(&wrong).is_err())
        }
        for kind in [Kind::Chatgpt, Kind::Openrouter] {
            let url = a.authorize(kind, "host", None, Flow::Browser).unwrap();
            assert!(!url.as_str().contains(&a.verifier));
            assert!(url.as_str().contains("code_challenge_method=S256"));
        }
        let saved = Registration {
            client: "registered".into(),
            subject: "user".into(),
        };
        assert!(issued(None, None).is_err());
        assert!(issued(Some(&saved), Some(&"other".into())).is_err());
        assert!(!a
            .authorize(Kind::Chatgpt, "host", Some(&saved), Flow::Browser)
            .unwrap()
            .as_str()
            .contains("agent_name_hint"));
    }
    #[test]
    fn remote_chatgpt_binds_the_whole_redirect_and_reuses_registration() {
        let a = Attempt::new(51000).unwrap();
        let saved = Registration {
            client: "existing".into(),
            subject: "fixture".into(),
        };
        let url = a
            .authorize(Kind::Chatgpt, "host", Some(&saved), Flow::Remote)
            .unwrap();
        let query = url.query_pairs().collect::<HashMap<_, _>>();
        assert_eq!(query["redirect_uri"], a.redirect);
        assert_eq!(query["client_id"], saved.client);
        assert_eq!(query["state"], a.state);
        assert_eq!(query["nonce"], a.nonce);
        assert!(!url.as_str().contains(&a.verifier));
        let valid = format!(
            "{}?state={}&code=abc%2Bdef&client_id=existing",
            a.redirect, a.state
        );
        let fields = a.remote_fields(Kind::Chatgpt, &valid).unwrap();
        assert_eq!(fields["code"], "abc+def");
        assert_eq!(
            issued(Some(&saved), fields.get("client_id")).unwrap(),
            "existing"
        );
        assert!(Attempt::new(51000)
            .unwrap()
            .remote_fields(Kind::Chatgpt, &valid)
            .is_err());
        for bad in [
            "abc".to_owned(),
            valid.replace("127.0.0.1", "localhost"),
            valid.replace(":51000/", ":51001/"),
            valid.replace("/auth/", "/"),
            valid.replace("state=", "state=bad"),
            format!("{valid}&code=other"),
            format!("{valid}#fragment"),
            format!("{valid}&error=denied"),
        ] {
            assert!(a.remote_fields(Kind::Chatgpt, &bad).is_err());
        }
    }

    #[test]
    fn remote_openrouter_requests_only_a_code_bound_to_pkce() {
        let a = Attempt::new(51000).unwrap();
        let url = a
            .authorize(Kind::Openrouter, "", None, Flow::Remote)
            .unwrap();
        let query = url.query_pairs().collect::<HashMap<_, _>>();
        assert!(!query.contains_key("callback_url") && !query.contains_key("state"));
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(
            query["code_challenge"],
            B64.encode(digest::digest(&digest::SHA256, a.verifier.as_bytes()))
        );
        assert!(!url.as_str().contains(&a.verifier));
        let local = a
            .authorize(Kind::Openrouter, "", None, Flow::Browser)
            .unwrap();
        assert!(local
            .query_pairs()
            .any(|(key, value)| key == "callback_url" && value == a.redirect));
        assert_eq!(
            a.remote_fields(Kind::Openrouter, " synthetic ").unwrap()["code"],
            "synthetic"
        );
        for bad in [
            "",
            "sk-example",
            "https://example.invalid/",
            "code with spaces",
            "one\ntwo",
            &"a".repeat(4097),
        ] {
            assert!(a.remote_fields(Kind::Openrouter, bad).is_err());
        }
    }

    #[test]
    fn signed_identity_requires_the_original_claims_and_issuer_key() {
        // This offline vector contains a disposable public key and a synthetic signature only.
        let modulus="2cchsL57bqEKV6Ayg5KxMHRuWeURnN3JxsarKAF_VtALmh7Bj2kCfSjsKTGvBBO_2HIvz6PgUuVIHLljcAmnOWEq0HR8-GWGRBl6EGfq_Uw_zkXZYuYxTMudJjIfRw5ff5ggObttxXnGK24WL_RmtysO2bxo_KGyXflJfzgIvX8FZlfmkLuYd3o-QFJ8QelBDn6c40YcwV6zXI49_3R626sXvXA3wkCFGdpzPVQqLJZam9DFLe-fhfXjkKVX-v0HZpkRtFjURvkPz08DcGIlVHeLSGb4iNk8vdWOsrmvmM5nIU2spka2JaRV1SIJl1H8Ugouxf_f3X26L6AioNdhzw";
        let sig="snSKHh2w8aPOMp2FYujglNre5DCxG3V5PKQo8co65JpTn-5fgPL8eMxsruQxZGcqs3x7Xr2Y5wvWB3oHZWt6i4MI2iUhN1bbXs0HGKc2bsUR-XU8r1zj9B3XiJT3NqTuUF0Yp-tvRxae5j-PGpJDJD-x5ti_uhcWqNv1kd10zkryEpvi7OEa_ee_SKtQWKCX9Lo53VQCyMaIfqW2zhabX9_ROBE6N7k2FpgEQKQJGzEeWWPvpKStH1NDXCvhGwcMaUjvHFTAMXXT1DR4YMYi3zn58kp7Z76SkP_eS7odi1Fq1a-qUO_B_Dt_eVm9zdPjTKZ9n9M07Zum1XwYqt_tlg";
        let keys = json!({"keys":[{"kty":"RSA","kid":"example","n":modulus,"e":"AQAB"}]});
        let header = B64.encode(r#"{"alg":"RS256","kid":"example"}"#);
        let claims = r#"{"iss":"https://auth.openai.com","aud":"demo","nonce":"state","sub":"test","exp":4102444800}"#;
        let token = |body: &str| format!("{header}.{}.{sig}", B64.encode(body));
        let valid = identity(&token(claims), &keys, "demo", "state", None).unwrap();
        assert_eq!(valid.subject, "test");
        assert!(identity(
            &token(&claims.replace("test", "other")),
            &keys,
            "demo",
            "state",
            None
        )
        .is_err());
        assert!(identity(&token(claims), &keys, "demo", "different", None).is_err());
    }
    #[test]
    fn scope_identity_expiry_and_rotation_are_checked() {
        let claims =
            json!({"iss":ISSUER,"exp":now()+500,"aud":"client","nonce":"n","sub":"subject"});
        let saved = check_claims(&claims, "client", "n", None).unwrap();
        for key in ["iss", "exp", "aud", "nonce", "sub"] {
            let mut c = claims.clone();
            c[key] = json!("different");
            assert!(check_claims(&c, "client", "n", Some(&saved)).is_err())
        }
        assert!(identity("e30.e30.e30", &json!({}), "client", "n", None).is_err());
        let mut reply = json!({"token_type":"bearer","expires_in":300,"refresh_token":"first","access_token":"a","scope":"openid"});
        assert!(grant(&reply, None).is_err());
        reply["scope"] = json!(DIRECT);
        let first = grant(&reply, None).unwrap();
        reply.as_object_mut().unwrap().remove("scope");
        reply["refresh_token"] = json!("next");
        assert_eq!(
            grant(&reply, Some(&first)).unwrap().refresh.as_deref(),
            Some("next")
        );
    }
}
