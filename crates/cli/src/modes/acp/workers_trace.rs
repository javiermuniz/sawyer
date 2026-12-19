//! Drive the router without provider startup or process scheduling races.
use super::*;
use quint_connect::{quint_test, Config, Driver, Result, State, Step};
use uuid::Uuid;

fn id(k: usize) -> Value {
    [json!(7), json!("7"), json!("b"), json!("c")][k].clone()
}
fn index(value: &Value) -> usize {
    (0..4).find(|&k| id(k) == *value).expect("unknown wire ID")
}
struct Replay {
    rt: tokio::runtime::Runtime,
    conn: Connection,
    input: [Option<mpsc::Receiver<Value>>; 2],
    retired: [Option<Uuid>; 2],
    output: [u8; 4],
}
impl Replay {
    fn new() -> Self {
        let crate::args::Parsed::Run(opts) = crate::args::parse_args(&["acp".into()]) else {
            panic!("expected ACP options");
        };
        Self {
            rt: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("start trace runtime"),
            conn: Connection {
                opts,
                caps: Some(json!({})),
                signed_out: false,
                workers: HashMap::new(),
                requests: CallbackRoutes::default(),
                tx: mpsc::channel(1).0,
            },
            input: [None, None],
            retired: [None, None],
            output: [0; 4],
        }
    }
    fn observe(&mut self, frame: Value) {
        assert_eq!(frame["jsonrpc"], "2.0");
        let slot = &mut self.output[index(&frame["id"])];
        assert_eq!(*slot, 0, "duplicate reply: {frame}");
        *slot = if frame["result"] == json!({"worker":true}) {
            1
        } else if frame["error"]["code"] == -32603 {
            2
        } else if frame["result"] == json!({}) {
            3
        } else if frame["error"]["code"] == -32002 {
            4
        } else {
            panic!("unexpected reply: {frame}")
        };
    }
}
#[derive(Debug, PartialEq, Deserialize)]
struct Observation {
    phase: [u8; 2],
    owner: [u8; 4],
    output: [u8; 4],
}
impl State<Replay> for Observation {
    fn from_driver(d: &Replay) -> Result<Self> {
        let mut obs = Self {
            phase: [0; 2],
            owner: [0; 4],
            output: d.output,
        };
        for (key, worker) in &d.conn.workers {
            let w: usize = key.parse().expect("worker slot");
            obs.phase[w] = if worker.input.is_some() { 1 } else { 2 };
            for (claims, base) in [(&worker.pending, 1), (&worker.close, 3)] {
                for claim in claims {
                    let slot = &mut obs.owner[index(claim)];
                    assert_eq!(*slot, 0, "duplicate claim: {claim}");
                    *slot = base + w as u8;
                }
            }
        }
        Ok(obs)
    }
}
impl Driver for Replay {
    type State = Observation;
    fn config() -> Config {
        Config {
            state: &["acp_workers_trace::acp_worker_protocol::s"],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        let w = usize::deserialize(
            step.nondet_picks
                .get("w")
                .expect("worker action argument")
                .clone(),
        )?;
        let k = usize::deserialize(
            step.nondet_picks
                .get("k")
                .expect("request action argument")
                .clone(),
        )?;
        let key = w.to_string();
        self.output = [0; 4];
        let tag = step.action_taken.as_str();
        match tag {
            "Begin" => (),
            "Open" => {
                let _guard = self.rt.enter();
                // The fixture process supplies a real exit status on demand.
                let child = Command::from(sawyer_tools::native_env::subprocess_command("sh", None))
                    .args(["-c", "read -r code && exit \"$code\""])
                    .stdin(Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()
                    .expect("start exit fixture");
                let (tx, rx) = mpsc::channel(64);
                self.conn.attach(key, Uuid::new_v4(), child, tx, &id(k));
                self.input[w] = Some(rx);
            }
            "Forward" | "Close" => {
                let method = if tag == "Close" {
                    "session/close"
                } else {
                    "session/set_mode"
                };
                let request = json!({"jsonrpc":"2.0","id":id(k),"method":method,"params":{"sessionId":key,"modeId":"default"}});
                if let Some(frame) = self.rt.block_on(self.conn.dispatch(request.clone())) {
                    self.observe(frame);
                } else if tag == "Forward" {
                    assert_eq!(
                        self.input[w]
                            .as_mut()
                            .expect("open worker")
                            .try_recv()
                            .expect("forwarded request"),
                        request
                    );
                }
            }
            "Reply" | "OldReply" | "Exit" | "Crash" | "OldExit" => {
                let instance = if tag.starts_with("Old") {
                    self.retired[w].expect("retired worker instance")
                } else {
                    self.conn.workers[&key].instance
                };
                let msg = match tag {
                    "Reply" | "OldReply" => Some(result(&id(k), json!({"worker":true}))),
                    "Exit" | "Crash" => {
                        let worker = self.conn.workers.get_mut(&key).expect("live worker");
                        let mut stdin = worker.child.stdin.take().expect("exit fixture stdin");
                        self.rt
                            .block_on(stdin.write_all(if tag == "Crash" { b"1\n" } else { b"0\n" }))
                            .expect("signal fixture exit");
                        self.retired[w] = Some(instance);
                        None
                    }
                    _ => None,
                };
                let mut out = Vec::new();
                self.rt
                    .block_on(self.conn.worker_output(key, instance, msg, &mut out))
                    .expect("collect router output");
                for frame in serde_json::Deserializer::from_slice(&out).into_iter::<Value>() {
                    self.observe(frame.expect("router frame"));
                }
            }
            _ => panic!("unknown action: {tag}"),
        }
        Ok(())
    }
}
macro_rules! trace {($name:ident,$case:literal)=>{
    #[quint_test(spec="../../specs/agent-runtime/acp_workers.qnt",main="acp_workers_trace",test=$case,max_samples=1)]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn $name()->impl Driver{Replay::new()}
};}
trace!(quint_acp_workers_concurrent, "concurrentTest");
trace!(quint_acp_workers_both_closing, "bothClosingTest");
trace!(quint_acp_workers_crash, "crashTest");
trace!(quint_acp_workers_reopen, "reopenTest");
