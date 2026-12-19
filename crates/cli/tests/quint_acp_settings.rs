//! Compare two open ACP sessions with the settings model.
#[path = "support/acp.rs"]
mod acp;
#[allow(dead_code)]
#[path = "support/headless_provider.rs"]
mod provider;
use quint_connect::{quint_test, Config, Driver, Result, State, Step};
use sawyer_runtime_session::{
    read_only, runtime_archive, runtime_import, runtime_profile::SawyerProfile, transcript,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    runtime::Runtime,
};
const GLOBAL: &[u8] = br#"{"defaultThinkingLevel":"low","defaultModel":"fixture"}"#;
const WAIT: Duration = Duration::from_secs(15);
#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Observation {
    high: Vec<bool>,
    saved: Vec<bool>,
    chat: Vec<bool>,
    reply: String,
    tools: i64,
}
fn thinking(r: &Value) -> bool {
    let v = &r["configOptions"]
        .as_array()
        .expect("configuration options")
        .iter()
        .find(|o| o["id"] == "thinking")
        .expect("thinking option")["currentValue"];
    match v.as_str() {
        Some("low") => false,
        Some("high") => true,
        _ => panic!("unknown thinking level: {v}"),
    }
}
fn chat(v: &Value) -> bool {
    match v.as_str() {
        Some("agent") => false,
        Some("chat") => true,
        _ => panic!("unknown mode: {v}"),
    }
}
struct Peer {
    c: acp::Client,
    _child: Child,
    server: provider::Server,
    home: tempfile::TempDir,
    ids: Vec<Value>,
    gate: Arc<AtomicBool>,
    reached: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
    before: usize,
    obs: Observation,
}
impl Peer {
    async fn launch() -> Self {
        let home = tempfile::tempdir().expect("create fixture home");
        fs::write(home.path().join("settings.json"), GLOBAL).expect("write global settings");
        let (ready, reached) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let gate = Arc::new(AtomicBool::new(false));
        let hold = gate.clone();
        let server = provider::Server::with_completion("openai-completions", move |_| {
            if hold.swap(false, Ordering::SeqCst) {
                ready.send(()).expect("report model request");
                wait.recv_timeout(WAIT).expect("release model request");
            }
            true
        });
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
        cmd.env_clear()
            .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("SAWYER_CONFIG_DIR", home.path())
            .env("SAWYER_SESSION_DIR", home.path().join("sessions"))
            .args([
                "acp",
                "--tools",
                "read",
                "--no-context-files",
                "--no-skills",
                "--model-catalog-url",
                &format!("{}/agent/model-catalog", server.url()),
            ]);
        let (child, mut c, init) = acp::Client::initialize(
            &mut cmd,
            home.path(),
            json!({"_meta":{"dev.sawyer/host":1}}),
        )
        .await;
        assert_eq!(init["agentCapabilities"]["_meta"]["dev.sawyer/host"], 1);
        let mut obs = Observation {
            high: vec![],
            chat: vec![],
            saved: vec![],
            reply: "none".into(),
            tools: -1,
        };
        let mut ids = vec![];
        for _ in 0..2 {
            let r = c
                .call("session/new", json!({"cwd":home.path(),"mcpServers":[]}))
                .await;
            assert!(r["sessionId"].is_string());
            ids.push(r["sessionId"].clone());
            obs.high.push(thinking(&r));
            obs.chat.push(chat(&r["modes"]["currentModeId"]));
        }
        assert_ne!(ids[0], ids[1]);
        Self {
            c,
            _child: child,
            server,
            home,
            ids,
            gate,
            reached,
            release,
            before: 0,
            obs,
        }
    }
    async fn reply(&mut self, id: &str) -> Value {
        loop {
            let r = self.c.read().await;
            if r.get("id").is_some() {
                assert_eq!(r["id"], id, "{r}");
                return r;
            }
            let p = &r["params"];
            let i = self
                .ids
                .iter()
                .position(|sid| sid == &p["sessionId"])
                .expect("known session");
            if p["update"]["sessionUpdate"] == "current_mode_update" {
                self.obs.chat[i] = chat(&p["update"]["currentModeId"]);
            }
        }
    }
    async fn act(&mut self, name: &str, i: usize, b: bool) {
        let sid = self.ids[i].clone();
        self.c.session = sid.clone();
        match name {
            "Think" => {
                self.c.send(json!(name),"session/set_config_option",json!({"sessionId":sid,"configId":"thinking","value":if b {"high"} else {"low"}})).await;
                let r = self.reply(name).await;
                self.obs.reply = if let Some(result) = r.get("result") {
                    self.obs.high[i] = thinking(result);
                    "ok"
                } else {
                    assert_eq!(r["error"]["code"], -32603);
                    assert_eq!(r["error"]["message"], "busy: a prompt is streaming");
                    "busy"
                }
                .into();
            }
            "Mode" => {
                self.c
                    .send(
                        json!(name),
                        "session/set_mode",
                        json!({"sessionId":sid,"modeId":if b {"chat"} else {"agent"}}),
                    )
                    .await;
                assert_eq!(self.reply(name).await["result"], json!({}));
            }
            "Start" => {
                self.before = self
                    .server
                    .requests
                    .lock()
                    .expect("lock model requests")
                    .len();
                self.gate.store(true, Ordering::SeqCst);
                self.c.prompt(json!("run"), "first request", None).await;
                self.reached.recv_timeout(WAIT).expect("provider request");
            }
            "Finish" => {
                // This follow-up sends another request after the mode change, within the same run.
                self.c
                    .host_send(
                        json!("follow"),
                        "follow_up",
                        json!({"message":"second request"}),
                    )
                    .await;
                assert_eq!(self.reply("follow").await["result"], json!({}));
                self.release.send(()).expect("release provider");
                assert_eq!(self.reply("run").await["result"]["stopReason"], "end_turn");
                let requests = self.server.requests.lock().expect("lock model requests");
                let pair = &requests[self.before..];
                assert_eq!(pair.len(), 2);
                assert!(pair[1].body["messages"]
                    .to_string()
                    .contains("second request"));
                assert_eq!(pair[0].body["tools"], pair[1].body["tools"]);
                let tools = &pair[1].body["tools"];
                self.obs.tools = if tools.is_null() || tools.as_array().is_some_and(Vec::is_empty) {
                    0
                } else {
                    assert!(tools
                        .as_array()
                        .expect("model tool list")
                        .iter()
                        .any(|t| t["function"]["name"] == "read"));
                    1
                };
            }
            "Reopen" => {
                let path = self.path(i);
                let before = fs::read(&path).expect("read session before reopen");
                let r = self.c.open("session/load", Some(sid)).await;
                self.obs.chat[i] = chat(&r["modes"]["currentModeId"]);
                self.obs.high[i] = thinking(&r);
                assert_eq!(
                    fs::read(path).expect("read reopened session"),
                    before,
                    "reopen wrote session state"
                );
            }
            _ => panic!("unknown action: {name}"),
        }
    }
    fn path(&self, i: usize) -> std::path::PathBuf {
        transcript::session_file(
            &self.home.path().join("sessions"),
            self.home.path(),
            self.ids[i].as_str().expect("session ID"),
        )
    }
    fn observe(&self) -> Observation {
        assert_eq!(
            fs::read(self.home.path().join("settings.json")).expect("read global settings"),
            GLOBAL
        );
        let mut obs = self.obs.clone();
        let profile = SawyerProfile::new(String::new(), Default::default());
        obs.saved = self
            .ids
            .iter()
            .enumerate()
            .map(|(i, sid)| {
                let view = read_only::read_canonical(
                    &self.path(i),
                    sid.as_str().expect("session ID"),
                    &profile,
                )
                .expect("read canonical session");
                let settings = runtime_import::Settings::deserialize(
                    view.checkpoint
                        .host
                        .get_inline(runtime_archive::SETTINGS)
                        .expect("inline session settings"),
                )
                .expect("decode session settings");
                match settings.thinking_level.as_deref() {
                    None | Some("low") => false,
                    Some("high") => true,
                    other => panic!("unknown saved level: {other:?}"),
                }
            })
            .collect();
        obs
    }
}
struct Replay {
    rt: Runtime,
    peer: Option<Peer>,
}
impl State<Replay> for Observation {
    fn from_driver(d: &Replay) -> Result<Self> {
        Ok(d.peer.as_ref().expect("Begin before observation").observe())
    }
}
impl Driver for Replay {
    type State = Observation;
    fn config() -> Config {
        Config {
            state: &["acp_settings::settings::s"],
            nondet: &["acp_settings::settings::taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        let i = usize::deserialize(step.nondet_picks.get("i").expect("session slot").clone())?;
        let b = bool::deserialize(step.nondet_picks.get("b").expect("setting choice").clone())?;
        if step.action_taken == "Begin" {
            self.peer = Some(self.rt.block_on(Peer::launch()));
        } else {
            self.rt
                .block_on(self.peer.as_mut().expect("Begin before request").act(
                    &step.action_taken,
                    i,
                    b,
                ));
        }
        Ok(())
    }
}
macro_rules! trace {($name:ident,$case:literal)=>{
    #[quint_test(spec="../../specs/agent-runtime/acp_settings.qnt",main="acp_settings",test=$case,max_samples=1)]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn $name()->impl Driver{Replay{rt:Runtime::new().expect("start test runtime"),peer:None}}
};}
trace!(platform_quint_acp_settings_held, "heldTest");
trace!(platform_quint_acp_settings_reopen, "reopenTest");
