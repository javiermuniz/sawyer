//! Compare the model with ACP workers, canonical session files, and loopback provider requests.
#[path = "support/acp.rs"]
mod acp;
#[allow(dead_code)]
#[path = "support/headless_provider.rs"]
mod provider;

use quint_connect::{quint_test, Config, Driver, Result, State, Step};
use sawyer_runtime_session::{
    location, owned::SessionService, read_only, runtime_profile::SawyerProfile, transcript,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::{
    process::{Child, Command},
    runtime::Runtime,
};

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Observation {
    source: Vec<String>,
    child: Vec<String>,
    source_pending: usize,
    child_pending: usize,
    refused: bool,
    refusal_clean: bool,
    calls: usize,
    replay: Vec<String>,
    rounds: Vec<Vec<String>>,
}

fn texts(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| {
            let c = &m["content"];
            c.as_str()
                .or_else(|| c[0]["text"].as_str())
                .expect("user text")
                .to_owned()
        })
        .collect()
}
fn command(home: &Path, url: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
    cmd.env_clear()
        .envs(std::env::var_os("SystemRoot").map(|v| ("SystemRoot", v)))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SAWYER_CONFIG_DIR", home)
        .env("SAWYER_SESSION_DIR", home.join("sessions"))
        .current_dir(home)
        .args([
            "acp",
            "--no-tools",
            "--no-context-files",
            "--no-skills",
            "--model-catalog-url",
            &format!("{url}/agent/model-catalog"),
        ]);
    cmd
}
struct Peer {
    client: acp::Client,
    _child: Child,
    _home: tempfile::TempDir,
    cwd: PathBuf,
    provider: provider::Server,
    source: String,
    destination: String,
    host: bool,
    captured: Option<read_only::CanonicalView>,
    replay: Vec<String>,
    refused: bool,
    refusal_clean: bool,
    rounds: Vec<Vec<String>>,
}
impl Peer {
    async fn begin(host: bool) -> Self {
        let home = tempfile::tempdir().expect("create fixture home");
        let cwd = home.path().canonicalize().expect("resolve fixture home");
        let provider = provider::Server::new("openai-completions", true);
        let (mut seed_worker, mut seed) =
            acp::Client::start(&mut command(&cwd, &provider.url()), &cwd, true).await;
        let source = seed.session.as_str().expect("source session ID").to_owned();
        seed.prompt(json!(1), "seed", None).await;
        seed.finish(json!(1), "end_turn").await;
        seed.host("follow_up", json!({"message":"held"})).await;
        seed.call("session/close", json!({"sessionId":source}))
            .await;
        drop(seed);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(10), seed_worker.wait())
                .await
                .expect("seed worker exit deadline")
                .expect("wait for seed worker")
                .success()
        );
        let caps = if host {
            json!({"_meta":{"dev.sawyer/host":1}})
        } else {
            json!({})
        };
        let (child, client, init) =
            acp::Client::initialize(&mut command(&cwd, &provider.url()), &cwd, caps).await;
        // Both clients see the advertisement. Only the host opts in.
        assert_eq!(init["agentCapabilities"]["_meta"]["dev.sawyer/host"], 1);
        Self {
            client,
            _child: child,
            _home: home,
            cwd,
            provider,
            source,
            destination: uuid::Uuid::new_v4().to_string(),
            host,
            captured: None,
            replay: vec![],
            refused: false,
            refusal_clean: true,
            rounds: vec![],
        }
    }
    fn path(&self, id: &str) -> PathBuf {
        transcript::session_file(&self.cwd.join("sessions"), &self.cwd, id)
    }
    fn view(&self, id: &str) -> read_only::CanonicalView {
        read_only::read_canonical(
            &self.path(id),
            id,
            &SawyerProfile::new(String::new(), Default::default()),
        )
        .expect("read canonical session")
    }
    fn stored(&self, id: &str) -> (Vec<String>, usize) {
        if !self.path(id).exists() {
            return (vec![], 0);
        }
        let messages: Vec<_> = transcript::read(&self.path(id), id)
            .expect("read stored messages")
            .visible
            .messages
            .iter()
            .map(|m| json!(m))
            .collect();
        let pending = self
            .view(id)
            .checkpoint
            .controls
            .iter()
            .filter(|c| !c.applied && !c.closed)
            .count();
        (texts(&messages), pending)
    }
    // The barrier observes worker output after the open response. It does not start a prompt.
    async fn open(&mut self, id: String, method: &str) -> Vec<(String, String)> {
        self.client.session = json!(id);
        self.client
            .send(
                json!("open"),
                &format!("session/{method}"),
                json!({"sessionId":id,"cwd":self.cwd,"mcpServers":[]}),
            )
            .await;
        let mut chunks = vec![];
        for response in ["open", "barrier"] {
            if response == "barrier" {
                self.client
                    .send(
                        json!(response),
                        "session/set_mode",
                        json!({"sessionId":id,"modeId":"agent"}),
                    )
                    .await;
            }
            loop {
                let v = self.client.read().await;
                if v.get("id").is_some() {
                    assert_eq!(v["id"], response);
                    assert!(v["result"].is_object(), "{v}");
                    break;
                }
                assert_eq!(v["params"]["sessionId"], id);
                if v["method"] == "_dev.sawyer/event" {
                    assert!(self.host);
                    continue;
                }
                assert_eq!(v["method"], "session/update");
                let u = &v["params"]["update"];
                match u["sessionUpdate"].as_str().expect("session update kind") {
                    "available_commands_update" | "current_mode_update" => (),
                    kind => {
                        assert_eq!(response, "open", "replay after open response");
                        chunks.push((
                            kind.into(),
                            u["content"]["text"].as_str().expect("replayed text").into(),
                        ));
                    }
                }
            }
        }
        chunks
    }
    async fn act(&mut self, action: &str, arg: &str) {
        match action {
            "Open" => {
                let chunks = self.open(self.source.clone(), arg).await;
                let expected = if arg == "load" {
                    vec![
                        ("user_message_chunk".into(), "seed".into()),
                        ("agent_message_chunk".into(), "visible partial".into()),
                    ]
                } else {
                    vec![]
                };
                assert_eq!(chunks, expected);
                self.replay = chunks
                    .into_iter()
                    .filter_map(|(k, t)| (k == "user_message_chunk").then_some(t))
                    .collect();
            }
            "Capture" => {
                self.captured = Some(self.view(&self.source));
            }
            "Queue" => {
                self.client
                    .host("follow_up", json!({"message":"later"}))
                    .await;
            }
            "Install" => {
                // Use the two production fork operations separately. The source can advance between them.
                let path = self.path(&self.source);
                let before = std::fs::read(&path).expect("read source before operation");
                SessionService::for_transfer(
                    self.cwd.join("sessions"),
                    location::cwd_segment(&self.cwd).into(),
                )
                .fork(
                    self.captured.as_ref().expect("retained source"),
                    &self.destination,
                    &uuid::Uuid::new_v4().to_string(),
                    "sawyer:acp",
                )
                .expect("install captured fork");
                assert_eq!(
                    before,
                    std::fs::read(path).expect("read source after operation")
                );
            }
            "Refuse" => {
                let file = self.path(&self.source);
                let before = std::fs::read(&file).expect("read source before refusal");
                self.client
                    .prompt(
                        json!(2),
                        "never admitted",
                        (arg != "none").then(|| json!(arg)),
                    )
                    .await;
                let v = self.client.response(json!(2)).await;
                self.refused = v["error"]["message"]
                    .as_str()
                    .is_some_and(|s| s.contains("held"));
                self.refusal_clean =
                    before == std::fs::read(file).expect("read source after refusal");
            }
            "Choose" => {
                let before = self
                    .provider
                    .requests
                    .lock()
                    .expect("lock recorded model requests")
                    .len();
                let text = if self.host {
                    "next".into()
                } else {
                    format!("/{arg}-held next")
                };
                self.client
                    .prompt(json!(3), &text, self.host.then(|| json!(arg)))
                    .await;
                self.client.finish(json!(3), "end_turn").await;
                self.rounds = self
                    .provider
                    .requests
                    .lock()
                    .expect("lock recorded model requests")[before..]
                    .iter()
                    .map(|r| texts(r.body["messages"].as_array().expect("model messages")))
                    .collect();
            }
            "Child" => {
                let path = self.path(&self.source);
                let before = std::fs::read(&path).expect("read source before operation");
                assert!(self
                    .open(self.destination.clone(), "resume")
                    .await
                    .is_empty());
                self.client.prompt(json!(4), "child", None).await;
                self.client.finish(json!(4), "end_turn").await;
                let requests = self
                    .provider
                    .requests
                    .lock()
                    .expect("lock recorded model requests");
                assert_eq!(
                    texts(
                        requests.last().expect("child model request").body["messages"]
                            .as_array()
                            .expect("child model messages")
                    ),
                    ["seed", "child"]
                );
                assert_eq!(
                    before,
                    std::fs::read(path).expect("read source after operation")
                );
            }
            _ => panic!("unknown trace action: {action}"),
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
        let (source, source_pending) = p.stored(&p.source);
        let (child, child_pending) = p.stored(&p.destination);
        Ok(Self {
            source,
            source_pending,
            child,
            child_pending,
            calls: p
                .provider
                .requests
                .lock()
                .expect("lock recorded model requests")
                .len(),
            refused: p.refused,
            refusal_clean: p.refusal_clean,
            replay: p.replay.clone(),
            rounds: p.rounds.clone(),
        })
    }
}
impl Driver for Replay {
    type State = Observation;
    fn config() -> Config {
        Config {
            state: &["acp_history::history_wire::s"],
            nondet: &["acp_history::history_wire::taken"],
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
            self.peer = Some(self.rt.block_on(Peer::begin(arg == "host")));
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
macro_rules! trace { ($name:ident,$case:literal) => {
    #[quint_test(spec="../../specs/agent-runtime/acp_history.qnt",main="acp_history",test=$case,max_samples=1)]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn $name()->impl Driver {Replay{rt:tokio::runtime::Builder::new_current_thread().enable_all().build().expect("start test runtime"),peer:None}}
}; }
trace!(platform_quint_acp_history_host_send, "hostSendTest");
trace!(platform_quint_acp_history_host_drop, "hostDropTest");
trace!(platform_quint_acp_history_editor_send, "editorSendTest");
trace!(platform_quint_acp_history_editor_drop, "editorDropTest");
