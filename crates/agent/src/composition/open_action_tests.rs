//! Open/settle connection on a real native repository. Observers expose only
//! committed snapshots; the model supplies no checkpoint or gate field.
use super::*;
use sawyer_runtime::repository::Repository;

pub(super) struct OpenReplay {
    root: Option<tempfile::TempDir>,
    repository: Option<Repository>,
    session: Option<Composition>,
    view: Option<probe::OpenObservation>,
    entered: Option<mpsc::Receiver<probe::OpenObservation>>,
    resume: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<std::result::Result<(Composition, OpenReport), Error>>>,
    captured: BTreeSet<i64>,
    report: Option<OpenReport>,
}
impl OpenReplay {
    pub(super) fn from_repository(root: tempfile::TempDir, repository: Repository) -> Self {
        let mut driver = Self::new();
        driver.root = Some(root);
        driver.repository = Some(repository);
        driver
    }
    fn new() -> Self {
        Self {
            root: None,
            repository: None,
            session: None,
            view: None,
            entered: None,
            resume: None,
            worker: None,
            captured: BTreeSet::new(),
            report: None,
        }
    }
    fn clear(&mut self) {
        self.resume = None;
        if let Some(worker) = self.worker.take() {
            drop(worker.join().unwrap());
        }
        self.entered = None;
        self.view = None;
        self.session = None;
        self.repository = None;
        self.root = None;
        self.captured.clear();
        self.report = None;
    }
    fn init(&mut self, kind: fixture::Natural) {
        self.clear();
        let root = tempfile::tempdir().unwrap();
        let cp = fixture::natural(kind);
        let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            "fixture".into(),
            cp.limits.clone(),
        ));
        let repo = native::open(root.path(), Path::new("folder"), "composition", profile).unwrap();
        repo.create(cp).unwrap();
        self.root = Some(root);
        self.repository = Some(repo);
    }
    pub(super) fn open(&mut self) {
        let repo = self.repository.as_ref().unwrap().clone();
        let (send, entered) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        self.entered = Some(entered);
        self.resume = Some(resume);
        let trace = Arc::new(probe::TestTrace::default());
        self.worker = Some(std::thread::spawn(move || {
            trace.with_open_observer(
                move |view| {
                    send.send(view).unwrap();
                    match wait.recv_timeout(Duration::from_secs(30)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => panic!("open trace timed out"),
                    }
                },
                || {
                    block_on(Composition::open_with_trace(
                        repo,
                        Limits {
                            rounds: 3,
                            parallel: 2,
                            ..Limits::default()
                        },
                        Arc::from("local"),
                        probe::TraceSlot::from_sink(trace.clone()),
                    ))
                },
            )
        }));
        let view = self
            .entered
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        assert!(matches!(
            view.point,
            probe::OpenPoint::Recovered | probe::OpenPoint::Refused
        ));
        let refused = view.point == probe::OpenPoint::Refused;
        self.view = Some(view);
        if refused {
            self.resume.as_ref().unwrap().send(()).unwrap();
            assert!(matches!(
                self.worker.take().unwrap().join().unwrap(),
                Err(Error::Policy | Error::Reset)
            ));
        }
    }
    pub(super) fn advance(&mut self, point: probe::OpenPoint) {
        self.resume.as_ref().unwrap().send(()).unwrap();
        let view = self
            .entered
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        assert_eq!(view.point, point);
        assert_eq!(
            *view.checkpoint,
            *self
                .repository
                .as_ref()
                .unwrap()
                .read_checkpoint()
                .unwrap()
                .unwrap()
        );
        if point == probe::OpenPoint::Captured {
            self.captured = view
                .captured
                .as_ref()
                .expect("actual open capture")
                .keys()
                .filter_map(bounded_id)
                .collect();
        }
        self.view = Some(view);
    }
    pub(super) fn returned(&mut self) {
        self.advance(probe::OpenPoint::Returned);
        self.resume.as_ref().unwrap().send(()).unwrap();
        let (session, report) = self.worker.take().unwrap().join().unwrap().unwrap();
        let cp = session.0.runtime.snapshot_shared().unwrap();
        assert!(!cp.owner_active);
        assert_eq!(
            report.unknown.len(),
            cp.tools
                .iter()
                .filter(|t| matches!(t.state, ToolState::Uncertain { .. }))
                .count()
        );
        self.session = Some(session);
        self.report = Some(report);
    }
}
impl Drop for OpenReplay {
    fn drop(&mut self) {
        self.clear();
    }
}
impl State<OpenReplay> for Image {
    fn from_driver(d: &OpenReplay) -> Result<Self> {
        let cp = match &d.view {
            Some(view) => view.checkpoint.clone(),
            None => d
                .repository
                .as_ref()
                .unwrap()
                .read_checkpoint()?
                .unwrap()
                .as_arc()
                .clone(),
        };
        let mut image = Image::unopened(&cp, true);
        let Some(view) = &d.view else {
            return Ok(image);
        };
        image.stage = match view.point {
            probe::OpenPoint::Refused => "refused",
            probe::OpenPoint::Recovered => "recovered",
            probe::OpenPoint::Captured if image.terminal => "reporting",
            probe::OpenPoint::Captured => "settling",
            probe::OpenPoint::CancelCommitted => "settle_claim",
            probe::OpenPoint::Claimed => "settle_drain",
            probe::OpenPoint::Drained => "settle_release",
            probe::OpenPoint::Released => "reporting",
            probe::OpenPoint::Returned => "ready",
        }
        .into();
        image.held = if let Some(session) = &d.session {
            session
                .0
                .gate()?
                .held
                .keys()
                .filter_map(bounded_id)
                .collect()
        } else {
            d.captured.clone()
        };
        image.settled = image.terminal
            && !matches!(
                view.point,
                probe::OpenPoint::Refused | probe::OpenPoint::Recovered
            );
        if matches!(cp.phase, Phase::Terminal(Terminal::Cancelled)) {
            image.outcome = "cancelled".into();
        }
        if matches!(
            view.point,
            probe::OpenPoint::Claimed | probe::OpenPoint::Drained
        ) {
            image.owners.insert(-2);
        }
        image.report_returned = d.report.is_some();
        if d.report.as_ref().is_some_and(|r| !r.unknown.is_empty()) {
            image.report.insert(0);
        }
        Ok(image)
    }
}
impl Driver for OpenReplay {
    type State = Image;
    fn config() -> Config {
        Config {
            state: &["session_composition_open_trace::session_composition_protocol::k"],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            initOpenClean=>self.init(fixture::Natural::Clean),
            initOpenHeld=>self.init(fixture::Natural::Held),
            initOpenMixed=>self.init(fixture::Natural::Mixed),
            initInterrupted=>self.init(fixture::Natural::Interrupted),
            initForeignPolicy=>self.init(fixture::Natural::ForeignPolicy),
            initChosenReset=>self.init(fixture::Natural::ChosenReset),
            Open=>self.open(),
            CaptureHeld=>self.advance(probe::OpenPoint::Captured),
            CommitSettleCancel=>self.advance(probe::OpenPoint::CancelCommitted),
            ClaimSettle=>self.advance(probe::OpenPoint::Claimed),
            DrainSettle=>self.advance(probe::OpenPoint::Drained),
            ReleaseSettle=>self.advance(probe::OpenPoint::Released),
            ReturnOpen=>self.returned(),
        })
    }
}
macro_rules! fixed {
    ($name:ident,$trace:literal) => {
        #[quint_test(spec="../../specs/agent-runtime/session_composition_trace.qnt",main="session_composition_open_trace",test=$trace,max_samples=1)]
        #[ignore = "needs the quint CLI; run by ci.yml"]
        fn $name()->impl Driver {OpenReplay::new()}
    }
}
fixed!(quint_session_composition_open_clean, "refine_cleanTest");
fixed!(quint_session_composition_open_held, "refine_heldTest");
fixed!(quint_session_composition_open_mixed, "refine_mixedTest");
fixed!(
    quint_session_composition_open_interrupted,
    "refine_interruptedTest"
);
fixed!(quint_session_composition_open_policy, "refine_policyTest");
fixed!(quint_session_composition_open_reset, "refine_resetTest");
