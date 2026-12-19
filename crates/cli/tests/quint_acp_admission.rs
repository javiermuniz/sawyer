//! Replay admission requests through ACP stdio. Only the action tag supplies request inputs.
#![cfg(unix)]
#[path = "support/acp.rs"]
mod acp;
use quint_connect::{quint_test, Config, Driver, Result, State, Step};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs, path::Path, time::Duration};
use tokio::{
    process::{Child, Command},
    runtime::Runtime,
};

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
struct Observation {
    #[serde(rename = "acp_admission::admission_protocol::auth")]
    auth: bool,
    #[serde(rename = "acp_admission::admission_protocol::saved")]
    saved: BTreeSet<String>,
    #[serde(rename = "acp_admission::admission_protocol::live")]
    live: BTreeSet<String>,
    #[serde(rename = "acp_admission::admission_protocol::reply")]
    reply: String,
    #[serde(rename = "acp_admission::admission_protocol::starts")]
    starts: usize,
}
struct Frontend {
    client: acp::Client,
    child: Child,
    home: tempfile::TempDir,
    exact: Value,
    source: Value,
    fork: Value,
    observed: Observation,
    total_starts: usize,
}
impl Frontend {
    async fn launch(restricted: bool) -> Self {
        let home = tempfile::tempdir().expect("create ACP home");
        let cwd = home.path();
        let python = std::process::Command::new("python3")
            .args(["-c", "import sys; print(sys.executable)"])
            .output()
            .expect("find python3");
        assert!(python.status.success());
        let python = String::from_utf8(python.stdout).expect("decode python3 path");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/acp_mcp_stdio.py");
        let exact = json!({"name":"fixture","command":python.trim(),"args":[script,cwd.join("starts.jsonl")],"env":[]});
        let trust = cwd.join("trust.json");
        fs::write(&trust, json!([exact]).to_string()).expect("write MCP trust file");
        // No prompt or model discovery should contact the provider.
        fs::write(cwd.join("settings.json"), json!({"providerProfile":{"api":"openai-completions","model":"fixture","baseUrl":"http://127.0.0.1:1","contextWindow":32768,"maxTokens":512}}).to_string()).expect("write direct provider settings");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sawyer"));
        cmd.env_clear()
            .env("HOME", cwd)
            .env("SAWYER_CONFIG_DIR", cwd)
            .current_dir(cwd)
            .args([
                "acp",
                "--direct-provider",
                "--no-skills",
                "--no-context-files",
                "--trust-mcp-file",
            ])
            .arg(trust);
        if restricted {
            cmd.arg("--read-only-bash");
        }
        let (child, client, _) =
            acp::Client::initialize(&mut cmd, cwd, json!({"_meta":{"dev.sawyer/host":1}})).await;
        let mut f = Self {
            client,
            child,
            home,
            exact,
            source: json!("unknown-source"),
            fork: json!("unknown-child"),
            total_starts: 0,
            observed: Observation {
                reply: "ok".into(),
                ..Default::default()
            },
        };
        f.probe().await;
        f.observed.starts = Self::starts(f.home.path());
        f
    }
    fn starts(home: &Path) -> usize {
        let path = home.join("starts.jsonl");
        if !path.exists() {
            return 0;
        }
        fs::read_to_string(path)
            .expect("read startup log")
            .lines()
            .filter(|s| {
                serde_json::from_str::<Value>(s).expect("decode fixture event")["spawn"] == true
            })
            .count()
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.client.send(json!(1), method, params).await;
        self.client.response(json!(1)).await
    }
    async fn request(&mut self, op: &str, servers: &str) {
        let mut changed = self.exact.clone();
        changed["name"] = json!("different");
        let defs = match servers {
            "exact" => json!([self.exact]),
            "mixed" => json!([self.exact, changed]),
            "none" => json!([]),
            _ => panic!("unknown servers"),
        };
        let mut params = json!({"cwd":self.home.path(),"mcpServers":defs});
        let method = match op {
            "logout" => "logout",
            "authenticate" => {
                params = json!({"methodId":"provider"});
                "authenticate"
            }
            "new" => "session/new",
            "close" | "resume" | "fork" => {
                params["sessionId"] = self.source.clone();
                match op {
                    "close" => "session/close",
                    "resume" => "session/resume",
                    _ => "session/fork",
                }
            }
            _ => panic!("unknown request"),
        };
        let row = self.rpc(method, params).await;
        self.observed.reply = if row["result"].is_object() {
            if matches!(op, "new" | "fork") {
                let id = &row["result"]["sessionId"];
                assert!(id.is_string());
                assert_ne!(id, &self.source);
                assert_ne!(id, &self.fork);
                if op == "new" {
                    self.source = id.clone();
                } else {
                    self.fork = id.clone();
                }
            }
            "ok"
        } else {
            match row["error"]["code"].as_i64() {
                Some(-32000) => "auth",
                Some(-32602) => "invalid",
                _ => panic!("unexpected response {row}"),
            }
        }
        .into();
        self.probe().await;
        let total = Self::starts(self.home.path());
        self.observed.starts = total - self.total_starts;
        self.total_starts = total;
    }
    async fn probe(&mut self) {
        let list = self
            .rpc("session/list", json!({"cwd":self.home.path()}))
            .await;
        self.observed.auth = list["result"].is_object();
        if self.observed.auth {
            self.observed.saved.clear();
            for row in list["result"]["sessions"]
                .as_array()
                .expect("expected session list")
            {
                let id = &row["sessionId"];
                let label = if id == &self.source {
                    "source"
                } else if id == &self.fork {
                    "child"
                } else {
                    panic!("unexpected session {id}")
                };
                assert!(self.observed.saved.insert(label.into()));
            }
        } else {
            // The next authenticated list checks the durable set again.
            assert_eq!(list["error"]["code"], -32000);
        }
        self.observed.live.clear();
        for (label, id) in [
            ("source", self.source.clone()),
            ("child", self.fork.clone()),
        ] {
            let r = self
                .rpc("session/set_mode", json!({"sessionId":id,"modeId":"agent"}))
                .await;
            if r["result"].is_object() {
                self.observed.live.insert(label.into());
            } else {
                assert_eq!(r["error"]["code"], -32002, "{r}");
            }
        }
    }
}
struct Replay {
    rt: Runtime,
    frontend: Option<Frontend>,
}
impl Drop for Replay {
    fn drop(&mut self) {
        if let Some(Frontend {
            client,
            mut child,
            home,
            total_starts,
            ..
        }) = self.frontend.take()
        {
            drop(client);
            let status = self.rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(10), child.wait()).await
            });
            if !std::thread::panicking() {
                assert!(status
                    .expect("ACP shutdown deadline")
                    .expect("wait for ACP exit")
                    .success());
                assert_eq!(
                    Frontend::starts(home.path()),
                    total_starts,
                    "late MCP start"
                );
            }
            drop(home);
        }
    }
}
impl State<Replay> for Observation {
    fn from_driver(d: &Replay) -> Result<Self> {
        Ok(d.frontend
            .as_ref()
            .expect("Begin before observation")
            .observed
            .clone())
    }
}
impl Driver for Replay {
    type State = Observation;
    fn config() -> Config {
        Config {
            state: &[],
            nondet: &["acp_admission::admission_protocol::taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        let pick = |key| {
            String::deserialize(
                step.nondet_picks
                    .get(key)
                    .expect("missing action input")
                    .clone(),
            )
        };
        let op = pick("op")?;
        match step.action_taken.as_str() {
            "Begin" => self.frontend = Some(self.rt.block_on(Frontend::launch(op == "restricted"))),
            "Request" => self.rt.block_on(
                self.frontend
                    .as_mut()
                    .expect("Begin before Request")
                    .request(&op, &pick("servers")?),
            ),
            action => panic!("unexpected trace action: {action}"),
        }
        Ok(())
    }
}
macro_rules! connected {
    ($name:ident,$trace:literal)=>{
        #[quint_test(spec="../../specs/agent-runtime/acp_admission.qnt",main="acp_admission",test=$trace,max_samples=1)]
        #[ignore = "needs the quint CLI; run by ci.yml"]
        fn $name()->impl Driver {Replay{rt:tokio::runtime::Builder::new_current_thread().enable_all().build().expect("start ACP runtime"),frontend:None}}
    };
}
connected!(platform_quint_acp_admission_auth, "authTest");
connected!(platform_quint_acp_admission_lifecycle, "lifecycleTest");
connected!(platform_quint_acp_admission_policy, "policyTest");
connected!(platform_quint_acp_admission_trust, "trustTest");
