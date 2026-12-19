//! Action connection through the real runner. The model drives external
//! choices only; every compared checkpoint and gate comes from production.
use super::*;
use futures::{channel::oneshot, stream};
use quint_connect::quint_run;
use sawyer_ai::{ApiProvider, AssistantMessageEventStream};

struct PendingProvider {
    requests: Mutex<Vec<sawyer_ai::Context>>,
    answer: Mutex<Option<oneshot::Receiver<sawyer_ai::AssistantMessageEvent>>>,
}
impl ApiProvider for PendingProvider {
    fn api(&self) -> &str {
        "fixture"
    }
    fn stream(
        &self,
        _: &sawyer_ai::Model,
        context: &sawyer_ai::Context,
        _: sawyer_ai::StreamOptions,
    ) -> AssistantMessageEventStream {
        self.requests.lock().unwrap().push(context.clone());
        let answer = self.answer.lock().unwrap().take().expect("one request");
        AssistantMessageEventStream::new(stream::once(async move {
            answer.await.expect("external answer")
        }))
    }
    fn stream_simple(
        &self,
        model: &sawyer_ai::Model,
        context: &sawyer_ai::Context,
        options: sawyer_ai::SimpleStreamOptions,
    ) -> AssistantMessageEventStream {
        self.stream(model, context, options.base)
    }
}

struct Replay {
    real: PrefixDriver,
    provider: Option<Arc<PendingProvider>>,
    answer: Option<oneshot::Sender<sawyer_ai::AssistantMessageEvent>>,
    latest: i64,
    claimed_ticket: Option<u64>,
    completion: Option<CompletionHandle>,
    finish_view: Option<probe::FinishObservation>,
    entered: Option<mpsc::Receiver<probe::FinishObservation>>,
    resume: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<RunStream>>,
}
impl Replay {
    fn new() -> Self {
        Self {
            real: PrefixDriver::new(),
            provider: None,
            answer: None,
            latest: 0,
            claimed_ticket: None,
            completion: None,
            finish_view: None,
            entered: None,
            resume: None,
            worker: None,
        }
    }
    fn stop_worker(&mut self) {
        self.resume = None;
        if let Some(worker) = self.worker.take() {
            self.real.stream = Some(worker.join().unwrap());
        }
        self.entered = None;
        self.finish_view = None;
    }
    fn init(&mut self) {
        self.stop_worker();
        let (answer, receive) = oneshot::channel();
        let provider = Arc::new(PendingProvider {
            requests: Mutex::new(vec![]),
            answer: Mutex::new(Some(receive)),
        });
        self.real
            .build_with_provider(Prefix::Unpolled, provider.clone());
        let GatePhase::Running(ticket) =
            self.real.session.as_ref().unwrap().0.gate().unwrap().phase
        else {
            panic!("successful claim");
        };
        self.claimed_ticket = Some(ticket);
        self.completion = Some(self.real.stream.as_ref().unwrap().completion());
        self.provider = Some(provider);
        self.answer = Some(answer);
        self.latest = 0;
    }
    fn poll(&mut self) {
        let stream = self.real.stream.as_mut().unwrap();
        while let Some(event) = stream.next().now_or_never() {
            assert!(event.is_some(), "must wait for external answer");
        }
        let requests = self.provider.as_ref().unwrap().requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let ids: Vec<_> = requests[0]
            .messages
            .iter()
            .filter_map(|message| {
                if let sawyer_ai::Message::User(user) = message {
                    if let sawyer_ai::UserContent::Text(text) = &user.content {
                        return Some(text.as_str());
                    }
                }
                None
            })
            .collect();
        assert_eq!(ids, ["h0", "h1", "n0"]);
    }
    fn finish(&mut self) {
        self.answer
            .take()
            .unwrap()
            .send(sawyer_ai::AssistantMessageEvent::Done {
                reason: sawyer_ai::StopReason::Stop,
                message: sawyer_ai::AssistantMessage {
                    api: "fixture".into(),
                    provider: "fixture".into(),
                    model: "fixture".into(),
                    stop_reason: sawyer_ai::StopReason::Stop,
                    ..Default::default()
                },
            })
            .unwrap();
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
    fn busy(&mut self) {
        let session = self.real.session.as_ref().unwrap();
        let before = session.0.runtime.snapshot_shared().unwrap();
        let result = session.start(
            AdmittedControl {
                id: Id("n1".into()),
                lane: before.lane.clone(),
                scope: before.scope.clone(),
                principal: "second".into(),
                kind: ControlKind::Steer(fixture::user("n1")),
            },
            HeldChoice::Send,
            host::configuration(Arc::new(host::Provider::default())),
        );
        assert!(matches!(
            result,
            Err(Error::Runtime(sawyer_runtime::protocol::Error::Busy))
        ));
        assert_eq!(*before, *session.0.runtime.snapshot_shared().unwrap());
    }
    fn release(&mut self) {
        let mut stream = self.real.stream.take().unwrap();
        let (send, entered) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        self.resume = Some(resume);
        self.entered = Some(entered);
        let trace = self.real.trace.clone();
        self.worker = Some(std::thread::spawn(move || {
            trace.with_finish_observer(
                move |view| {
                    send.send(view).unwrap();
                    match wait.recv_timeout(Duration::from_secs(30)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => panic!("finish trace timed out"),
                    }
                },
                || {
                    assert!(block_on(stream.next()).is_none());
                    stream
                },
            )
        }));
        self.wait_at(probe::FinishPoint::Released);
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
        self.finish_view = Some(view);
    }
    fn publish(&mut self) {
        self.resume.as_ref().unwrap().send(()).unwrap();
        self.wait_at(probe::FinishPoint::Published);
    }
    fn clear_ticket(&mut self) {
        self.resume.as_ref().unwrap().send(()).unwrap();
        self.wait_at(probe::FinishPoint::Cleared);
    }
    fn read(&self) {
        let expected = self
            .finish_view
            .as_ref()
            .map_or(Completion::NotFinished, |view| view.completion.clone());
        assert_eq!(self.completion.as_ref().unwrap().read(), expected);
    }
}
impl Drop for Replay {
    fn drop(&mut self) {
        self.stop_worker();
    }
}
impl State<Replay> for Image {
    fn from_driver(d: &Replay) -> Result<Self> {
        let Some(view) = &d.finish_view else {
            let mut image = <Image as State<PrefixDriver>>::from_driver(&d.real)?;
            image.latest = d.latest;
            // Poll consumes input but does not erase the fact that admission
            // followed the previous terminal boundary.
            image.after_close = if image.terminal {
                BTreeSet::new()
            } else {
                BTreeSet::from([2])
            };
            return Ok(image);
        };
        let cp = view.checkpoint.as_ref().expect("successful native release");
        assert!(!cp.owner_active);
        let mut image = Image::unopened(cp, true);
        image.settled = true;
        image.report_returned = d.real.report.is_some();
        image.report = BTreeSet::new();
        image.stage = match view.point {
            probe::FinishPoint::Dropping => panic!("exhaustion path"),
            probe::FinishPoint::Released => "status",
            probe::FinishPoint::Published => "clear",
            probe::FinishPoint::Cleared => "ready",
        }
        .into();
        image.held = cp
            .controls
            .iter()
            .filter(|c| view.held.contains_key(&c.id) && !c.applied && !c.closed)
            .filter_map(|c| bounded_id(&c.id))
            .collect();
        image.choice = "send".into();
        image.request = 2;
        image.released = BTreeSet::from([0, 1]); // captured ids of the actual Send
        image.latest = d.latest;
        image.next_ticket = view.next_ticket.try_into()?;
        image.active = match view.phase {
            GatePhase::Running(ticket) => ticket.try_into()?,
            GatePhase::Ready => -1,
            _ => panic!("success gate"),
        };
        if view.point == probe::FinishPoint::Cleared {
            // Recorded identity from the successful seed claim, never the model.
            image.last_ticket = d.claimed_ticket.unwrap().try_into()?;
        }
        image.status = match view.candidate.as_ref().expect("computed candidate") {
            Completion::CompletedStored | Completion::CompletedVolatile => "completed",
            Completion::BudgetEnd(_) | Completion::RunFailed(_) => "failed",
            Completion::StorageFailure => "storage",
            Completion::UnknownToolOutcome => "unknown",
            Completion::NotStarted(_) => "not_started",
            Completion::DroppedEarly => "dropped",
            Completion::NotFinished => "pending",
        }
        .into();
        if view.runner_alive {
            image.owners.insert(d.claimed_ticket.unwrap().try_into()?);
            image.streams = image.owners.clone();
        }
        assert!(matches!(cp.phase, Phase::Terminal(Terminal::Completed)));
        image.published = view.completion != Completion::NotFinished;
        if image.published {
            assert_eq!(view.completion, Completion::CompletedStored);
        }
        Ok(image)
    }
}

impl Driver for Replay {
    type State = Image;
    fn config() -> Config {
        Config {
            state: &["session_composition_run_trace::session_composition_protocol::k"],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            initStreamUnpolled => self.init(),
            Poll => self.poll(),
            Finish => self.finish(),
            SecondCaller => self.busy(),
            ReadCompletion => self.read(),
            ReleaseOwner => self.release(),
            PublishCompletion => self.publish(),
            ClearMatchingTicket => self.clear_ticket(),
            SelectZero => self.latest = 0,
            SelectOne => self.latest = 1,
        })
    }
}
#[quint_test(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_run_trace",
    test = "refine_runTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_run_actions_fixed() -> impl Driver {
    Replay::new()
}
#[quint_run(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_run_trace",
    init = "traceInit",
    step = "traceStep",
    max_samples = 32,
    max_steps = 20
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_run_actions() -> impl Driver {
    Replay::new()
}
