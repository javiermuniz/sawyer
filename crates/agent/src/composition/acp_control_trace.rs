//! Compare the kernel image, the stream's signal and the public admission result
//! with the model after each step. The ACP request kind is an input to the trace.
use super::*;
use quint_connect::{quint_test, switch, Config, Driver, Result, State, Step};
use serde::Deserialize;

struct Replay {
    session: Composition,
    provider: Arc<host::Provider>,
    stream: RunStream,
    previous: Option<RunStream>,
    captured_run: Option<u64>,
    control: Option<RunControl>,
    submitted:
        Option<std::result::Result<Option<Receipt>, crate::native_admission::NativeAdmissionError>>,
    // The initial prompt is also a SESSION_INPUT. Exclude it and the successor
    // prompt when looking for an unexpected write through a stale stream.
    prompts: Vec<Id>,
    // The lane's own cancel request raised the signal of its stream. The
    // model counts only the signal of the one command.
    lane_cancelled: bool,
}
impl Replay {
    fn new() -> Self {
        let session = open();
        let provider = Arc::new(host::Provider::default());
        let stream = start(&session, &provider, "initial");
        let cp = session.0.runtime.snapshot_shared().unwrap();
        let prompts = vec![cp.controls.last().unwrap().id.clone()];
        Self {
            session,
            provider,
            stream,
            previous: None,
            captured_run: None,
            control: None,
            submitted: None,
            prompts,
            lane_cancelled: false,
        }
    }

    fn advance(&mut self, phase: &str) {
        match phase {
            // A cancel request with no terminal commit: the stream is not polled.
            "cancelling" => {
                let cancel = self.stream.submit_control(RunControl::Abort).unwrap();
                assert!(!cancel.closed);
                self.prompts.push(cancel.id);
                self.lane_cancelled = true;
            }
            "terminal" => loop {
                let event = block_on(self.stream.next()).expect("terminal commit");
                assert!(!matches!(event, AgentEvent::AgentEnd { .. }));
                if matches!(
                    self.session.0.runtime.snapshot_shared().unwrap().phase,
                    Phase::Terminal(_)
                ) {
                    break;
                }
            },
            "released" => {
                let events = block_on(self.stream.by_ref().collect::<Vec<_>>());
                assert!(events
                    .iter()
                    .any(|e| matches!(e, AgentEvent::AgentEnd { .. })));
            }
            "running" => {
                let next = start(&self.session, &self.provider, "successor");
                self.previous = Some(std::mem::replace(&mut self.stream, next));
                self.prompts.push(
                    self.session
                        .0
                        .runtime
                        .snapshot_shared()
                        .unwrap()
                        .controls
                        .last()
                        .unwrap()
                        .id
                        .clone(),
                );
            }
            _ => panic!("unknown transition"),
        }
    }
}

#[derive(Debug, PartialEq, Deserialize)]
struct Lane {
    #[serde(rename = "runId")]
    run: u64,
    phase: String,
}
#[derive(Debug, PartialEq, Deserialize)]
struct Record {
    #[serde(rename = "runId")]
    run: u64,
    closed: bool,
}
#[derive(Debug, PartialEq, Deserialize)]
struct Observation {
    #[serde(rename = "acp_controls_trace::acp_controls_protocol::lane")]
    lane: Lane,
    #[serde(rename = "acp_controls_trace::acp_controls_protocol::record")]
    record: Record,
    #[serde(rename = "acp_controls_trace::acp_controls_protocol::acknowledged")]
    acknowledged: bool,
    #[serde(rename = "acp_controls_trace::acp_controls_protocol::signalled")]
    signalled: u64,
}
impl State<Replay> for Observation {
    fn from_driver(d: &Replay) -> Result<Self> {
        let cp = d.session.0.runtime.snapshot_shared()?;
        let active = d.stream.completion().read() == Completion::NotFinished;
        let phase = match (&cp.phase, active) {
            (_, false) => "released",
            (Phase::Terminal(_), true) => "terminal",
            // The cancel of the one command leaves the lane of the model as it is.
            _ if d.lane_cancelled && cp.cancel_requested => "cancelling",
            _ => "running",
        };
        let mut saved = cp.controls.iter().filter(|c| {
            c.principal == crate::provenance::SESSION_INPUT && !d.prompts.contains(&c.id)
        });
        let record = saved.next().map_or(
            Record {
                run: 0,
                closed: false,
            },
            |c| Record {
                run: c.run,
                closed: c.closed,
            },
        );
        assert!(saved.next().is_none());
        let signalled = if d.lane_cancelled {
            assert!(d.stream.signal.aborted() || d.previous.is_some());
            0
        } else if d.stream.signal.aborted() {
            cp.run
        } else if d.previous.as_ref().is_some_and(|s| s.signal.aborted()) {
            d.captured_run.expect("captured ticket")
        } else {
            0
        };
        Ok(Self {
            lane: Lane {
                run: cp.run,
                phase: phase.into(),
            },
            record,
            acknowledged: d.submitted.as_ref().is_some_and(|res| res.is_ok()),
            signalled,
        })
    }
}
impl Driver for Replay {
    type State = Observation;
    fn config() -> Config {
        Config {
            state: &[],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            Begin => {},
            Choose(argument:String) => {
                self.captured_run = (self.stream.completion().read() == Completion::NotFinished)
                    .then_some(self.session.0.runtime.snapshot_shared()?.run);
                self.control = Some(match argument.as_str() {
                    "steer"=>RunControl::Steer(prompt("steer")),
                    "steer_current"=>RunControl::SteerCurrent(prompt("steer current")),
                    "follow_up"=>RunControl::FollowUp(prompt("follow")),
                    "abort"=>RunControl::Abort,
                    _=>panic!("unknown control"),
                });
            },
            Advance(argument:String) => self.advance(&argument),
            Send => {
                let command = self.control.take().expect("captured command");
                self.submitted = Some(if self.captured_run.is_some() {
                    self.previous.as_mut().unwrap_or(&mut self.stream).submit_control(command).map(Some)
                } else {
                    self.session.submit_idle_control(command)
                });
            },
        })
    }
}
macro_rules! connected {
    ($name:ident,$trace:literal) => {
        #[quint_test(spec="../../specs/agent-runtime/acp_controls.qnt",main="acp_controls_trace",test=$trace,max_samples=1)]
        #[ignore = "needs the quint CLI; run by ci.yml"]
        fn $name()->impl Driver {Replay::new()}
    };
}
connected!(quint_sawyer_acp_late_steer, "steerTest");
connected!(quint_sawyer_acp_late_follow_up, "followTest");
connected!(quint_sawyer_acp_closed_abort, "closedTest");
connected!(quint_sawyer_acp_live_abort, "cancelTest");
connected!(quint_sawyer_acp_old_stream, "staleTest");
connected!(quint_sawyer_acp_idle_follow, "idleFollowTest");
connected!(quint_sawyer_acp_idle_abort, "idleAbortTest");
connected!(quint_sawyer_acp_idle_busy, "busyIdleTest");
connected!(quint_sawyer_acp_current_steer, "currentSteerTest");
connected!(quint_sawyer_acp_current_terminal, "currentTerminalTest");
connected!(quint_sawyer_acp_current_cancelling, "currentCancellingTest");
connected!(quint_sawyer_acp_current_idle, "currentIdleTest");
connected!(quint_sawyer_acp_current_old_stream, "currentStaleTest");
