//! Unknown-result action connection with actual provider/tool futures. Native
//! storage commits Cancel before the captured cooperative signal is observed.
use super::*;
use sawyer_runtime_interfaces::AbortSignal;

struct UnknownReplay {
    real: PrefixDriver,
    external: Option<tools::Inputs>,
    signal: Option<AbortSignal>,
    ticket: Option<u64>,
    sibling: bool,
    cooperative: bool,
    unknown_seen: bool,
    entered: Option<mpsc::Receiver<probe::Observation>>,
    resume: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<RunStream>>,
}
impl UnknownReplay {
    fn new() -> Self {
        Self {
            real: PrefixDriver::new(),
            external: None,
            signal: None,
            ticket: None,
            sibling: false,
            cooperative: true,
            unknown_seen: false,
            entered: None,
            resume: None,
            worker: None,
        }
    }
    fn join_worker(&mut self) {
        self.resume = None;
        if let Some(worker) = self.worker.take() {
            self.real.stream = Some(worker.join().unwrap());
        }
        self.entered = None;
        self.real.barrier = None;
    }
    fn init(&mut self, sibling: bool, cooperative: bool) {
        self.join_worker();
        let external = tools::Inputs::new(sibling, cooperative);
        let configuration = external.configure(host::configuration(external.provider.clone()));
        self.signal = None;
        self.real
            .build_with_configuration(Prefix::Unpolled, configuration);
        let GatePhase::Running(ticket) =
            self.real.session.as_ref().unwrap().0.gate().unwrap().phase
        else {
            panic!("claim")
        };
        self.ticket = Some(ticket);
        self.sibling = sibling;
        self.cooperative = cooperative;
        self.unknown_seen = false;
        self.external = Some(external);
    }
    fn poll(&mut self) {
        let stream = self.real.stream.as_mut().unwrap();
        while let Some(event) = stream.next().now_or_never() {
            assert!(event.is_some());
        }
        assert_eq!(
            self.external
                .as_ref()
                .unwrap()
                .tool
                .calls
                .lock()
                .unwrap()
                .len(),
            if self.sibling { 2 } else { 1 }
        );
        self.signal = Some(self.external.as_ref().unwrap().tool.signals.lock().unwrap()[0].clone());
        assert!(!self.signal.as_ref().unwrap().aborted());
    }
    fn unknown(&mut self) {
        self.external.as_mut().unwrap().lose_unknown();
        let mut stream = self.real.stream.take().unwrap();
        let (send, entered) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        self.entered = Some(entered);
        self.resume = Some(resume);
        let trace = self.real.trace.clone();
        self.worker = Some(std::thread::spawn(move || {
            trace.with_observer(
                move |view| {
                    send.send(view).unwrap();
                    match wait.recv_timeout(Duration::from_secs(30)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => panic!("unknown trace timed out"),
                    }
                },
                || {
                    block_on(async {
                        loop {
                            if matches!(
                                stream.next().await.expect("recovery notice"),
                                sawyer_runtime_host::AgentEvent::ToolRecoveryRequired { .. }
                            ) {
                                break;
                            }
                        }
                    });
                    stream
                },
            )
        }));
        self.wait_at(probe::Point::UnknownObserved);
        self.unknown_seen = true;
    }
    fn wait_at(&mut self, point: probe::Point) {
        let view = self
            .entered
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        assert_eq!(view.point, point);
        self.real.barrier = Some(view);
    }
    fn advance(&mut self, point: probe::Point) {
        self.resume.as_ref().unwrap().send(()).unwrap();
        self.wait_at(point);
    }
    fn cooperate(&mut self) {
        self.join_worker();
        block_on(async {
            loop {
                let event = self
                    .real
                    .stream
                    .as_mut()
                    .unwrap()
                    .next()
                    .await
                    .expect("sibling final");
                if matches!(event,sawyer_runtime_host::AgentEvent::ToolExecutionEnd {ref tool_call_id,..} if tool_call_id=="sibling")
                {
                    break;
                }
            }
        });
        let cp = self
            .real
            .session
            .as_ref()
            .unwrap()
            .0
            .runtime
            .snapshot_shared()
            .unwrap();
        assert!(cp
            .tools
            .iter()
            .any(|t| t.call.id.0 == "sibling" && matches!(t.state, ToolState::Done(_))));
    }
    fn late_sibling(&mut self) {
        self.external.as_mut().unwrap().finish_sibling();
        self.cooperate();
    }
    fn wait_sibling(&mut self) {
        self.join_worker();
        let stream = self.real.stream.as_mut().unwrap();
        while let Some(event) = stream.next().now_or_never() {
            assert!(event.is_some(), "uncooperative sibling is still pending");
        }
        assert_eq!(stream.completion().read(), Completion::NotFinished);
    }
    fn finish(&mut self) {
        self.join_worker();
        block_on(async {
            loop {
                if matches!(
                    self.real
                        .stream
                        .as_mut()
                        .unwrap()
                        .next()
                        .await
                        .expect("AgentEnd"),
                    sawyer_runtime_host::AgentEvent::AgentEnd { .. }
                ) {
                    break;
                }
            }
        });
    }
}
impl Drop for UnknownReplay {
    fn drop(&mut self) {
        self.join_worker();
    }
}
impl State<UnknownReplay> for Image {
    fn from_driver(d: &UnknownReplay) -> Result<Self> {
        let session = d.real.session.as_ref().unwrap();
        let cp = match &d.real.barrier {
            Some(view) => view.checkpoint.clone(),
            None => session.0.runtime.snapshot_shared()?,
        };
        let (phase, counter, captured) = match &d.real.barrier {
            Some(view) => (view.phase, view.next_ticket, view.held.clone()),
            None => {
                let gate = session.0.gate()?;
                (gate.phase, gate.next_ticket, gate.held.clone())
            }
        };
        let mut image = Image::unopened(&cp, true);
        // Running is prospective uncertainty only in an unopened crash image.
        // This instance owns its live runner; only a committed Uncertain record
        // represents an unknown outcome here.
        image.unknown = cp
            .tools
            .iter()
            .any(|t| matches!(t.state, ToolState::Uncertain { .. }));
        image.stage = if image.terminal {
            "finished"
        } else {
            "running"
        }
        .into();
        image.settled = true;
        image.report_returned = true;
        image.choice = "send".into();
        image.request = 2;
        image.released = BTreeSet::from([0, 1]);
        image.after_close = if image.terminal {
            BTreeSet::new()
        } else {
            BTreeSet::from([2])
        };
        image.held = cp
            .controls
            .iter()
            .filter(|c| captured.contains_key(&c.id) && !c.applied && !c.closed)
            .filter_map(|c| bounded_id(&c.id))
            .collect();
        if matches!(cp.phase, Phase::Terminal(Terminal::Cancelled)) {
            image.outcome = "cancelled".into();
        }
        let GatePhase::Running(ticket) = phase else {
            panic!("live stream")
        };
        assert_eq!(Some(ticket), d.ticket);
        image.active = ticket.try_into()?;
        image.next_ticket = counter.try_into()?;
        // Either the caller or the paused worker owns the same live runner.
        assert!(d.real.stream.is_some() || d.worker.is_some());
        image.owners.insert(image.active);
        image.streams.insert(image.active);
        // The model introduces the sibling only at the unknown-result boundary.
        // Before that, tool scheduling is outside this composition abstraction.
        if d.unknown_seen {
            image.sibling = cp
                .tools
                .iter()
                .any(|t| t.call.id.0 == "sibling" && matches!(t.state, ToolState::Running(_)));
            image.cooperative = d.cooperative;
        }
        if cp
            .controls
            .iter()
            .any(|c| matches!(c.kind, ControlKind::Cancel))
        {
            image.cancelled.insert(image.active);
        }
        if d.signal.as_ref().is_some_and(AbortSignal::aborted) {
            image.signalled.insert(image.active);
        }
        Ok(image)
    }
}
impl Driver for UnknownReplay {
    type State = Image;
    fn config() -> Config {
        Config {
            state: &["session_composition_unknown_trace::session_composition_protocol::k"],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            Init00=>self.init(false,false),Init01=>self.init(false,true),Init10=>self.init(true,false),Init11=>self.init(true,true),
            Poll=>self.poll(),InternalUnknown=>self.unknown(),
            CommitInternalCancel=>self.advance(probe::Point::InternalCancelCommitted),
            Signal=>self.advance(probe::Point::SignalSent),
            Cooperate=>self.cooperate(),LateSiblingResult=>self.late_sibling(),WaitSibling=>self.wait_sibling(),Finish=>self.finish(),
        })
    }
}
macro_rules! fixed {
    ($name:ident,$trace:literal)=>{
        #[quint_test(spec="../../specs/agent-runtime/session_composition_trace.qnt",main="session_composition_unknown_trace",test=$trace,max_samples=1)]
        #[ignore = "needs the quint CLI; run by ci.yml"]
        fn $name()->impl Driver {UnknownReplay::new()}
    }
}
fixed!(quint_session_composition_unknown_00, "refine_00Test");
fixed!(quint_session_composition_unknown_01, "refine_01Test");
fixed!(quint_session_composition_unknown_10, "refine_10Test");
fixed!(quint_session_composition_unknown_11, "refine_11Test");

fixed!(quint_session_composition_unknown_late, "refine_lateTest");
