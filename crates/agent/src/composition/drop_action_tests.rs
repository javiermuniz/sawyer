//! Unpolled drop, completion publication and native reopen. Reopen never keeps
//! an old composition or stream beside the new identity lease.
use super::*;

struct DropReplay {
    real: PrefixDriver,
    ticket: Option<u64>,
    completion: Option<CompletionHandle>,
    view: Option<probe::FinishObservation>,
    entered: Option<mpsc::Receiver<probe::FinishObservation>>,
    resume: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<()>>,
    reopened: Option<opens::OpenReplay>,
}
impl DropReplay {
    fn new() -> Self {
        Self {
            real: PrefixDriver::new(),
            ticket: None,
            completion: None,
            view: None,
            entered: None,
            resume: None,
            worker: None,
            reopened: None,
        }
    }
    fn release_worker(&mut self) {
        self.resume = None;
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
        self.entered = None;
    }
    fn init(&mut self) {
        self.release_worker();
        self.reopened = None;
        self.view = None;
        self.real.build(Prefix::Unpolled);
        let GatePhase::Running(ticket) =
            self.real.session.as_ref().unwrap().0.gate().unwrap().phase
        else {
            panic!("successful claim")
        };
        self.ticket = Some(ticket);
        self.completion = Some(self.real.stream.as_ref().unwrap().completion());
    }
    fn drop_stream(&mut self) {
        let stream = self.real.stream.take().unwrap();
        let (send, entered) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        self.entered = Some(entered);
        self.resume = Some(resume);
        let trace = self.real.trace.clone();
        self.worker = Some(std::thread::spawn(move || {
            trace.with_finish_observer(
                move |view| {
                    send.send(view).unwrap();
                    match wait.recv_timeout(Duration::from_secs(30)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => panic!("drop trace timed out"),
                    }
                },
                || drop(stream),
            )
        }));
        self.wait_at(probe::FinishPoint::Dropping);
    }
    fn wait_at(&mut self, point: probe::FinishPoint) {
        let view = self
            .entered
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        assert_eq!(view.point, point);
        assert_eq!(view.completion, self.completion.as_ref().unwrap().read());
        self.view = Some(view);
    }
    fn advance(&mut self, point: probe::FinishPoint) {
        self.resume.as_ref().unwrap().send(()).unwrap();
        self.wait_at(point);
    }
    fn read(&self) {
        let expected = match self.view.as_ref().map(|v| v.point) {
            None | Some(probe::FinishPoint::Dropping | probe::FinishPoint::Released) => {
                Completion::NotFinished
            }
            Some(probe::FinishPoint::Published | probe::FinishPoint::Cleared) => {
                Completion::DroppedEarly
            }
        };
        assert_eq!(self.completion.as_ref().unwrap().read(), expected);
    }
    fn reopen(&mut self) {
        assert_eq!(self.view.as_ref().unwrap().phase, GatePhase::NeedsReopen);
        self.release_worker();
        let root = self.real.root.take().unwrap();
        // All old Inner owners disappear before attempting native::open.
        self.real.clear();
        self.view = None;
        let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            "fixture".into(),
            Limits::default(),
        ));
        let repo = native::open(root.path(), Path::new("folder"), "composition", profile).unwrap();
        self.reopened = Some(opens::OpenReplay::from_repository(root, repo));
    }
    fn name_needs_reopen(&mut self) {
        self.release_worker();
        let session = self.real.session.as_ref().unwrap();
        let before = session.0.runtime.snapshot_shared().unwrap();
        assert_eq!(session.0.gate().unwrap().phase, GatePhase::NeedsReopen);
        assert!(matches!(
            session.write_name("after drop"),
            Err(Error::Reopen)
        ));
        assert!(Arc::ptr_eq(
            &before,
            &session.0.runtime.snapshot_shared().unwrap()
        ));
    }
    fn busy_start(&mut self) {
        self.release_worker();
        let session = self.real.session.as_ref().unwrap();
        let before = session.0.runtime.snapshot_shared().unwrap();
        let provider = Arc::new(host::Provider::default());
        let result = session.start(
            AdmittedControl {
                id: Id("refused-after-drop".into()),
                lane: Id("composition".into()),
                scope: "fixture".into(),
                principal: "person".into(),
                kind: ControlKind::Steer(fixture::user("refused-after-drop")),
            },
            HeldChoice::Send,
            host::configuration(provider.clone()),
        );
        assert!(matches!(result, Err(Error::Reopen)));
        assert_eq!(*before, *session.0.runtime.snapshot_shared().unwrap());
        assert!(provider.requests.lock().unwrap().is_empty());
    }
}
impl Drop for DropReplay {
    fn drop(&mut self) {
        self.release_worker();
    }
}
impl State<DropReplay> for Image {
    fn from_driver(d: &DropReplay) -> Result<Self> {
        let ticket: i64 = d.ticket.unwrap().try_into()?;
        if let Some(open) = &d.reopened {
            let mut image = <Image as State<opens::OpenReplay>>::from_driver(open)?;
            image.reopened = true;
            image.next_ticket = ticket + 1;
            image.last_ticket = ticket;
            image.choice = "send".into();
            image.request = 2;
            image.after_close = if image.terminal {
                BTreeSet::new()
            } else {
                BTreeSet::from([2])
            };
            return Ok(image);
        }
        let Some(view) = &d.view else {
            return <Image as State<PrefixDriver>>::from_driver(&d.real);
        };
        let cp = view.checkpoint.as_ref().unwrap();
        let mut image = Image::unopened(cp, true);
        image.stage = match view.point {
            probe::FinishPoint::Dropping => "release_drop",
            probe::FinishPoint::Released => "status",
            probe::FinishPoint::Published => "clear",
            probe::FinishPoint::Cleared => "needs_reopen",
        }
        .into();
        image.settled = true;
        image.report_returned = true;
        image.choice = "send".into();
        image.request = 2;
        image.released = BTreeSet::from([0, 1]);
        image.after_close = BTreeSet::from([2]);
        image.held = cp
            .controls
            .iter()
            .filter(|c| view.held.contains_key(&c.id) && !c.applied && !c.closed)
            .filter_map(|c| bounded_id(&c.id))
            .collect();
        image.needs_reopen = true;
        image.status = match view.candidate.as_ref() {
            None => "dropped", // explicit Drop is in progress; no computed candidate yet
            Some(Completion::DroppedEarly) => "dropped",
            Some(Completion::StorageFailure) => "storage",
            other => panic!("unexpected drop candidate {other:?}"),
        }
        .into();
        image.published = view.completion == Completion::DroppedEarly;
        image.next_ticket = view.next_ticket.try_into()?;
        image.active = match view.phase {
            GatePhase::Running(t) => t.try_into()?,
            GatePhase::NeedsReopen => -1,
            _ => panic!("drop gate"),
        };
        if view.runner_alive {
            assert!(cp.owner_active);
            image.owners.insert(ticket);
            image.streams.insert(ticket);
        } else {
            assert!(!cp.owner_active);
        }
        if view.point == probe::FinishPoint::Cleared {
            image.last_ticket = ticket;
        }
        Ok(image)
    }
}
impl Driver for DropReplay {
    type State = Image;
    fn config() -> Config {
        Config {
            state: &["session_composition_drop_trace::session_composition_protocol::k"],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            initStreamUnpolled=>self.init(),
            DropStream=>self.drop_stream(),
            ReadCompletion=>self.read(),
            ReleaseOwner=>self.advance(probe::FinishPoint::Released),
            PublishCompletion=>self.advance(probe::FinishPoint::Published),
            ClearMatchingTicket=>self.advance(probe::FinishPoint::Cleared),
            Reopen=>self.reopen(),
            BusyStart=>self.busy_start(),
            NameNeedsReopen=>self.name_needs_reopen(),
            Open=>self.reopened.as_mut().unwrap().open(),
            CaptureHeld=>self.reopened.as_mut().unwrap().advance(probe::OpenPoint::Captured),
            CommitSettleCancel=>self.reopened.as_mut().unwrap().advance(probe::OpenPoint::CancelCommitted),
            ClaimSettle=>self.reopened.as_mut().unwrap().advance(probe::OpenPoint::Claimed),
            DrainSettle=>self.reopened.as_mut().unwrap().advance(probe::OpenPoint::Drained),
            ReleaseSettle=>self.reopened.as_mut().unwrap().advance(probe::OpenPoint::Released),
            ReturnOpen=>self.reopened.as_mut().unwrap().returned(),
        })
    }
}
#[quint_test(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_drop_trace",
    test = "refine_dropReopenTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_drop_reopen_actions() -> impl Driver {
    DropReplay::new()
}

#[quint_test(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_drop_trace",
    test = "refine_nameNeedsReopenTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_name_needs_reopen() -> impl Driver {
    DropReplay::new()
}
