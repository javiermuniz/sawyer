//! Drive the connection router and two session workers without process scheduling.
//!
//! Each trace runs against three kinds of wait: the permission of a direct
//! tool call, a question form, and the permission of a tool call that a code
//! mode script makes (a nested call).
use super::*;
use futures::{future::BoxFuture, FutureExt};
use quint_connect::{quint_test, Config, Driver, Result, State, Step};
use sawyer_agent::host_approval::{fixtures, ApprovalRequest};
use sawyer_runtime_host::controller::AuthorizationDecision;

/// The kind of wait that a trace registers.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// The permission of a direct tool call.
    Permission,
    /// A question form.
    Form,
    /// The permission of a nested call of an `exec` call.
    Inner,
}

enum Notice {
    Permission(approval::Pending),
    Form(Value),
}
#[derive(Default)]
struct Call {
    notice: Option<Notice>,
    wire_id: Option<Value>,
    wait: Option<BoxFuture<'static, bool>>,
    result: u8,
}
struct Replay {
    kind: Kind,
    routes: server::CallbackRoutes,
    workers: [Option<Session<Vec<u8>>>; 2],
    calls: [Call; 3],
    dir: tempfile::TempDir,
    runtime: tokio::runtime::Runtime,
}
fn owner(k: usize) -> usize {
    usize::from(k == 2)
}
impl Replay {
    fn new(kind: Kind) -> Self {
        let mut d = Self {
            kind,
            routes: Default::default(),
            workers: [None, None],
            calls: Default::default(),
            dir: tempfile::tempdir().unwrap(),
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        };
        d.open(0);
        d.open(1);
        d
    }
    fn open(&mut self, w: usize) {
        let mut session = self
            .runtime
            .block_on(fixture(self.dir.path(), SessionMode::Ephemeral));
        session.setup.session = w.to_string();
        session.setup.capabilities = json!({"elicitation":{"form":{}}});
        session.ask_broker.attach_with_updates();
        // Both workers and every successor use the same client prompt ID.
        session.request_id = Some(json!(7));
        session.streaming = true;
        self.workers[w] = Some(session);
    }
    fn register(&mut self, k: usize) {
        let worker = self.workers[owner(k)].as_mut().unwrap();
        let (notice, wait) = if self.kind == Kind::Inner {
            // The runtime asks the host policy of the worker for each nested
            // call of an `exec` call. The identity of the nested call is
            // `<exec call id>.<number>`.
            let policy = sawyer_agent::host_approval::configuration(
                ["write".to_owned()].into(),
                worker.approvals.ask(),
            );
            let identity = fixtures::identity(
                &policy.policy_revision,
                Some("same-call"),
                "same-call.1",
                "write",
                json!({"path":k.to_string()}),
            );
            let mut wait = async move {
                let decision = fixtures::decide(&policy, &identity).await;
                matches!(decision, AuthorizationDecision::Allow { .. })
            }
            .boxed();
            assert!(wait.as_mut().now_or_never().is_none());
            (
                Notice::Permission(worker.approval_events.try_recv().unwrap()),
                wait,
            )
        } else if self.kind == Kind::Form {
            use sawyer_tools::{ask_user::AskUserTool, AgentTool, NativeEnv};
            let tool = AskUserTool::local(
                worker.ask_broker.clone(),
                Arc::new(NativeEnv::new(self.dir.path())),
            );
            let (tx, mut rx) = futures::channel::mpsc::unbounded();
            let mut wait = async move {
                let args =
                    json!({"questions":[{"id":"scope","kind":"text","prompt":"Which scope?"}]});
                let result = tool
                    .execute("same-call", args, None, Some(tx))
                    .await
                    .unwrap();
                result.details["cancelled"] == false
            }
            .boxed();
            assert!(wait.as_mut().now_or_never().is_none());
            (Notice::Form(rx.try_recv().unwrap().details), wait)
        } else {
            let wait = worker.approvals.ask()(ApprovalRequest {
                tool_call_id: "same-call".into(),
                tool_name: "write".into(),
                arguments: json!({"path":k.to_string()}),
                parent: None,
            });
            (
                Notice::Permission(worker.approval_events.try_recv().unwrap()),
                wait.map(|ans| ans == ApprovalAnswer::Allow).boxed(),
            )
        };
        self.calls[k] = Call {
            notice: Some(notice),
            wait: Some(wait),
            ..Default::default()
        };
    }
    fn publish(&mut self, k: usize) {
        let notice = self.calls[k].notice.take().unwrap();
        let Some(worker) = self.workers[owner(k)].as_mut() else {
            return;
        };
        worker.out.clear();
        match notice {
            Notice::Permission(r) => self.runtime.block_on(worker.permission(r)),
            Notice::Form(v) => self.runtime.block_on(worker.question(
                "same-call",
                v["questionTicket"].as_str().unwrap(),
                &v["questionsReady"],
            )),
        }
        if worker.out.is_empty() {
            return;
        }
        // The question is the last message. Before the question about a
        // nested call, the worker sends the `tool_call` of the parent call
        // and of the nested call, one time for each call.
        let mut frames: Vec<Value> = serde_json::Deserializer::from_slice(&worker.out)
            .into_iter::<Value>()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        let frame = frames.pop().unwrap();
        assert!(frames.is_empty() || self.kind == Kind::Inner, "{frames:?}");
        for row in &frames {
            let update = &row["params"]["update"];
            assert_eq!(update["sessionUpdate"], "tool_call", "{row}");
            let id = update["toolCallId"].as_str();
            assert!(matches!(id, Some("same-call" | "same-call.1")), "{row}");
        }
        assert_eq!(frame["params"]["sessionId"], worker.setup.session);
        match self.kind {
            Kind::Form => {
                assert_eq!(frame["method"], "elicitation/create");
                assert_eq!(frame["params"]["toolCallId"], "same-call");
            }
            Kind::Permission | Kind::Inner => {
                let id = if self.kind == Kind::Inner {
                    "same-call.1"
                } else {
                    "same-call"
                };
                assert_eq!(frame["method"], "session/request_permission");
                assert_eq!(frame["params"]["toolCall"]["toolCallId"], id);
            }
        }
        assert!(self
            .calls
            .iter()
            .all(|c| c.wire_id.as_ref() != Some(&frame["id"])));
        self.routes.publish(&worker.setup.session, &frame);
        self.calls[k].wire_id = Some(frame["id"].clone());
    }
    fn reply(&mut self, k: usize, choice: &str) {
        let id = self
            .calls
            .get(k)
            .and_then(|c| c.wire_id.clone())
            .unwrap_or(json!(7));
        let mut frame = json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"selected","optionId":if choice=="deny"{"deny"}else{"allow"}}}});
        if self.kind == Kind::Form {
            frame["result"] = json!({"action":if choice=="deny"{"decline"}else{"accept"},"content":{"scope":"local"}});
        }
        if choice == "error" {
            frame["error"] = json!({"code":-1,"message":"no answer"});
        }
        if let Some(destination) = self.routes.take(&frame) {
            let w = destination.parse::<usize>().unwrap();
            let worker = self.workers[w]
                .as_mut()
                .expect("no reply may reach a closed worker");
            assert!(self
                .runtime
                .block_on(worker.decode(&frame.to_string()))
                .is_none());
        }
    }
    fn stop(&mut self, w: usize, how: &str) {
        let worker = self.workers[w].as_mut().unwrap();
        worker.cancel_callbacks();
        if how == "closed" {
            self.routes.retire(&worker.setup.session);
            self.workers[w] = None;
        }
    }
    fn restart(&mut self, w: usize) {
        if let Some(worker) = &mut self.workers[w] {
            self.runtime.block_on(worker.finish_turn(End::Success));
            worker.request_id = Some(json!(7));
            worker.stop = "end_turn";
            worker.streaming = true;
        } else {
            self.open(w);
        }
    }
    fn poll_calls(&mut self) {
        for c in &mut self.calls {
            if let Some(f) = &mut c.wait {
                match f.as_mut().now_or_never() {
                    None => c.result = 1,
                    Some(answer) => {
                        c.result = if answer { 2 } else { 3 };
                        c.wait = None;
                    }
                }
            }
        }
    }
}
#[derive(Debug, PartialEq, Deserialize)]
struct Observation {
    result: [u8; 3],
    emitted: [u8; 3],
    local: [u8; 3],
    phase: [String; 2],
}
impl State<Replay> for Observation {
    fn from_driver(d: &Replay) -> Result<Self> {
        Ok(Self {
            result: std::array::from_fn(|k| d.calls[k].result),
            emitted: std::array::from_fn(|k| u8::from(d.calls[k].wire_id.is_some())),
            local: std::array::from_fn(|k| {
                u8::from(
                    d.calls[k]
                        .wire_id
                        .as_ref()
                        .and_then(Value::as_str)
                        .is_some_and(|id| {
                            d.workers[owner(k)]
                                .as_ref()
                                .is_some_and(|w| w.callbacks.contains_key(id))
                        }),
                )
            }),
            phase: std::array::from_fn(|w| {
                match &d.workers[w] {
                    None => "closed",
                    Some(s) if s.stop == "cancelled" => "cancel",
                    Some(_) => "live",
                }
                .into()
            }),
        })
    }
}
impl Driver for Replay {
    type State = Observation;
    fn config() -> Config {
        Config {
            state: &["acp_callbacks_trace::acp_callback_protocol::s"],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        let k = usize::deserialize(
            step.nondet_picks
                .get("k")
                .expect("ticket or worker")
                .clone(),
        )?;
        let arg = String::deserialize(
            step.nondet_picks
                .get("arg")
                .expect("action parameter")
                .clone(),
        )?;
        match step.action_taken.as_str() {
            "Begin" => (),
            "Register" => self.register(k),
            "Publish" => self.publish(k),
            "Abandon" => {
                drop(self.calls[k].wait.take().unwrap());
                self.calls[k].result = 4;
            }
            "Reply" => self.reply(k, &arg),
            "Stop" => self.stop(k, &arg),
            "Restart" => self.restart(k),
            action => panic!("unknown trace action: {action}"),
        }
        self.poll_calls();
        Ok(())
    }
}
macro_rules! trace {($name:ident,$case:literal,$kind:ident)=>{
    #[quint_test(spec="../../specs/agent-runtime/acp_callbacks.qnt",main="acp_callbacks_trace",test=$case,max_samples=1)]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn $name()->impl Driver{Replay::new(Kind::$kind)}
};}
trace!(quint_acp_callbacks_cross, "crossTest", Permission);
trace!(quint_acp_callbacks_alias, "aliasTest", Permission);
trace!(quint_acp_callbacks_cancel, "cancelTest", Permission);
trace!(quint_acp_callbacks_close, "closeTest", Permission);
trace!(quint_acp_callbacks_queued, "queuedTest", Permission);
trace!(quint_acp_callbacks_form_cross, "crossTest", Form);
trace!(quint_acp_callbacks_form_alias, "aliasTest", Form);
trace!(quint_acp_callbacks_form_cancel, "cancelTest", Form);
trace!(quint_acp_callbacks_form_close, "closeTest", Form);
trace!(quint_acp_callbacks_form_queued, "queuedTest", Form);
trace!(quint_acp_callbacks_inner_cross, "crossTest", Inner);
trace!(quint_acp_callbacks_inner_alias, "aliasTest", Inner);
trace!(quint_acp_callbacks_inner_cancel, "cancelTest", Inner);
trace!(quint_acp_callbacks_inner_close, "closeTest", Inner);
trace!(quint_acp_callbacks_inner_queued, "queuedTest", Inner);
