//! Standalone accounts are never a fallback from a host or a direct profile.
mod catalog;
mod oauth;
mod remote;
mod store;
use crate::provider_profile::DirectProfile;
use sawyer_ai::api;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{self, IsTerminal, Write},
    time::Duration,
};
use store::{Secret, Storage, Store};
use uuid::Uuid;

type Result<T> = std::result::Result<T, String>;
const USAGE:&str="Use `sawyer login [chatgpt|openrouter|openai|anthropic|local] [NAME] [--env|--browser]`, `sawyer login chatgpt|openrouter [NAME] --remote`, `sawyer logout [NAME]`, or `sawyer auth status|use NAME|model ID|doctor|forget NAME`.";
const CHANGED: &str =
    "Account changed or signed out. Restart Sawyer and check `sawyer auth status`.";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Chatgpt,
    Openrouter,
    Openai,
    Anthropic,
    Local,
}
impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Chatgpt => "chatgpt",
            Self::Openrouter => "openrouter",
            Self::Openai => "openai",
            Self::Anthropic => "anthropic",
            Self::Local => "local",
        }
    }
    fn parse(s: &str) -> Result<Self> {
        [
            Self::Chatgpt,
            Self::Openrouter,
            Self::Openai,
            Self::Anthropic,
            Self::Local,
        ]
        .into_iter()
        .find(|k| k.label() == s)
        .ok_or(USAGE.into())
    }
    fn env(self) -> Option<&'static str> {
        match self {
            Self::Openrouter => Some("OPENROUTER_API_KEY"),
            Self::Openai => Some("OPENAI_API_KEY"),
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            _ => None,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Account {
    name: String,
    id: Uuid,
    kind: Kind,
    storage: Storage,
    registration: Option<oauth::Registration>,
    custom: Option<Value>,
    preferred: Option<String>,
    #[serde(skip)]
    protocol: Option<String>,
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}
fn http() -> Result<reqwest::Client> {
    sawyer_ai::identity::client_builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| "Cannot create a secure provider client.".into())
}
async fn json_response(request: reqwest::RequestBuilder) -> Result<Value> {
    let mut response = request
        .send()
        .await
        .map_err(|_| "Provider unavailable. Check the network and try again.")?;
    if !response.status().is_success() {
        return Err(match response.status().as_u16() {
            401 | 403 => "Provider denied access. Check your account and permissions.",
            402 => "Insufficient provider credit. Check your balance.",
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
impl Account {
    fn new(name: &str, kind: Kind) -> Self {
        Self {
            name: name.into(),
            id: Uuid::new_v4(),
            kind,
            storage: store::storage(),
            registration: None,
            custom: None,
            preferred: None,
            protocol: None,
        }
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub async fn remember(&self, model: &str) -> Result<()> {
        let mut store = Store::lock().await?;
        let entry = store
            .data
            .entries
            .get_mut(&self.name)
            .filter(|a| a.id == self.id)
            .ok_or(CHANGED)?;
        entry.preferred = Some(model.to_owned());
        store.save()
    }
    fn validate(&self) -> Result<()> {
        if self.kind == Kind::Local {
            if self.storage != Storage::Anonymous || self.local_profile()?.key_env.is_some() {
                return Err(CHANGED.into());
            }
        } else if self.custom.is_some()
            || self.storage == Storage::Anonymous
            || (self.kind == Kind::Chatgpt) != self.registration.is_some()
            || (self.storage == Storage::Environment && self.kind.env().is_none())
        {
            return Err(CHANGED.into());
        }
        Ok(())
    }
    pub fn base(&self) -> &str {
        match self.kind {
            Kind::Chatgpt | Kind::Openai => "https://api.openai.com",
            Kind::Anthropic => "https://api.anthropic.com",
            Kind::Openrouter => "https://openrouter.ai/api",
            Kind::Local => self
                .custom
                .as_ref()
                .and_then(|v| v["baseUrl"].as_str())
                .unwrap_or_default(),
        }
    }
    pub fn key_env(&self) -> Option<&'static str> {
        if self.storage == Storage::Environment {
            self.kind.env()
        } else {
            None
        }
    }
    fn local_profile(&self) -> Result<DirectProfile> {
        DirectProfile::parse(
            self.custom.as_ref().ok_or(CHANGED)?,
            self.protocol.as_deref(),
        )
    }
    pub fn api(&self) -> &str {
        self.protocol.as_deref().unwrap_or_else(|| match self.kind {
            Kind::Chatgpt | Kind::Openai => api::OPENAI_RESPONSES,
            Kind::Openrouter => api::OPENAI_COMPLETIONS,
            Kind::Anthropic => api::ANTHROPIC_MESSAGES,
            Kind::Local => self
                .custom
                .as_ref()
                .and_then(|v| v["api"].as_str())
                .unwrap_or_default(),
        })
    }
    pub fn select(mut self, protocol: Option<&str>) -> Result<Self> {
        if let Some(p) = protocol {
            if p != self.api()
                && self.kind != Kind::Local
                && !(self.kind == Kind::Openai && p == api::OPENAI_COMPLETIONS)
            {
                return Err("The selected account does not support this --api protocol.".into());
            }
            self.protocol = Some(p.into());
        }
        self.validate()?;
        Ok(self)
    }
    async fn credential(&self) -> Result<String> {
        let store = Store::lock().await?;
        if store
            .data
            .entries
            .get(&self.name)
            .is_none_or(|a| a.id != self.id || a.storage != self.storage || a.kind != self.kind)
        {
            return Err(CHANGED.into());
        }
        match self.storage {
            Storage::Anonymous => Ok(String::new()),
            Storage::SignedOut => Err(CHANGED.into()),
            Storage::Environment => {
                let name = self.key_env().ok_or(CHANGED)?;
                std::env::var(name)
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| format!("Set {name} for this provider and retry."))
            }
            _ => {
                let mut secret = store.read(self)?;
                if let Some(r) = &self.registration {
                    if secret.expires.is_none_or(|s| s <= oauth::now() + 60) {
                        secret = secret.refresh(r).await?;
                        store.write(self, &secret)?;
                    }
                }
                Ok(secret.access)
            }
        }
    }
}

pub(crate) fn managed() -> bool {
    [
        "SAWYER_MODEL_CATALOG_URL",
        "SAWYER_MCP_TOKEN_ENV",
        "SAWYER_LAUNCH_TOOLS",
        "SAWYER_CONTEXT_URL",
        "SAWYER_SURFACE_MCP_URL",
        "SAWYER_CONNECTOR_MCP_URL",
        "SAWYER_MESSAGE_INGRESS_URL",
        "SAWYER_MESSAGE_ACK_URL",
        "SAWYER_ASK_EVENTS_URL",
        "SAWYER_STATE_OSC",
        "SAWYER_FLEET_OSC",
        "SAWYER_CANVAS_OSC",
        "SAWYER_ASK_OSC",
    ]
    .iter()
    .any(|s| std::env::var_os(s).is_some_and(|v| !v.is_empty()))
}
pub(crate) fn active() -> Result<Option<Account>> {
    if managed() {
        Ok(None)
    } else {
        store::active()
    }
}
pub(crate) fn terminal() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal() && io::stdout().is_terminal()
}
fn prompt(label: &str) -> Result<String> {
    eprint!("{label} ");
    io::stderr().flush().map_err(|_| "Terminal unavailable.")?;
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|_| "Input cancelled.")?;
    if line.trim().is_empty() {
        return Err("Setup cancelled.".into());
    }
    Ok(line.trim().into())
}
fn local() -> Result<Value> {
    let base = prompt("HTTP or HTTPS endpoint (without credentials):")?;
    let url = reqwest::Url::parse(&base).map_err(|_| "Invalid endpoint.")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Credentials and query strings are not allowed in endpoints.".into());
    }
    let protocol =
        prompt("Protocol (openai-completions, openai-responses or anthropic-messages):")?;
    let model = prompt("Model ID:")?;
    let context = prompt("Context window in tokens:")?
        .parse::<u64>()
        .map_err(|_| "Invalid context window.")?;
    let max = prompt("Maximum output tokens:")?
        .parse::<u64>()
        .map_err(|_| "Invalid output limit.")?;
    Ok(json!({"api":protocol,"baseUrl":base,"model":model,"contextWindow":context,"maxTokens":max}))
}
async fn login(args: &[&str]) -> Result<()> {
    let (args, flag) = match args.split_last() {
        Some((f @ (&"--env" | &"--browser" | &"--remote"), rest)) => (rest, *f),
        _ => (args, ""),
    };
    if args.is_empty() && flag == "--remote" {
        return Err(USAGE.into());
    }
    if args.is_empty() && !terminal() {
        return Err(
            "Sign-in requires a terminal. Specify a provider with --env for headless use.".into(),
        );
    }
    let kind = match args {
        [] => {
            eprintln!("Sawyer runs tools with your user permissions. Only work in trusted directories.\n1  Continue with ChatGPT (local open-source preview)\n2  OpenRouter API key\n3  OpenAI API key\n4  Anthropic API key\n5  Custom endpoint without authentication\nPress Enter to cancel.");
            match prompt("Choose 1–5:")?.as_str() {
                "1" => Kind::Chatgpt,
                "2" => Kind::Openrouter,
                "3" => Kind::Openai,
                "4" => Kind::Anthropic,
                "5" => Kind::Local,
                _ => return Err(USAGE.into()),
            }
        }
        [k] | [k, _] => Kind::parse(k)?,
        _ => return Err(USAGE.into()),
    };
    let name = args.get(1).copied().unwrap_or(kind.label());
    if !valid_name(name)
        || (flag == "--env" && kind.env().is_none())
        || (flag == "--browser" && kind != Kind::Openrouter)
        || (flag == "--remote" && !matches!(kind, Kind::Chatgpt | Kind::Openrouter))
    {
        return Err(USAGE.into());
    }
    if flag != "--env" && !terminal() {
        return Err(
            "Sign-in requires a terminal. Use `sawyer login openrouter --env` for headless use."
                .into(),
        );
    }
    let mut store = Store::lock().await?;
    let old = store.data.entries.get(name).cloned();
    if old.as_ref().is_some_and(|a| a.kind != kind) {
        return Err("Account name already belongs to another provider. Use another name.".into());
    }
    let mut a = Account::new(name, kind);
    a.preferred = old.as_ref().and_then(|a| a.preferred.clone());
    let host = if kind == Kind::Chatgpt {
        store.host()?
    } else {
        String::new()
    };
    drop(store);
    let secret = if flag == "--env" {
        a.storage = Storage::Environment;
        let var = kind.env().ok_or(USAGE)?;
        if !std::env::var(var).is_ok_and(|s| !s.trim().is_empty()) {
            return Err(format!("Set {var} before login."));
        }
        None
    } else if kind == Kind::Local {
        a.storage = Storage::Anonymous;
        a.custom = Some(local()?);
        None
    } else if kind == Kind::Chatgpt || matches!(flag, "--browser" | "--remote") {
        if kind == Kind::Chatgpt {
            eprintln!("Continue with ChatGPT\nSawyer will use your ChatGPT plan. Local, personal open-source use only. Not for hosted or commercial distribution.");
            if prompt("Type yes to continue:")? != "yes" {
                return Err("Setup cancelled.".into());
            }
        }
        let (secret, registration) = oauth::login(
            kind,
            &host,
            old.as_ref().and_then(|a| a.registration.as_ref()),
            if flag == "--remote" {
                oauth::Flow::Remote
            } else {
                oauth::Flow::Browser
            },
        )
        .await?;
        a.registration = registration;
        Some(secret)
    } else {
        let key =
            rpassword::prompt_password("API key (hidden): ").map_err(|_| "Key input failed.")?;
        if key.trim().is_empty() || key.contains(char::is_whitespace) {
            return Err("Invalid API key.".into());
        }
        Some(Secret::key(key))
    };
    a.validate()?;
    let mut store = Store::lock().await?;
    if store.data.entries.get(name).map(|a| a.id) != old.as_ref().map(|a| a.id) {
        return Err(CHANGED.into());
    }
    if let Some(secret) = secret {
        store.write(&a, &secret)?;
    }
    store.data.entries.insert(name.into(), a.clone());
    store.data.active = Some(name.into());
    if let Err(e) = store.save() {
        let _ = store.remove(&a);
        return Err(e);
    }
    if let Some(old) = old {
        store.remove(&old)?;
    }
    eprintln!("Selected {name}. Run `sawyer --list-models` or `sawyer auth doctor`. A custom providerProfile still takes precedence.");
    Ok(())
}
async fn logout(name: Option<&str>, forget: bool) -> Result<()> {
    let mut store = Store::lock().await?;
    let name = name
        .or(store.data.active.as_deref())
        .ok_or("No active account.")?
        .to_owned();
    let a = store.data.entries.remove(&name).ok_or("Unknown account.")?;
    let mut revoked = true;
    if let Some(reg) = &a.registration {
        if a.storage != Storage::SignedOut {
            revoked = match store.read(&a) {
                Ok(s) => s.revoke(reg).await.is_ok(),
                Err(_) => false,
            };
        }
        if !forget {
            let mut saved = a.clone();
            saved.storage = Storage::SignedOut;
            store.data.entries.insert(name.clone(), saved);
        }
    }
    if store.data.active.as_ref() == Some(&name) {
        store.data.active = None;
    }
    store.save()?;
    store.remove(&a)?;
    if !revoked {
        return Err("Signed out locally. Remote revocation is unconfirmed. Remove access in ChatGPT settings.".into());
    }
    eprintln!("Signed out locally. Revoke API keys at the provider and unset any environment key.");
    Ok(())
}

pub(crate) async fn command(args: &[&str]) -> Result<()> {
    if managed() {
        return Err("Manage provider accounts outside the host session.".into());
    }
    match args {
        ["login", rest @ ..] => login(rest).await,
        ["logout"] => logout(None, false).await,
        ["logout", name] => logout(Some(name), false).await,
        ["auth", "forget", name] => logout(Some(name), true).await,
        ["auth", "status"] => {
            let data = store::accounts()?;
            if data.entries.is_empty() {
                eprintln!("No standalone accounts. Run `sawyer login`.");
            }
            for (name, a) in data.entries {
                if data.active.as_ref() == Some(&name) && a.kind == Kind::Chatgpt {
                    eprintln!(
                        "Using ChatGPT plan · Manage usage: https://chatgpt.com/settings/usage"
                    );
                }
                let status = match a.storage {
                    Storage::SignedOut => "signed out",
                    Storage::Environment => "environment",
                    Storage::Anonymous => "no key",
                    Storage::File => "private file",
                    Storage::Keyring => "system keyring",
                };
                eprintln!(
                    "{} {name} · {} · {status} · {}",
                    if data.active.as_ref() == Some(&name) {
                        "*"
                    } else {
                        " "
                    },
                    a.kind.label(),
                    a.preferred.as_deref().unwrap_or("provider default")
                );
            }
            Ok(())
        }
        ["auth", "use", name] => {
            let mut store = Store::lock().await?;
            let a = store.data.entries.get(*name).ok_or("Unknown account.")?;
            if a.storage == Storage::SignedOut {
                return Err(CHANGED.into());
            }
            store.data.active = Some((*name).into());
            store.save()
        }
        ["auth", "model", model] => {
            let mut a = active()?.ok_or("No active account.")?;
            a.preferred = None;
            if *model != "--clear" && !a.models().await?.iter().any(|m| m.id == *model) {
                return Err("Unknown model. Use `sawyer --list-models`.".into());
            }
            let mut store = Store::lock().await?;
            let record = store
                .data
                .entries
                .get_mut(&a.name)
                .filter(|r| r.id == a.id)
                .ok_or(CHANGED)?;
            record.preferred = (*model != "--clear").then(|| (*model).into());
            store.save()
        }
        ["auth", "doctor"] => {
            let a = active()?.ok_or("No active account. Run `sawyer login`.")?;
            let n = a.models().await?.len();
            eprintln!(
                "{}: {n} model(s), protocol {}. No inference request sent.",
                a.name,
                a.api()
            );
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}
