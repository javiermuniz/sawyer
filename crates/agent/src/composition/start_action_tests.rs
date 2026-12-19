//! Admission/claim connection. Test threads pause at read-only boundaries of
//! one real start; no checkpoint, gate, receipt or ticket is installed by hand.
use super::*;
use quint_connect::quint_run;

struct StartReplay {
    real: PrefixDriver,
    entered: Option<mpsc::Receiver<probe::Observation>>,
    latest: i64,
    selected: i64,
    choice: Option<&'static str>,
    receipt_observed: Option<Receipt>,
    claimed: Option<u64>,
    no_input: Option<Completion>,
}
impl StartReplay {
    fn new() -> Self {
        Self {
            real: PrefixDriver::new(),
            entered: None,
            latest: 0,
            selected: 0,
            choice: None,
            receipt_observed: None,
            claimed: None,
            no_input: None,
        }
    }
    fn init(&mut self) {
        self.real.build(Prefix::ReadyUnknown);
        self.entered = None;
        self.latest = 0;
        self.selected = 0;
        self.choice = None;
        self.receipt_observed = None;
        self.claimed = None;
        self.no_input = None;
    }
    fn no_input(&mut self) {
        let session = self.real.session.as_ref().unwrap();
        let before = session.0.runtime.snapshot_shared().unwrap();
        let completion = session.no_input().unwrap();
        assert_eq!(
            completion,
            Completion::NotStarted(SuccessorBlock::UnresolvedTools)
        );
        assert_eq!(*before, *session.0.runtime.snapshot_shared().unwrap());
        self.no_input = Some(completion);
    }
    fn begin(&mut self, choice: &'static str) {
        self.choice = Some(choice);
        self.selected = self.latest;
        let session = self.real.session.as_ref().unwrap().clone();
        let input = AdmittedControl {
            id: Id("n0".into()),
            lane: Id("composition".into()),
            scope: "fixture".into(),
            principal: "person".into(),
            kind: ControlKind::Steer(fixture::user("n0")),
        };
        let provider = Arc::new(host::Provider::default());
        let configuration = host::configuration(provider.clone());
        if choice != "send" {
            let before = session.0.runtime.snapshot_shared().unwrap();
            let result = session.start(
                input,
                if choice == "none" {
                    HeldChoice::None
                } else {
                    HeldChoice::Drop(vec![])
                },
                configuration,
            );
            assert!(matches!(
                (choice, result),
                ("none", Err(Error::Held)) | ("drop", Err(Error::Unknown))
            ));
            assert_eq!(*before, *session.0.runtime.snapshot_shared().unwrap());
            assert!(provider.requests.lock().unwrap().is_empty());
            return;
        }
        let (send, entered) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        self.real.release = Some(release);
        self.entered = Some(entered);
        let trace = self.real.trace.clone();
        self.real.worker = Some(std::thread::spawn(move || {
            trace.with_observer(
                move |view| {
                    send.send(view).unwrap();
                    match wait.recv_timeout(Duration::from_secs(30)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => panic!("start trace timed out"),
                    }
                },
                || {
                    session
                        .start(input, HeldChoice::Send, configuration)
                        .unwrap()
                },
            )
        }));
        self.wait_at(probe::Point::StartValidated);
    }
    fn wait_at(&mut self, point: probe::Point) {
        let observation = self
            .entered
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        assert_eq!(observation.point, point);
        // Snapshot equality checks the actual published transaction as well as
        // the barrier's field source. No gate lock is needed for this read.
        assert_eq!(
            observation.checkpoint,
            self.real
                .session
                .as_ref()
                .unwrap()
                .0
                .runtime
                .snapshot_shared()
                .unwrap()
        );
        if point == probe::Point::OwnerClaimed {
            assert!(observation.checkpoint.owner_active);
            assert!(self.claimed.replace(observation.next_ticket).is_none());
        }
        self.real.barrier = Some(observation);
    }
    fn advance(&mut self, point: probe::Point) {
        self.real.release.as_ref().unwrap().send(()).unwrap();
        self.wait_at(point);
    }
    fn receipt(&mut self) {
        let view = self.real.barrier.as_ref().unwrap();
        assert_eq!(view.point, probe::Point::AdmissionCommitted);
        let receipt = view.receipt.as_ref().expect("real transaction receipt");
        assert_eq!(receipt.id.0, "n0");
        let record = view
            .checkpoint
            .controls
            .iter()
            .find(|c| c.id == receipt.id)
            .unwrap();
        assert_eq!(record.admission_run, receipt.admission_run);
        assert_eq!(record.sequence, receipt.sequence);
        self.receipt_observed = Some(receipt.clone());
    }
    fn publish(&mut self) {
        self.real.release.as_ref().unwrap().send(()).unwrap();
        let StartOutcome::Started {
            receipt,
            stream,
            completion,
        } = self.real.worker.take().unwrap().join().unwrap()
        else {
            panic!("Started")
        };
        assert_eq!(receipt, *self.receipt_observed.as_ref().unwrap());
        assert_eq!(completion.read(), Completion::NotFinished);
        self.real.barrier = None;
        self.real.release = None;
        self.real.stream = Some(stream);
    }
}
impl State<StartReplay> for Image {
    fn from_driver(d: &StartReplay) -> Result<Self> {
        let session = d.real.session.as_ref().unwrap();
        let cp = match &d.real.barrier {
            Some(view) => view.checkpoint.clone(),
            None => session.0.runtime.snapshot_shared()?,
        };
        let (phase, captured, counter) = match &d.real.barrier {
            Some(view) => (view.phase, view.held.clone(), view.next_ticket),
            None => {
                let gate = session.0.gate()?;
                (gate.phase, gate.held.clone(), gate.next_ticket)
            }
        };
        let mut image = Image::unopened(&cp, true);
        image.settled = true;
        image.outcome = "cancelled".into(); // actual terminal at the successful open
        image.report_returned = d.real.report.is_some();
        assert_eq!(d.real.report.as_ref().unwrap().unknown.len(), 1);
        image.report = BTreeSet::from([0]);
        image.held = cp
            .controls
            .iter()
            .filter(|c| captured.contains_key(&c.id) && !c.applied && !c.closed)
            .filter_map(|c| bounded_id(&c.id))
            .collect();
        image.latest = d.latest;
        image.selected = d.selected;
        if let Some(completion) = &d.no_input {
            assert_eq!(
                completion,
                &Completion::NotStarted(SuccessorBlock::UnresolvedTools)
            );
            if matches!(cp.phase, Phase::Terminal(_)) {
                image.status = "not_started".into();
            }
            image.published = d.real.barrier.is_none() && phase == GatePhase::Ready;
        }
        if let Some(choice) = d.choice {
            image.choice = choice.into();
            image.request = 2;
        }
        image.stage = match &d.real.barrier {
            Some(view) => match view.point {
                probe::Point::StartValidated => "preparing",
                probe::Point::AdmissionCommitted if d.receipt_observed.is_some() => "claim_start",
                probe::Point::AdmissionCommitted => "admitted",
                probe::Point::OwnerClaimed => "configure",
                probe::Point::SuccessorConfigured => "publish",
                probe::Point::UnknownObserved
                | probe::Point::InternalCancelCommitted
                | probe::Point::SignalSent => panic!("unpolled start"),
            },
            None => match phase {
                GatePhase::Ready => "ready",
                GatePhase::Running(_) => "running",
                _ => panic!("successful start"),
            },
        }
        .into();
        if cp.controls.iter().any(|c| c.id.0 == "n0") {
            image.after_close.insert(2);
            image.released = captured.keys().filter_map(bounded_id).collect();
        }
        if let Some(ticket) = d.claimed {
            image.active = ticket.try_into()?;
            image.owners.insert(image.active);
            // Successful claim reserves this counter value before publication
            // increments the gate counter. This is the observed claim identity.
            image.next_ticket = (ticket + 1).try_into()?;
        } else {
            image.next_ticket = counter.try_into()?;
        }
        if d.real.stream.is_some() {
            image.streams.insert(image.active);
        }
        Ok(image)
    }
}
impl Driver for StartReplay {
    type State = Image;
    fn config() -> Config {
        Config {
            state: &["session_composition_start_trace::session_composition_protocol::k"],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            initReadyUnknown => self.init(),
            NoInput => self.no_input(),
            BeginNone => self.begin("none"),
            BeginDrop => self.begin("drop"),
            BeginSend => self.begin("send"),
            CommitAdmission => self.advance(probe::Point::AdmissionCommitted),
            DeliverReceipt => self.receipt(),
            ClaimStart => self.advance(probe::Point::OwnerClaimed),
            ConfigureSuccessor => self.advance(probe::Point::SuccessorConfigured),
            PublishStream => self.publish(),
            SelectZero => self.latest=0,
            SelectOne => self.latest=1,
        })
    }
}
#[quint_test(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_start_trace",
    test = "refine_startTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_start_actions_fixed() -> impl Driver {
    StartReplay::new()
}
#[quint_run(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_start_trace",
    init = "traceInit",
    step = "traceStep",
    max_samples = 32,
    max_steps = 20
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_start_actions() -> impl Driver {
    StartReplay::new()
}
