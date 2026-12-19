//! Match every step against one real on-disk session. CloseOpen drops all
//! handles before opening the same identity; the first stream is unpolled.
use super::*;
use crate::native_configuration::NativeRunSettings;
use crate::native_session::{self, OpenedSession, SessionMode};
use quint_connect::{quint_test, switch, Config, Driver, Result, State, Step};
use serde::Deserialize;

struct Replay {
    root: tempfile::TempDir,
    session: Option<OpenedSession>,
    provider: Arc<host::Provider>,
    active: Option<RunStream>,
    // Count successful calls seen by the client, including before a reopen.
    starts: usize,
}

impl Replay {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            session: None,
            provider: Default::default(),
            active: None,
            starts: 0,
        }
    }

    fn open(&mut self) -> Result {
        let settings = NativeRunSettings::new(8, 1)?;
        self.session = Some(block_on(native_session::open(
            self.root.path(),
            std::path::Path::new("/work"),
            SessionMode::Resume("interactive-trace".into()),
            &settings,
        ))?);
        Ok(())
    }

    fn session(&self) -> &Composition {
        &self.session.as_ref().unwrap().composition
    }
}

#[derive(Debug, Deserialize, PartialEq)]
struct View {
    phase: String,
    saved: usize,
    pending: usize,
    held: usize,
    claims: usize,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Observed {
    #[serde(rename = "interactive_queue_trace::interactive_queue_protocol::state")]
    state: View,
}
impl State<Replay> for Observed {
    fn from_driver(d: &Replay) -> Result<Self> {
        let image = d.session().0.runtime.snapshot_shared()?;
        let prompts = image
            .controls
            .iter()
            .filter(|c| matches!(c.kind, ControlKind::FollowUp(_)));
        Ok(Self {
            state: View {
                phase: if image.owner_active {
                    "running"
                } else {
                    "ready"
                }
                .into(),
                pending: prompts.clone().filter(|c| !c.applied && !c.closed).count(),
                saved: prompts.count(),
                held: d.session().held_listing()?.count(),
                claims: d.starts,
            },
        })
    }
}
impl Driver for Replay {
    type State = Observed;
    fn config() -> Config {
        Config {
            state: &[],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            Begin => self.open()?,
            Queue => { self.session().submit_idle_control(RunControl::FollowUp(prompt("queued")))?; },
            Start => {
                match self.session().start_pending(host::configuration(self.provider.clone())) {
                    Ok(PendingStart::Started(run)) => {
                        assert!(self.active.replace(run).is_none());
                        self.starts += 1;
                    }
                    Err(Error::Held | Error::Runtime(sawyer_runtime::protocol::Error::Busy)) |
                    Ok(PendingStart::NotStarted(Completion::NotStarted(SuccessorBlock::NoPendingMessage))) => {},
                    _ => panic!("unexpected start result"),
                }
            },
            DropSaved => self.session().drop_held()?,
            SendSaved => {
                let run = match self.session().send_held(host::configuration(self.provider.clone()))? {
                    PendingStart::Started(run) => run,
                    PendingStart::NotStarted(reason) => panic!("explicit Send refused after {} claims: {reason:?}", self.starts),
                };
                assert!(self.active.replace(run).is_none());
                self.starts += 1;
            },
            Drain => { block_on(self.active.take().unwrap().collect::<Vec<_>>()); },
            CloseOpen => {
                self.active = None;
                self.session = None;
                self.open()?;
            },
        })
    }
}

#[quint_test(
    spec = "../../specs/agent-runtime/interactive_queue.qnt",
    main = "interactive_queue_trace",
    test = "explicitTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_interactive_queue_resume() -> impl Driver {
    Replay::new()
}

#[quint_test(
    spec = "../../specs/agent-runtime/interactive_queue.qnt",
    main = "interactive_queue_trace",
    test = "interruptedTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_interactive_queue_reopen() -> impl Driver {
    Replay::new()
}

#[quint_test(
    spec = "../../specs/agent-runtime/interactive_queue.qnt",
    main = "interactive_queue_trace",
    test = "dialogDropTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_interactive_dialog_drop() -> impl Driver {
    Replay::new()
}

#[quint_test(
    spec = "../../specs/agent-runtime/interactive_queue.qnt",
    main = "interactive_queue_trace",
    test = "dialogSendTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_interactive_dialog_send() -> impl Driver {
    Replay::new()
}
