//! The connection owns routing. Each session owns its provider registry and runtime in a worker.
use crate::{
    args::Opts,
    config::{paths, settings::SettingsManager},
    mcp_config::McpServer,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::mpsc,
};

pub(super) const HOST: &str = "dev.sawyer/host";
pub(super) fn host_method(method: &str) -> Option<&str> {
    match method.strip_prefix("_dev.sawyer/")? {
        name @ ("steer_current"
        | "follow_up"
        | "set_auto_compaction"
        | "regenerate"
        | "clear_context") => Some(name),
        _ => None,
    }
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Setup {
    pub id: Value,
    pub session: String,
    pub method: String,
    pub params: Value,
    pub capabilities: Value,
    pub path: Option<PathBuf>,
}
impl Setup {
    pub(crate) fn configure(&self, opts: &mut Opts) -> Result<(), String> {
        opts.cwd = Some(field(&self.params, "cwd")?.into());
        if opts.sandbox && opts.session_dir.is_none() {
            opts.session_dir = Some(paths::sessions_root().to_string_lossy().into_owned());
        }
        opts.session = self.path.as_ref().map(|p| p.to_string_lossy().into_owned());
        // A generated ACP ID routes messages. Only an explicit resume overrides --no-session.
        let exact = opts.resume_id.as_ref() == Some(&self.session);
        opts.resume_id =
            (opts.session.is_none() && (!opts.no_session || exact)).then(|| self.session.clone());
        for root in roots(opts, &self.params)? {
            opts.append_system_prompt.push(format!(
                "Additional workspace directory: {}",
                root.display()
            ));
        }
        if let Some(prompt) = self.params.get("systemPrompt").filter(|v| !v.is_null()) {
            if prompt["mode"] != "append" {
                return Err("unsupported system prompt mode".into());
            }
            let blocks = prompt["content"]
                .as_array()
                .filter(|b| !b.is_empty())
                .ok_or("expected system prompt text")?;
            for block in blocks {
                if block["type"] != "text" {
                    return Err("expected system prompt text".into());
                }
                opts.append_system_prompt.push(field(block, "text")?.into());
            }
        }
        if self.method == "session/fork" {
            let source = self.path.as_ref().ok_or("missing fork source")?;
            let cwd = Path::new(field(&self.params, "cwd")?);
            let profile = sawyer_runtime_session::runtime_profile::SawyerProfile::new(
                String::new(),
                Default::default(),
            );
            let view = sawyer_runtime_session::read_only::read_canonical(
                source,
                field(&self.params, "sessionId")?,
                &profile,
            )
            .map_err(|e| e.to_string())?;
            let store = sawyer_runtime_session::owned::SessionService::for_transfer(
                root(opts, cwd),
                sawyer_runtime_session::location::cwd_segment(cwd).into(),
            );
            store
                .fork(
                    &view,
                    &self.session,
                    &uuid::Uuid::new_v4().to_string(),
                    "sawyer:acp",
                )
                .map_err(|e| e.to_string())?;
            opts.session = None;
            opts.resume_id = Some(self.session.clone());
        }
        Ok(())
    }
    pub(crate) fn servers(&self) -> Result<Vec<McpServer>, String> {
        self.params["mcpServers"]
            .as_array()
            .ok_or("expected mcpServers array")?
            .iter()
            .filter(|s| s["type"] == "http")
            .map(|s| {
                let url = field(s, "url")?;
                let address = reqwest::Url::parse(url).map_err(|_| "invalid MCP URL")?;
                if !matches!(address.scheme(), "http" | "https") {
                    return Err("invalid MCP scheme".into());
                }
                let mut headers = sawyer_runtime_mcp::HeaderMap::new();
                if let Some(items) = s["headers"].as_array() {
                    for h in items {
                        let key =
                            reqwest::header::HeaderName::from_bytes(field(h, "name")?.as_bytes())
                                .map_err(|_| "invalid MCP header name")?;
                        let mut value = reqwest::header::HeaderValue::from_str(field(h, "value")?)
                            .map_err(|_| "invalid MCP header value")?;
                        value.set_sensitive(true);
                        headers.insert(key, value);
                    }
                }
                Ok(McpServer {
                    name: field(s, "name")?.into(),
                    url: url.into(),
                    headers,
                    call_seconds: crate::mcp_config::DEFAULT_CALL_SECONDS,
                    source: crate::mcp_config::Source::Acp,
                })
            })
            .collect()
    }
}
fn roots(opts: &Opts, p: &Value) -> Result<Vec<PathBuf>, String> {
    let mut dirs = opts.add_dirs.iter().map(String::as_str).collect::<Vec<_>>();
    if let Some(extra) = p.get("additionalDirectories") {
        for v in extra.as_array().ok_or("invalid additionalDirectories")? {
            dirs.push(v.as_str().ok_or("invalid workspace path")?);
        }
    }
    dirs.into_iter().map(directory).collect()
}
fn directory(s: &str) -> Result<PathBuf, String> {
    let p = Path::new(s);
    if !p.is_absolute() || !p.is_dir() {
        return Err("expected an absolute directory path".into());
    }
    p.canonicalize().map_err(|e| e.to_string())
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str, String> {
    v[k].as_str().ok_or_else(|| format!("missing string: {k}"))
}
fn root(opts: &Opts, cwd: &Path) -> PathBuf {
    opts.session_dir
        .as_ref()
        .map(PathBuf::from)
        .or_else(|| {
            // A project setting must not grant a writable mount outside the workspace.
            if opts.sandbox {
                return None;
            }
            SettingsManager::load(cwd)
                .settings()
                .session_dir
                .as_ref()
                .map(PathBuf::from)
        })
        .unwrap_or_else(paths::sessions_root)
}
fn listing(
    opts: &Opts,
    cwd: Option<&Path>,
    selected: Option<&str>,
) -> Result<Vec<sawyer_runtime_session::discovery::Row>, String> {
    let here = std::env::current_dir().map_err(|e| e.to_string())?;
    let root = root(opts, cwd.unwrap_or(&here));
    let folders = if let Some(cwd) = cwd {
        vec![PathBuf::from(
            sawyer_runtime_session::location::cwd_segment(cwd),
        )]
    } else if root.exists() {
        std::fs::read_dir(&root)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| PathBuf::from(e.file_name()))
            .collect()
    } else {
        Vec::new()
    };
    let limits = sawyer_agent::native_configuration::NativeRunSettings::new(100, 3)
        .map_err(|e| e.to_string())?;
    let profile =
        sawyer_runtime_session::runtime_profile::SawyerProfile::new(String::new(), limits.limits());
    let mut rows = Vec::new();
    for folder in folders {
        let list = sawyer_runtime_session::discovery::list(&root, &folder, &profile)
            .map_err(|e| e.to_string())?;
        if let Some(id) = selected {
            if let Some(e) = list
                .errors
                .iter()
                .find(|e| e.identity.as_deref() == Some(id))
            {
                return Err(format!("invalid session image {id}: {}", e.problem));
            }
        }
        rows.extend(list.rows);
    }
    Ok(rows)
}
#[cfg(all(test, unix))]
#[path = "workers_trace.rs"]
mod platform_workers_trace;

struct Worker {
    instance: uuid::Uuid,
    child: Child,
    input: Option<mpsc::Sender<Value>>,
    pending: Vec<Value>,
    close: Vec<Value>,
}
/// Worker tickets are fresh across the connection. A client reply has no session field.
#[derive(Default)]
pub(super) struct CallbackRoutes(HashMap<String, String>);

impl CallbackRoutes {
    pub(super) fn publish(&mut self, owner: &str, frame: &Value) {
        if let Some(id) = frame["id"].as_str() {
            self.0.insert(id.to_owned(), owner.to_owned());
        }
    }
    pub(super) fn take(&mut self, reply: &Value) -> Option<String> {
        self.0.remove(reply["id"].as_str()?)
    }
    pub(super) fn retire(&mut self, owner: &str) {
        self.0.retain(|_, session| session != owner);
    }
}
struct Connection {
    opts: Box<Opts>,
    caps: Option<Value>,
    signed_out: bool,
    workers: HashMap<String, Worker>,
    requests: CallbackRoutes,
    tx: mpsc::Sender<(String, uuid::Uuid, Option<Value>)>,
}
pub(super) fn result(id: &Value, value: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":value})
}
pub(super) fn error(id: &Value, code: i32, msg: impl AsRef<str>) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg.as_ref()}})
}
async fn line(out: &mut (impl tokio::io::AsyncWrite + Unpin), v: &Value) -> io::Result<()> {
    let mut b = serde_json::to_vec(v)?;
    b.push(b'\n');
    out.write_all(&b).await?;
    out.flush().await
}
fn auth_missing(opts: &Opts, cwd: &Path) -> bool {
    if !opts.direct_provider
        && (opts.model_catalog_url.is_some()
            || std::env::var("SAWYER_MODEL_CATALOG_URL").is_ok_and(|s| !s.is_empty()))
    {
        return false;
    }
    let manager = SettingsManager::load(cwd);
    if !opts.direct_provider && manager.provider_profile.is_none() {
        return !matches!(crate::accounts::active(), Ok(Some(account)) if account.key_env().is_none_or(|name| std::env::var(name).is_ok_and(|value| !value.is_empty())));
    }
    manager.provider_profile.as_ref().is_none_or(|p| {
        p["apiKeyEnv"]
            .as_str()
            .is_some_and(|k| std::env::var(k).map_or(true, |s| s.is_empty()))
    })
}
impl Connection {
    async fn open(&mut self, v: &Value, method: &str) -> Result<(), String> {
        let p = &v["params"];
        // The store keys sessions by the editor's path. Only mounts need its resolved path.
        let workspace = field(p, "cwd")?;
        let cwd = directory(workspace)?;
        let session = if method == "session/fork" {
            uuid::Uuid::now_v7().to_string()
        } else if method == "session/new" {
            self.opts
                .resume_id
                .clone()
                .unwrap_or_else(|| uuid::Uuid::now_v7().to_string())
        } else {
            field(p, "sessionId")?.into()
        };
        if self.workers.contains_key(&session) {
            return Err("session already open".into());
        }
        let path = if method == "session/new" {
            None
        } else {
            let source = field(p, "sessionId")?;
            Some(
                listing(&self.opts, Some(Path::new(workspace)), Some(source))?
                    .into_iter()
                    .find(|r| r.selection.identity == source)
                    .ok_or("session not found")?
                    .selection
                    .path,
            )
        };
        let setup = Setup {
            id: v["id"].clone(),
            session: session.clone(),
            params: p.clone(),
            capabilities: self.caps.clone().unwrap_or_default(),
            method: method.into(),
            path,
        };
        super::stdio_mcp::check(p, &self.opts)?;
        setup.servers()?;
        let dirs = roots(&self.opts, p)?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut command = if self.opts.sandbox {
            if !cfg!(target_os = "linux") {
                return Err("sandbox requires bubblewrap on Linux".into());
            }
            let store = root(&self.opts, &cwd);
            std::fs::create_dir_all(&store).map_err(|e| e.to_string())?;
            let store = store.canonicalize().map_err(|e| e.to_string())?;
            // The worker owns provider requests. It needs the provider credential, unlike a tool process.
            let mut c = Command::from(sawyer_tools::native_env::subprocess_command("bwrap", None));
            c.args([
                "--die-with-parent",
                "--unshare-pid",
                "--unshare-ipc",
                "--unshare-uts",
                "--new-session",
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp",
            ]);
            // Rebind the executable if it lives in the private temporary directory.
            c.arg("--ro-bind").arg(&exe).arg(&exe);
            for dir in [&cwd, &store].into_iter().chain(dirs.iter()) {
                c.arg("--bind").arg(dir).arg(dir);
            }
            c.arg("--").arg(&exe);
            c
        } else {
            Command::from(sawyer_tools::native_env::subprocess_command(exe, None))
        };
        let mut child = command
            .arg("--internal-acp-worker")
            .args(std::env::args_os().skip(1))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut input = child.stdin.take().ok_or("missing worker stdin")?;
        line(&mut input, &json!(setup))
            .await
            .map_err(|e| e.to_string())?;
        let mut lines = BufReader::new(child.stdout.take().ok_or("missing worker stdout")?).lines();
        let (sender, mut queue) = mpsc::channel::<Value>(64);
        let tx = self.tx.clone();
        let key = session.clone();
        let instance = uuid::Uuid::new_v4();
        tokio::spawn(async move {
            if lines.next_line().await.ok().flatten().as_deref() != Some("ready") {
                let _ = tx.send((key, instance, None)).await;
                return;
            }
            // Startup can contact a slow provider or MCP server. Other sessions must remain cancellable.
            tokio::spawn(async move {
                while let Some(v) = queue.recv().await {
                    if line(&mut input, &v).await.is_err() {
                        break;
                    }
                }
            });
            while let Ok(Some(s)) = lines.next_line().await {
                let Ok(value) = serde_json::from_str(&s) else {
                    break;
                };
                if tx.send((key.clone(), instance, Some(value))).await.is_err() {
                    return;
                }
            }
            let _ = tx.send((key, instance, None)).await;
        });
        if method == "session/new" {
            self.opts.resume_id.take();
        }
        self.attach(session, instance, child, sender, &v["id"]);
        Ok(())
    }
    fn attach(
        &mut self,
        session: String,
        instance: uuid::Uuid,
        child: Child,
        sender: mpsc::Sender<Value>,
        id: &Value,
    ) {
        self.workers.insert(
            session,
            Worker {
                instance,
                child,
                input: Some(sender),
                pending: vec![id.clone()],
                close: Vec::new(),
            },
        );
    }
    async fn dispatch(&mut self, v: Value) -> Option<Value> {
        let id = &v["id"];
        let p = &v["params"];
        if v["jsonrpc"] != "2.0"
            || (!id.is_null() && !id.is_string() && !id.is_i64() && !id.is_u64())
        {
            return Some(error(&Value::Null, -32600, "Invalid Request"));
        }
        let Some(method) = v["method"].as_str() else {
            if v.get("method").is_some() || (v.get("result").is_none() && v.get("error").is_none())
            {
                return Some(error(id, -32600, "Invalid Request"));
            }
            if let Some(key) = self.requests.take(&v) {
                if let Some(input) = self.workers.get_mut(&key).and_then(|w| w.input.as_mut()) {
                    let _ = input.send(v).await;
                }
            }
            return None;
        };
        if id.is_null() && method != "session/cancel" {
            return None;
        }
        if method == "initialize" && self.caps.is_none() {
            if !p["protocolVersion"].is_u64()
                || p.get("clientCapabilities")
                    .is_some_and(|caps| !caps.is_object())
            {
                return Some(error(id, -32602, "missing protocolVersion"));
            }
            self.caps = Some(p["clientCapabilities"].clone());
            let meta = json!({HOST:1});
            let mut methods = vec![
                json!({"id":"provider","name":"Use configured provider","description":"Configure providerProfile and its key environment variable, or supply a model catalog URL."}),
            ];
            if p.pointer("/clientCapabilities/auth/terminal") == Some(&Value::Bool(true))
                && (self.opts.direct_provider
                    || (self.opts.model_catalog_url.is_none()
                        && std::env::var_os("SAWYER_MODEL_CATALOG_URL").is_none()))
            {
                methods.push(json!({"id":"terminal-provider","type":"terminal","name":"Set up provider in terminal","args":["--login"]}));
            }
            let mut sessions = json!({"close":{},"additionalDirectories":{},"systemPrompt":{}});
            if !self.opts.no_session {
                for name in ["list", "resume", "fork"] {
                    sessions[name] = json!({});
                }
            }
            return Some(result(
                id,
                json!({"protocolVersion":1,"agentInfo":{"name":"sawyer","version":env!("CARGO_PKG_VERSION")},"agentCapabilities":{"auth":{"logout":{}},"loadSession":!self.opts.no_session,"promptCapabilities":{"image":true,"embeddedContext":true},"mcpCapabilities":{"http":true},"sessionCapabilities":sessions,"_meta":meta},"authMethods":methods}),
            ));
        }
        if self.caps.is_none() {
            return (!id.is_null()).then(|| error(id, -32600, "initialize first"));
        }
        let cwd = p["cwd"].as_str().map(Path::new);
        let here = std::env::current_dir().unwrap_or_default();
        if self.opts.no_session
            && matches!(
                method,
                "session/list" | "session/load" | "session/resume" | "session/fork"
            )
        {
            return Some(error(id, -32601, "Session persistence is disabled"));
        }
        if matches!(
            method,
            "session/new"
                | "session/list"
                | "session/load"
                | "session/resume"
                | "session/fork"
                | "authenticate"
        ) && ((self.signed_out && method != "authenticate")
            || auth_missing(&self.opts, cwd.unwrap_or(&here)))
        {
            return Some(error(id, -32000, "Authentication required"));
        }
        match method {
            "logout" => {
                self.signed_out = true;
                Some(result(id, json!({})))
            }
            "authenticate" if p["methodId"] == "provider" => {
                self.signed_out = false;
                Some(result(id, json!({})))
            }
            "authenticate" => Some(error(id, -32602, "unknown authentication method")),
            "session/list" => Some(match listing(&self.opts, cwd, None) {
                Ok(rows) => result(
                    id,
                    json!({"sessions":rows.into_iter().map(|r|json!({"sessionId":r.selection.identity,"cwd":r.display.cwd.value,"title":r.label})).collect::<Vec<_>>() }),
                ),
                Err(e) => error(id, -32603, e),
            }),
            "session/new" | "session/load" | "session/resume" | "session/fork" => self
                .open(&v, method)
                .await
                .err()
                .map(|e| error(id, -32602, e)),
            "session/close" => {
                if !p["sessionId"].is_string() {
                    return Some(error(id, -32602, "missing sessionId"));
                }
                if let Some(w) = p["sessionId"]
                    .as_str()
                    .and_then(|s| self.workers.get_mut(s))
                {
                    self.requests
                        .retire(p["sessionId"].as_str().unwrap_or_default());
                    drop(w.input.take());
                    w.close.push(id.clone());
                } else {
                    return Some(result(id, json!({})));
                }
                None
            }
            _ => {
                let host = self
                    .caps
                    .as_ref()
                    .is_some_and(|caps| caps["_meta"][HOST] == 1);
                let standard = matches!(
                    method,
                    "session/prompt"
                        | "session/cancel"
                        | "session/set_mode"
                        | "session/set_config_option"
                );
                if !(standard || host && host_method(method).is_some()) {
                    return Some(error(id, -32601, "Method not found"));
                }
                let Some(w) = p["sessionId"]
                    .as_str()
                    .and_then(|s| self.workers.get_mut(s))
                else {
                    return (!id.is_null()).then(|| error(id, -32002, "unknown session"));
                };
                let Some(input) = &mut w.input else {
                    return (!id.is_null()).then(|| error(id, -32002, "session is closing"));
                };
                if method == "session/cancel" && id.is_null() {
                    let _ = input.send(v).await;
                    return None;
                }
                if let Err(e) = input.try_send(v.clone()) {
                    return (!id.is_null()).then(|| error(id, -32603, e.to_string()));
                }
                if !id.is_null() {
                    w.pending.push(id.clone());
                }
                None
            }
        }
    }
}
impl Connection {
    async fn worker_output(
        &mut self,
        key: String,
        instance: uuid::Uuid,
        msg: Option<Value>,
        out: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> io::Result<()> {
        let Some(w) = self
            .workers
            .get_mut(&key)
            .filter(|w| w.instance == instance)
        else {
            return Ok(());
        };
        if let Some(v) = msg {
            if let Some(id) = v.get("id") {
                if v.get("method").is_some() {
                    if w.input.is_none() {
                        return Ok(());
                    }
                    self.requests.publish(&key, &v);
                } else if let Some(i) = w.pending.iter().position(|pending| pending == id) {
                    w.pending.remove(i);
                } else {
                    return Ok(());
                }
            }
            return line(out, &v).await;
        }
        if let Some(mut w) = self.workers.remove(&key) {
            drop(w.input.take());
            let status = w.child.wait().await;
            for id in w.pending {
                line(
                    out,
                    &error(&id, -32603, "Session worker stopped. See Sawyer stderr."),
                )
                .await?;
            }
            for id in w.close {
                let reply = if status.as_ref().is_ok_and(|s| s.success()) {
                    result(&id, json!({}))
                } else {
                    error(&id, -32603, "Session worker stopped")
                };
                line(out, &reply).await?;
            }
            self.requests.retire(&key);
        }
        Ok(())
    }
}
pub(crate) async fn serve(opts: Box<Opts>) -> ExitCode {
    let (tx, mut rx) = mpsc::channel(64);
    let mut conn = Connection {
        opts,
        caps: None,
        signed_out: false,
        workers: HashMap::new(),
        requests: CallbackRoutes::default(),
        tx,
    };
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    let mut eof = false;
    while !eof || !conn.workers.is_empty() {
        tokio::select! {
            msg=lines.next_line(), if !eof=>match msg {
                Ok(Some(s))=>{let reply=match serde_json::from_str(&s){Ok(v)=>conn.dispatch(v).await,Err(_)=>Some(error(&Value::Null,-32700,"Parse error"))};if let Some(reply)=reply{if line(&mut out,&reply).await.is_err(){break}}},
                _=>{eof=true;for w in conn.workers.values_mut(){drop(w.input.take());}}
            },
            Some((key,instance,msg))=rx.recv()=>if conn.worker_output(key,instance,msg,&mut out).await.is_err(){break;}
        }
    }
    for w in conn.workers.values_mut() {
        drop(w.input.take());
    }
    drop(rx);
    for (_, mut w) in conn.workers {
        let _ = w.child.wait().await;
    }
    ExitCode::SUCCESS
}
