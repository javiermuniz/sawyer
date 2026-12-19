//! Check wire identities and prompt responses with a real ACP subprocess.
#[path = "support/acp.rs"]
mod acp;
#[allow(dead_code)]
#[path = "support/headless_provider.rs"]
mod provider;

use quint_connect::{quint_test, Config, Driver, Result, State, Step};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::Duration;
use tokio::{
    process::{Child, Command},
    runtime::Runtime,
};

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Observation {
    token: usize,
    owner_reply: String,
    join_reply: String,
    verdict: String,
}
struct Peer {
    client: acp::Client,
    _child: Child,
    _home: tempfile::TempDir,
    _provider: provider::Server,
    gate: Arc<AtomicBool>,
    reached: mpsc::Receiver<()>,
    release: mpsc::Sender<Option<bool>>,
    tokens: Vec<Value>,
    token: usize,
    owner: Option<String>,
    joined: Option<String>,
    expects_join: bool,
    verdict: String,
}
impl Peer {
    async fn launch(host: bool) -> Self {
        let home = tempfile::tempdir().expect("create ACP home");
        let gate = Arc::new(AtomicBool::new(false));
        let hold = gate.clone();
        let (ready, reached) = mpsc::channel();
        let (release, wait) = mpsc::channel::<Option<bool>>();
        // Steering can cause another provider request in the same run.
        let fail_turn = AtomicBool::new(false);
        let provider = provider::Server::with_sse("openai-completions", "fixture", move |_| {
            if hold.swap(false, Ordering::SeqCst) {
                ready.send(()).expect("report model request");
                let complete = wait
                    .recv_timeout(Duration::from_secs(15))
                    .expect("release model request")?;
                fail_turn.store(!complete, Ordering::SeqCst);
            }
            Some(if !fail_turn.load(Ordering::SeqCst) {
                provider::response("openai-completions", true)
            } else {
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\ndata: [DONE]\n\n".into()
            })
        });
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
        cmd.env_clear()
            .envs(
                ["PATH", "SystemRoot"]
                    .into_iter()
                    .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
            )
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("SAWYER_CONFIG_DIR", home.path())
            .args([
                "acp",
                "--no-tools",
                "--no-context-files",
                "--no-skills",
                "--model-catalog-url",
                &format!("{}/agent/model-catalog", provider.url()),
            ]);
        let (child, client) = acp::Client::start(&mut cmd, home.path(), host).await;
        Self {
            client,
            _child: child,
            _home: home,
            _provider: provider,
            gate,
            reached,
            release,
            tokens: vec![],
            token: 0,
            owner: None,
            joined: None,
            expects_join: false,
            verdict: "none".into(),
        }
    }
    fn observe(&mut self, v: Value) {
        match v["method"].as_str() {
            Some("_dev.sawyer/event") => {
                let p = &v["params"];
                assert_eq!(p["sessionId"], self.client.session);
                assert_eq!(p["requestId"], json!(7));
                if p["event"]["type"] == "agent_start" {
                    let token = &p["runId"];
                    assert!(token.is_string() && token != "7");
                    let pos = self.tokens.iter().position(|t| t == token);
                    if pos.is_none() {
                        self.tokens.push(token.clone());
                    }
                    self.token = pos.map_or(self.tokens.len(), |i| i + 1);
                } else {
                    assert_eq!(
                        Some(&p["runId"]),
                        self.tokens
                            .get(self.token.checked_sub(1).expect("run before event"))
                    );
                }
            }
            Some("session/update") => assert_eq!(v["params"]["sessionId"], self.client.session),
            None => {
                let slot = if v["id"] == json!(7) {
                    &mut self.owner
                } else {
                    assert_eq!(v["id"], json!("7"));
                    &mut self.joined
                };
                let verdict = if v["error"]["code"] == -32603 {
                    "failed"
                } else {
                    v["result"]["stopReason"].as_str().expect("prompt result")
                };
                assert!(
                    slot.replace(verdict.to_owned()).is_none(),
                    "duplicate reply: {v}"
                );
            }
            _ => panic!("unexpected frame: {v}"),
        }
    }
    async fn until(&mut self, id: &str) -> Value {
        loop {
            let v = self.client.read().await;
            if v["id"] == id {
                return v;
            }
            self.observe(v);
        }
    }
    async fn barrier(&mut self) {
        // This request uses the same worker queue as the preceding prompt.
        self.client
            .send(
                json!("barrier"),
                "session/set_mode",
                json!({"sessionId":self.client.session,"modeId":"agent"}),
            )
            .await;
        assert!(self.until("barrier").await["result"].is_object());
    }
    async fn act(&mut self, name: &str, arg: &str) {
        match name {
            "Start" => {
                self.owner = None;
                self.joined = None;
                self.expects_join = false;
                self.gate.store(true, Ordering::SeqCst);
                self.client.prompt(json!(7), "start", None).await;
                self.reached
                    .recv_timeout(Duration::from_secs(15))
                    .expect("reach provider barrier");
                self.barrier().await;
            }
            "Join" => {
                self.client
                    .prompt(json!("7"), "change direction", None)
                    .await;
                self.expects_join = true;
                self.barrier().await;
            }
            "Steer" => {
                let token = match arg {
                    "request" => json!(7),
                    "first" => self
                        .tokens
                        .first()
                        .cloned()
                        .unwrap_or(json!("unissued-first")),
                    "second" => self
                        .tokens
                        .get(1)
                        .cloned()
                        .unwrap_or(json!("unissued-second")),
                    _ => panic!("unknown token: {arg}"),
                };
                self.client
                    .host_send(
                        json!("steer"),
                        "steer_current",
                        json!({"runId":token,"message":"adjust"}),
                    )
                    .await;
                let v = self.until("steer").await;
                self.verdict = match v["error"]["code"].as_i64() {
                    Some(-32601) => "unsupported",
                    Some(-32602) => "stale",
                    None if v["result"].is_object() => "ok",
                    _ => panic!("unexpected steer result: {v}"),
                }
                .into();
            }
            "Finish" => {
                let cancel = arg == "cancelled";
                if cancel {
                    self.client.cancel().await;
                    self.barrier().await;
                }
                self.release
                    .send((!cancel).then_some(arg != "failed"))
                    .expect("release held provider");
                while self.owner.is_none() || self.expects_join && self.joined.is_none() {
                    let v = self.client.read().await;
                    self.observe(v);
                }
                self.barrier().await;
                assert_eq!(self.owner.as_deref(), Some(arg), "terminal wire response");
            }
            _ => panic!("unknown trace action: {name}"),
        }
    }
}
struct Replay {
    rt: Runtime,
    peer: Option<Peer>,
}
impl State<Replay> for Observation {
    fn from_driver(d: &Replay) -> Result<Self> {
        let p = d.peer.as_ref().expect("Begin before observation");
        Ok(Self {
            token: p.token,
            owner_reply: p.owner.as_deref().unwrap_or("none").into(),
            join_reply: p.joined.as_deref().unwrap_or("none").into(),
            verdict: p.verdict.clone(),
        })
    }
}
impl Driver for Replay {
    type State = Observation;
    fn config() -> Config {
        Config {
            state: &["acp_runs::wire_runs::s"],
            nondet: &["acp_runs::wire_runs::taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        let arg = String::deserialize(
            step.nondet_picks
                .get("arg")
                .expect("trace argument")
                .clone(),
        )?;
        if step.action_taken == "Begin" {
            self.peer = Some(self.rt.block_on(Peer::launch(arg == "host")));
        } else {
            self.rt.block_on(
                self.peer
                    .as_mut()
                    .expect("Begin before request")
                    .act(&step.action_taken, &arg),
            );
        }
        Ok(())
    }
}
macro_rules! trace {($name:ident,$case:literal)=>{
    #[quint_test(spec="../../specs/agent-runtime/acp_runs.qnt",main="acp_runs",test=$case,max_samples=1)]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn $name()->impl Driver{Replay{rt:Runtime::new().expect("start test runtime"),peer:None}}
};}
trace!(platform_quint_acp_runs_successor, "successorTest");
trace!(platform_quint_acp_runs_editor, "editorTest");
trace!(platform_quint_acp_runs_failure, "failureTest");
