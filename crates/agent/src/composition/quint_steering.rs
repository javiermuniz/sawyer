//! Replay admission, tool cancellation and the next prompt on one live
//! composition. Compare the durable receipt after each boundary.
use super::*;
use quint_connect::{quint_run, switch, Driver, Result, State, Step};
use serde::Deserialize;

struct Steering {
    session: Composition,
    provider: Arc<host::Provider>,
    stream: Option<RunStream>,
    receipt: Option<Receipt>,
    first: u64,
}

impl Steering {
    fn new() -> Self {
        let session = open();
        let provider = Arc::new(host::Provider::default());
        let mut stream = start(&session, &provider, "original");
        while provider.requests.lock().unwrap().is_empty() {
            block_on(stream.next()).expect("first provider request");
        }
        let first = session.0.runtime.snapshot_shared().unwrap().run;
        Self {
            session,
            provider,
            stream: Some(stream),
            first,
            receipt: None,
        }
    }

    fn submit(&mut self, control: RunControl) {
        self.receipt = Some(
            self.stream
                .as_mut()
                .unwrap()
                .submit_control(control)
                .unwrap(),
        );
    }

    fn finish(&mut self) {
        block_on(self.stream.take().unwrap().collect::<Vec<_>>());
    }
}

#[derive(Deserialize, PartialEq, Debug)]
struct Seen {
    current: u64,
    target: u64,
    disposition: String,
}

impl State<Steering> for Seen {
    fn from_driver(d: &Steering) -> Result<Self> {
        let cp = d.session.0.runtime.snapshot_shared()?;
        let record = d
            .receipt
            .as_ref()
            .map(|receipt| cp.controls.iter().find(|c| c.id == receipt.id).unwrap());
        let disposition = match record {
            None => "none",
            Some(c) if c.closed => "closed",
            Some(c) if c.applied => "applied",
            Some(_) => "pending",
        };
        Ok(Self {
            current: cp.run - d.first + 1,
            target: record.map_or(0, |c| c.run - d.first + 1),
            disposition: disposition.to_owned(),
        })
    }
}

impl Driver for Steering {
    type State = Seen;

    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            init => { *self = Self::new(); },
            ChatSteer => { self.submit(RunControl::SteerCurrent(prompt("redirect"))); },
            OrdinarySteer => { self.submit(RunControl::Steer(prompt("redirect"))); },
            Stop => {
                self.stream.as_mut().unwrap().submit_control(RunControl::Abort).unwrap();
                self.finish();
            },
            Finish => { self.finish(); },
            Next => {
                let StartOutcome::Started { stream, .. } = start_native(
                    &self.session, prompt("next"), HeldAction::Drop,
                    host::configuration(self.provider.clone())
                ).unwrap() else { panic!("expected successor") };
                block_on(stream.collect::<Vec<_>>());
            },
            Done => {},
        })
    }
}

#[quint_run(
    spec = "../../specs/agent-runtime/steering.qnt",
    step = "stopRace",
    max_steps = 3,
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_chat_steering_stop_before_apply() -> impl Driver {
    Steering::new()
}

#[quint_run(
    spec = "../../specs/agent-runtime/steering.qnt",
    max_samples = 24,
    max_steps = 5
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_chat_steering_lifetime() -> impl Driver {
    Steering::new()
}
