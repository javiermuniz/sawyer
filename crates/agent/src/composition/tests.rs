use super::*;
use futures::{executor::block_on, FutureExt, StreamExt};
use sawyer_runtime::store::Store;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::time::Duration;

pub(super) use crate::test_support::{fixture, host};
#[path = "../../tests/support/composition_tools.rs"]
pub(super) mod tools;

#[derive(Default)]
struct Disk {
    image: Mutex<Option<Arc<Checkpoint>>>,
    accesses: AtomicUsize,
    commits: AtomicUsize,
    fail: AtomicUsize,
    persist_failure: AtomicBool,
    fail_cancel: AtomicBool,
}
struct TestStore {
    disk: Arc<Disk>,
    release: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}
impl Store for TestStore {
    fn validate_access(&self) -> Result<(), sawyer_runtime::protocol::Error> {
        self.disk.accesses.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn durability(&self) -> Durability {
        Durability::Volatile
    }
    fn commit(&mut self, cp: &Checkpoint) -> Result<(), sawyer_runtime::protocol::Error> {
        self.commit_shared(&Arc::new(cp.clone()))
    }
    fn commit_shared(
        &mut self,
        cp: &Arc<Checkpoint>,
    ) -> Result<(), sawyer_runtime::protocol::Error> {
        let n = self.disk.commits.fetch_add(1, Ordering::SeqCst) + 1;
        if cp.run > 0 && !cp.owner_active {
            if let Some((entered, resume)) = self.release.take() {
                entered.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(10)).unwrap();
                return Err(sawyer_runtime::protocol::Error::Storage(
                    "release refused".into(),
                ));
            }
        }
        let fail = self.disk.fail.load(Ordering::SeqCst) == n
            || (self.disk.fail_cancel.load(Ordering::SeqCst)
                && cp
                    .controls
                    .iter()
                    .any(|c| matches!(c.kind, ControlKind::Cancel)));
        if !fail || self.disk.persist_failure.load(Ordering::SeqCst) {
            *self.disk.image.lock().unwrap() = Some(cp.clone());
        }
        if fail {
            return Err(sawyer_runtime::protocol::Error::Storage(
                "injected write failure".into(),
            ));
        }
        Ok(())
    }
}

#[test]
fn disabled_trace_observers_perform_no_store_access() {
    let disk = Arc::new(Disk::default());
    let session = open_store(TestStore {
        disk: disk.clone(),
        release: None,
    });
    let StartOutcome::Started {
        stream, completion, ..
    } = session
        .start(
            input("n0"),
            HeldChoice::None,
            host::configuration(Arc::new(host::Provider::default())),
        )
        .unwrap()
    else {
        panic!("started")
    };
    let trace = Arc::new(probe::TestTrace::default());
    let before = disk.accesses.load(Ordering::SeqCst);
    {
        let gate = session.0.gate().unwrap();
        trace.on_point(
            probe::Point::StartValidated,
            &session.0.runtime,
            &gate,
            None,
        );
        trace.on_point(
            probe::Point::AdmissionCommitted,
            &session.0.runtime,
            &gate,
            None,
        );
        trace.on_finish(
            probe::FinishPoint::Released,
            &session.0.runtime,
            &gate,
            &completion,
            Some(&Completion::DroppedEarly),
            false,
        );
    }
    for point in [
        probe::OpenPoint::Recovered,
        probe::OpenPoint::Captured,
        probe::OpenPoint::CancelCommitted,
        probe::OpenPoint::Claimed,
        probe::OpenPoint::Drained,
        probe::OpenPoint::Released,
        probe::OpenPoint::Returned,
    ] {
        trace.on_open(point, &session.0.runtime, None);
    }
    trace.on_drop(&session.0, &completion, true);
    trace.on_point_inner(probe::Point::UnknownObserved, &session.0);
    assert_eq!(disk.accesses.load(Ordering::SeqCst), before);
    // A positive control proves the store counter sees an enabled observation.
    trace.with_open_observer(
        |view| assert_eq!(view.point, probe::OpenPoint::Recovered),
        || {
            trace.on_open(probe::OpenPoint::Recovered, &session.0.runtime, None);
        },
    );
    assert!(disk.accesses.load(Ordering::SeqCst) > before);
    assert_eq!(completion.read(), Completion::NotFinished);
    drop(stream);
}
fn input(id: &str) -> AdmittedControl {
    AdmittedControl {
        id: Id(id.into()),
        lane: Id("composition".into()),
        scope: "fixture".into(),
        principal: "person".into(),
        kind: ControlKind::Steer(fixture::user(id)),
    }
}
fn open_store(store: TestStore) -> Composition {
    open_store_with_limits(store, Limits::default())
}
fn open_store_with_trace(store: TestStore, trace: Arc<probe::TestTrace>) -> Composition {
    let runtime =
        Runtime::open(fixture::natural(fixture::Natural::Clean), Box::new(store)).unwrap();
    Composition::finish_open(
        runtime,
        None,
        Limits::default(),
        Arc::from("local"),
        probe::TraceSlot::from_sink(trace),
    )
    .unwrap()
    .0
}
fn open_store_with_limits(store: TestStore, limits: Limits) -> Composition {
    let runtime =
        Runtime::open(fixture::natural(fixture::Natural::Clean), Box::new(store)).unwrap();
    Composition::finish_open(
        runtime,
        None,
        limits,
        Arc::from("local"),
        probe::TraceSlot::noop(),
    )
    .unwrap()
    .0
}

#[test]
fn release_barrier_keeps_status_pending_then_publishes_storage_failure() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let session = open_store(TestStore {
        disk: Arc::new(Disk::default()),
        release: Some((entered_tx, resume_rx)),
    });
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::Started {
        stream, completion, ..
    } = session
        .start(input("n0"), HeldChoice::None, host::configuration(provider))
        .unwrap()
    else {
        panic!("started")
    };
    let thread = std::thread::spawn(move || block_on(stream.collect::<Vec<_>>()));
    entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    // A separate reader does not acquire the Runtime's store/commit mutex.
    assert_eq!(completion.read(), Completion::NotFinished);
    resume_tx.send(()).unwrap();
    thread.join().unwrap();
    assert_eq!(completion.read(), Completion::StorageFailure);
    assert!(matches!(session.0.gate().unwrap().phase, GatePhase::Fenced));
}

#[test]
fn claim_failure_keeps_receipt_and_requires_reopen() {
    let disk = Arc::new(Disk::default());
    let session = open_store(TestStore {
        disk: disk.clone(),
        release: None,
    });
    disk.fail
        .store(disk.commits.load(Ordering::SeqCst) + 2, Ordering::SeqCst);
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::AcceptedButNotStarted {
        receipt,
        completion,
    } = session
        .start(
            input("n0"),
            HeldChoice::None,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("accepted but not started")
    };
    assert_eq!(receipt.id.0, "n0");
    assert_eq!(completion, Completion::StorageFailure);
    assert!(provider.requests.lock().unwrap().is_empty());
    let persisted = disk.image.lock().unwrap().clone().unwrap();
    assert!(!persisted.owner_active);
    assert!(persisted
        .controls
        .iter()
        .any(|c| c.id.0 == "n0" && !c.applied));
    assert!(matches!(
        session.start(input("n1"), HeldChoice::None, host::configuration(provider)),
        Err(Error::Reopen)
    ));
}

#[test]
fn successor_commit_failure_releases_owner_and_fences() {
    let disk = Arc::new(Disk::default());
    let session = open_store(TestStore {
        disk: disk.clone(),
        release: None,
    });
    disk.fail
        .store(disk.commits.load(Ordering::SeqCst) + 3, Ordering::SeqCst);
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::AcceptedButNotStarted {
        receipt,
        completion,
    } = session
        .start(
            input("n0"),
            HeldChoice::None,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("accepted but not started")
    };
    assert_eq!(receipt.id.0, "n0");
    assert_eq!(completion, Completion::StorageFailure);
    assert!(provider.requests.lock().unwrap().is_empty());
    let persisted = disk.image.lock().unwrap().clone().unwrap();
    // Claim committed. A fenced release cannot change the persisted owner bit;
    // the next authoritative open recovers it rather than claiming it released.
    assert!(persisted.owner_active);
    assert!(matches!(persisted.phase, Phase::Terminal(_)));
    assert!(session.0.runtime.fenced());
}

#[test]
fn failed_idle_admission_returns_no_receipt_and_fences_either_disk_outcome() {
    for persisted in [false, true] {
        let disk = Arc::new(Disk::default());
        let session = open_store(TestStore {
            disk: disk.clone(),
            release: None,
        });
        let before = disk.commits.load(Ordering::SeqCst);
        disk.fail.store(before + 1, Ordering::SeqCst);
        disk.persist_failure.store(persisted, Ordering::SeqCst);
        let command = input("idle");
        assert!(matches!(
            session.admit_idle_control(command.id.clone(), command.kind),
            Err(Error::Runtime(sawyer_runtime::protocol::Error::Storage(_)))
        ));
        assert!(matches!(session.no_input(), Err(Error::Reopen)));
        assert_eq!(disk.commits.load(Ordering::SeqCst), before + 1);
        let saved = disk.image.lock().unwrap().clone().unwrap();
        assert!(!saved.owner_active);
        assert_eq!(
            saved
                .controls
                .iter()
                .any(|c| c.id == command.id && !c.applied && !c.closed),
            persisted
        );
    }
}

#[test]
fn lost_admission_acknowledgement_recaptures_the_original_id() {
    let disk = Arc::new(Disk::default());
    let session = open_store(TestStore {
        disk: disk.clone(),
        release: None,
    });
    disk.fail
        .store(disk.commits.load(Ordering::SeqCst) + 1, Ordering::SeqCst);
    disk.persist_failure.store(true, Ordering::SeqCst);
    let provider = Arc::new(host::Provider::default());
    assert!(matches!(
        session.start(
            input("n0"),
            HeldChoice::None,
            host::configuration(provider.clone())
        ),
        Err(Error::Runtime(_))
    ));
    let persisted = disk.image.lock().unwrap().clone().unwrap();
    drop(session);
    let (reopened, _) = block_on(Composition::ephemeral(
        (*persisted).clone(),
        Limits::default(),
        Arc::from("local"),
    ))
    .unwrap();
    assert_eq!(reopened.held_inputs().unwrap().ids, vec![Id("n0".into())]);
    let StartOutcome::Started {
        receipt, stream, ..
    } = reopened
        .start(
            input("n0"),
            HeldChoice::Send,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("same receipt")
    };
    assert_eq!(receipt.id.0, "n0");
    block_on(stream.collect::<Vec<_>>());
    assert_eq!(
        reopened
            .held_inputs()
            .unwrap()
            .checkpoint
            .controls
            .iter()
            .filter(|c| c.id.0 == "n0")
            .count(),
        1
    );
    assert_eq!(provider.requests.lock().unwrap()[0].messages.len(), 1);
}

#[test]
fn exhausted_runner_cannot_publish_success_while_owner_is_still_active() {
    let session = open_store(TestStore {
        disk: Arc::new(Disk::default()),
        release: None,
    });
    // Inject an exhausted runner that has failed to release its actual owner.
    // The checkpoint stays valid and the store is not fenced. This pins the
    // defensive boundary, not a claim that Controller normally omits release.
    let owner = session.0.runtime.claim().unwrap();
    let cp = session.0.runtime.snapshot_shared().unwrap();
    assert!(cp.owner_active);
    assert_eq!(cp.phase, Phase::Terminal(Terminal::Completed));
    assert!(!session.0.runtime.fenced());
    drop(cp);
    let stream = RunStream::new(
        session.0.clone(),
        0,
        None,
        sawyer_runtime_host::AgentEventStream::new(futures::stream::empty()),
        sawyer_runtime_interfaces::AbortSignal::new(),
        Controller::new(host::configuration(Arc::new(host::Provider::default())))
            .unwrap()
            .diagnostics(),
    );
    let completion = stream.completion();
    block_on(stream.collect::<Vec<_>>());
    assert_eq!(completion.read(), Completion::StorageFailure);
    drop(owner);
}

#[test]
fn final_drain_has_pending_status_and_drop_requires_reopen() {
    let session = open_store(TestStore {
        disk: Arc::new(Disk::default()),
        release: None,
    });
    let StartOutcome::Started {
        mut stream,
        completion,
        ..
    } = session
        .start(
            input("n0"),
            HeldChoice::None,
            host::configuration(Arc::new(host::Provider::default())),
        )
        .unwrap()
    else {
        panic!("started")
    };
    block_on(async {
        loop {
            let event = stream.next().await.expect("AgentEnd");
            if matches!(event, sawyer_runtime_host::AgentEvent::AgentEnd { .. }) {
                break;
            }
        }
    });
    let cp = session.0.runtime.snapshot_shared().unwrap();
    assert!(!cp.owner_active);
    assert_eq!(cp.phase, Phase::Terminal(Terminal::Completed));
    assert_eq!(completion.read(), Completion::NotFinished);
    assert!(matches!(
        session.0.gate().unwrap().phase,
        GatePhase::Running(_)
    ));
    drop(cp);
    drop(stream);
    assert_eq!(completion.read(), Completion::DroppedEarly);
    assert_eq!(session.0.gate().unwrap().phase, GatePhase::NeedsReopen);
}

#[test]
fn admission_claim_and_successor_barriers_observe_real_committed_states() {
    use super::probe::{self, Point};
    let disk = Arc::new(Disk::default());
    let trace = Arc::new(probe::TestTrace::default());
    let session = open_store_with_trace(
        TestStore {
            disk: disk.clone(),
            release: None,
        },
        trace.clone(),
    );
    let observed = Arc::new(Mutex::new(Vec::new()));
    let saved = observed.clone();
    let checked_disk = disk.clone();
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::Started {
        stream, completion, ..
    } = trace.with_observer(
        move |view| {
            if view.point == Point::StartValidated {
                assert!(!view.checkpoint.controls.iter().any(|c| c.id.0 == "n0"));
                return;
            }
            // A callback is after the transaction publishes; it observes the
            // same checkpoint as the store, not a driver's expected image.
            assert_eq!(
                view.checkpoint,
                checked_disk.image.lock().unwrap().clone().unwrap()
            );
            saved.lock().unwrap().push(view);
        },
        || {
            session
                .start(
                    input("n0"),
                    HeldChoice::None,
                    host::configuration(provider.clone()),
                )
                .unwrap()
        },
    )
    else {
        panic!("started")
    };
    let observed = observed.lock().unwrap();
    assert_eq!(
        observed.iter().map(|v| v.point).collect::<Vec<_>>(),
        [
            Point::AdmissionCommitted,
            Point::OwnerClaimed,
            Point::SuccessorConfigured
        ]
    );
    for view in observed.iter() {
        assert!(view.held.is_empty());
        assert_eq!(view.next_ticket, 0);
        assert_eq!(view.checkpoint.policy_revision, "local");
        assert!(view
            .checkpoint
            .controls
            .iter()
            .any(|c| c.id.0 == "n0" && !c.applied && !c.closed));
        assert!(view.checkpoint.tools.is_empty());
    }
    assert_eq!(observed[0].phase, GatePhase::Ready);
    assert!(!observed[0].checkpoint.owner_active);
    assert!(matches!(observed[0].checkpoint.phase, Phase::Terminal(_)));
    assert_eq!(observed[1].phase, GatePhase::NeedsReopen);
    assert!(observed[1].checkpoint.owner_active);
    assert!(matches!(observed[1].checkpoint.phase, Phase::Terminal(_)));
    assert_eq!(observed[2].phase, GatePhase::NeedsReopen);
    assert!(observed[2].checkpoint.owner_active);
    assert_eq!(observed[2].checkpoint.phase, Phase::Finishing);
    assert_eq!(observed[2].checkpoint.limits, Limits::default());
    assert!(provider.requests.lock().unwrap().is_empty());
    drop(observed);
    drop(stream);
    assert_eq!(completion.read(), Completion::DroppedEarly);
}

#[test]
fn second_caller_cannot_admit_across_the_first_callers_claim_gap() {
    let trace = Arc::new(probe::TestTrace::default());
    let session = open_store_with_trace(
        TestStore {
            disk: Arc::new(Disk::default()),
            release: None,
        },
        trace.clone(),
    );
    let (entered_tx, entered_rx) = mpsc::channel();
    let (continue_tx, continue_rx) = mpsc::channel();
    let first = session.clone();
    let first_thread = std::thread::spawn(move || {
        trace.with_observer(
            move |view| {
                if view.point == probe::Point::AdmissionCommitted {
                    assert!(!view.checkpoint.owner_active);
                    entered_tx.send(()).unwrap();
                    continue_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                }
            },
            || {
                first
                    .start(
                        input("n0"),
                        HeldChoice::None,
                        host::configuration(Arc::new(host::Provider::default())),
                    )
                    .unwrap()
            },
        )
    });
    entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let second = session.clone();
    let second_thread = std::thread::spawn(move || {
        second.start(
            input("n1"),
            HeldChoice::None,
            host::configuration(Arc::new(host::Provider::default())),
        )
    });
    continue_tx.send(()).unwrap();
    let StartOutcome::Started { stream, .. } = first_thread.join().unwrap() else {
        panic!("started")
    };
    assert!(matches!(
        second_thread.join().unwrap(),
        Err(Error::Runtime(sawyer_runtime::protocol::Error::Busy))
    ));
    assert!(!session
        .0
        .runtime
        .snapshot_shared()
        .unwrap()
        .controls
        .iter()
        .any(|c| c.id.0 == "n1"));
    drop(stream);
}

#[test]
fn kernel_admission_refusal_leaves_ready_without_a_store_write() {
    let disk = Arc::new(Disk::default());
    let session = open_store(TestStore {
        disk: disk.clone(),
        release: None,
    });
    let before = session.0.runtime.snapshot_shared().unwrap();
    let commits = disk.commits.load(Ordering::SeqCst);
    let mut invalid = input("n0");
    invalid.principal.clear();
    assert!(matches!(
        session.start(
            invalid,
            HeldChoice::None,
            host::configuration(Arc::new(host::Provider::default()))
        ),
        Err(Error::Runtime(_))
    ));
    assert_eq!(session.0.runtime.snapshot_shared().unwrap(), before);
    assert_eq!(disk.commits.load(Ordering::SeqCst), commits);
    assert_eq!(session.0.gate().unwrap().phase, GatePhase::Ready);
    assert!(!session.0.runtime.fenced());
    assert!(matches!(
        session
            .start(
                input("n0"),
                HeldChoice::None,
                host::configuration(Arc::new(host::Provider::default()))
            )
            .unwrap(),
        StartOutcome::Started { .. }
    ));
}

fn poll_until_wait(stream: &mut RunStream) -> (Vec<sawyer_runtime_host::AgentEvent>, bool) {
    use futures::{task::noop_waker, Stream};
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };
    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);
    let mut events = vec![];
    // Bound a fixture failure rather than hanging if the runner loops.
    for _ in 0..200 {
        match Pin::new(&mut *stream).poll_next(&mut cx) {
            Poll::Pending => return (events, false),
            Poll::Ready(None) => return (events, true),
            Poll::Ready(Some(event)) => events.push(event),
        }
    }
    panic!("runner did not wait or finish");
}

#[test]
fn unknown_result_commits_cancel_then_drains_each_sibling_kind() {
    for (sibling, cooperative) in [(false, false), (false, true), (true, false), (true, true)] {
        let disk = Arc::new(Disk::default());
        let session = open_store_with_limits(
            TestStore {
                disk: disk.clone(),
                release: None,
            },
            Limits {
                parallel: 2,
                ..Limits::default()
            },
        );
        let mut external = tools::Inputs::new(sibling, cooperative);
        let configuration = external.configure(host::configuration(external.provider.clone()));
        let StartOutcome::Started {
            mut stream,
            completion,
            ..
        } = session
            .start(input("n0"), HeldChoice::None, configuration)
            .unwrap()
        else {
            panic!("started")
        };
        let (_, ended) = poll_until_wait(&mut stream);
        assert!(!ended);
        assert_eq!(
            external.tool.calls.lock().unwrap().len(),
            if sibling { 2 } else { 1 }
        );
        let signal = external.tool.signals.lock().unwrap()[0].clone();
        assert!(!signal.aborted());
        external.lose_unknown();
        let (events, ended) = poll_until_wait(&mut stream);
        assert!(events.iter().any(|e| matches!(
            e,
            sawyer_runtime_host::AgentEvent::ToolRecoveryRequired { .. }
        )));
        assert!(signal.aborted());
        assert!(disk
            .image
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .controls
            .iter()
            .any(|c| matches!(c.kind, ControlKind::Cancel)));
        if sibling && !cooperative {
            assert!(!ended);
            assert_eq!(completion.read(), Completion::NotFinished);
            assert!(session.0.runtime.snapshot_shared().unwrap().owner_active);
            external.finish_sibling();
            assert!(poll_until_wait(&mut stream).1);
        } else {
            assert!(ended);
        }
        assert_eq!(completion.read(), Completion::UnknownToolOutcome);
        assert!(!session.0.runtime.snapshot_shared().unwrap().owner_active);
        assert_eq!(external.provider.0.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn failed_internal_cancel_drops_owner_without_signalling_sibling() {
    let disk = Arc::new(Disk::default());
    let session = open_store_with_limits(
        TestStore {
            disk: disk.clone(),
            release: None,
        },
        Limits {
            parallel: 2,
            ..Limits::default()
        },
    );
    let mut external = tools::Inputs::new(true, true);
    let configuration = external.configure(host::configuration(external.provider.clone()));
    let StartOutcome::Started {
        mut stream,
        completion,
        ..
    } = session
        .start(input("n0"), HeldChoice::None, configuration)
        .unwrap()
    else {
        panic!("started")
    };
    assert!(!poll_until_wait(&mut stream).1);
    assert_eq!(external.tool.calls.lock().unwrap().len(), 2);
    let signal = external.tool.signals.lock().unwrap()[0].clone();
    disk.fail_cancel.store(true, Ordering::SeqCst);
    external.lose_unknown();
    assert!(poll_until_wait(&mut stream).1);
    assert!(!signal.aborted());
    assert_eq!(completion.read(), Completion::StorageFailure);
    assert!(session.0.runtime.fenced());
    assert_eq!(session.0.gate().unwrap().phase, GatePhase::Fenced);
}

#[test]
fn internal_stop_failure_without_runtime_fence_publishes_storage_failure() {
    let disk = Arc::new(Disk::default());
    let session = open_store(TestStore {
        disk,
        release: None,
    });
    let mut external = tools::Inputs::new(false, false);
    let configuration = external.configure(host::configuration(external.provider.clone()));
    let StartOutcome::Started {
        mut stream,
        completion,
        ..
    } = session
        .start(input("n0"), HeldChoice::None, configuration)
        .unwrap()
    else {
        panic!("started")
    };
    assert!(!poll_until_wait(&mut stream).1);
    // Inject a real mutex poison, without assigning gate or checkpoint state.
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = session.0.gate.lock().unwrap();
        panic!("injected gate-owner panic");
    }))
    .is_err());
    external.lose_unknown();
    let (events, ended) = poll_until_wait(&mut stream);
    assert!(ended);
    assert!(events.iter().any(|e| matches!(
        e,
        sawyer_runtime_host::AgentEvent::ToolRecoveryRequired { .. }
    )));
    assert!(!session.0.runtime.fenced());
    let cp = session.0.runtime.snapshot_shared().unwrap();
    assert!(!cp.owner_active);
    assert!(!cp
        .controls
        .iter()
        .any(|c| matches!(c.kind, ControlKind::Cancel)));
    assert!(!external.tool.signals.lock().unwrap()[0].aborted());
    assert_eq!(completion.read(), Completion::StorageFailure);
    assert_eq!(
        session
            .0
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .phase,
        GatePhase::Fenced
    );
    assert!(stream.next().now_or_never().unwrap().is_none());
}

#[test]
fn each_start_owns_a_fresh_signal_isolated_from_the_callers_configuration() {
    let session = open_store(TestStore {
        disk: Arc::new(Disk::default()),
        release: None,
    });
    let caller_signal = sawyer_runtime_interfaces::AbortSignal::new();
    let mut previous_signal = None;
    for n in 0..2 {
        let mut external = tools::Inputs::new(false, false);
        let mut configuration = external.configure(host::configuration(external.provider.clone()));
        configuration.tools.signal = caller_signal.clone();
        let StartOutcome::Started {
            mut stream,
            completion,
            ..
        } = session
            .start(input(&format!("n{n}")), HeldChoice::None, configuration)
            .unwrap()
        else {
            panic!("started")
        };
        assert!(!poll_until_wait(&mut stream).1);
        let actual = external.tool.signals.lock().unwrap()[0].clone();
        assert!(!actual.aborted(), "new run inherits no prior stop");
        caller_signal.abort();
        assert!(
            !actual.aborted(),
            "caller cannot signal without durable Cancel"
        );
        if let Some(old) = &previous_signal {
            assert!(sawyer_runtime_interfaces::AbortSignal::aborted(old));
        }
        external.lose_unknown();
        assert!(poll_until_wait(&mut stream).1);
        assert_eq!(completion.read(), Completion::UnknownToolOutcome);
        assert!(actual.aborted());
        assert!(!session.0.runtime.snapshot_shared().unwrap().owner_active);
        previous_signal = Some(actual);
    }
}

#[test]
fn two_unknown_results_emit_two_notices_but_commit_one_internal_cancel() {
    let disk = Arc::new(Disk::default());
    let session = open_store_with_limits(
        TestStore {
            disk,
            release: None,
        },
        Limits {
            parallel: 2,
            ..Limits::default()
        },
    );
    let mut external = tools::Inputs::new(true, false);
    let configuration = external.configure(host::configuration(external.provider.clone()));
    let StartOutcome::Started {
        mut stream,
        completion,
        ..
    } = session
        .start(input("n0"), HeldChoice::None, configuration)
        .unwrap()
    else {
        panic!("started")
    };
    assert!(!poll_until_wait(&mut stream).1);
    external.lose_unknown();
    let (first, ended) = poll_until_wait(&mut stream);
    assert!(!ended);
    external
        .sibling
        .take()
        .unwrap()
        .send(sawyer_runtime_interfaces::ToolCompletion::Uncertain {
            reason: "second lost result".into(),
        })
        .unwrap();
    let (second, ended) = poll_until_wait(&mut stream);
    assert!(ended);
    let notices = first
        .iter()
        .chain(second.iter())
        .filter(|e| {
            matches!(
                e,
                sawyer_runtime_host::AgentEvent::ToolRecoveryRequired { .. }
            )
        })
        .count();
    assert_eq!(notices, 2);
    let cp = session.0.runtime.snapshot_shared().unwrap();
    assert_eq!(
        cp.controls
            .iter()
            .filter(|c| matches!(c.kind, ControlKind::Cancel))
            .count(),
        1
    );
    assert!(!cp.owner_active);
    assert_eq!(completion.read(), Completion::UnknownToolOutcome);
    assert_eq!(external.provider.0.load(Ordering::SeqCst), 1);
}

#[test]
fn native_admission_claim_failure_returns_original_receipt_without_retry() {
    use crate::native_admission::{start_native, HeldAction, NativeAdmissionError};
    let disk = Arc::new(Disk::default());
    let session = open_store(TestStore {
        disk: disk.clone(),
        release: None,
    });
    disk.fail
        .store(disk.commits.load(Ordering::SeqCst) + 2, Ordering::SeqCst);
    let provider = Arc::new(host::Provider::default());
    let make_prompt = || sawyer_ai::UserMessage {
        content: sawyer_ai::UserContent::Text("new".into()),
        timestamp: 71,
    };
    let StartOutcome::AcceptedButNotStarted {
        receipt,
        completion,
    } = start_native(
        &session,
        make_prompt(),
        HeldAction::Refuse,
        host::configuration(provider.clone()),
    )
    .unwrap()
    else {
        panic!("accepted but not started")
    };
    assert!(receipt.id.0.starts_with("input:"));
    assert_eq!(completion, Completion::StorageFailure);
    assert!(provider.requests.lock().unwrap().is_empty());
    let persisted = disk.image.lock().unwrap().clone().unwrap();
    assert!(!persisted.owner_active);
    let inputs: Vec<_> = persisted
        .controls
        .iter()
        .filter(|c| c.id == receipt.id)
        .collect();
    assert_eq!(inputs.len(), 1);
    assert!(!inputs[0].applied);
    assert_eq!(inputs[0].principal, "sawyer:session-input");
    let commits = disk.commits.load(Ordering::SeqCst);
    assert!(matches!(
        start_native(
            &session,
            make_prompt(),
            HeldAction::Refuse,
            host::configuration(provider)
        ),
        Err(NativeAdmissionError::Composition(Error::Reopen))
    ));
    assert_eq!(disk.commits.load(Ordering::SeqCst), commits);
    assert_eq!(disk.image.lock().unwrap().as_ref().unwrap(), &persisted);
}

#[test]
fn write_name_commits_one_session_info_before_start_and_refuses_a_running_ticket() {
    use sawyer_runtime_session::{runtime_archive::active_tree, session::SessionEntry};

    let disk = Arc::new(Disk::default());
    let session = open_store(TestStore {
        disk: disk.clone(),
        release: None,
    });
    let count = disk.commits.load(Ordering::SeqCst);
    session.write_name("  continued work  ").unwrap();
    assert_eq!(disk.commits.load(Ordering::SeqCst), count + 1);
    let (header, _) = session.session_metadata().unwrap();
    assert_eq!(header.name.as_deref(), Some("continued work"));
    let committed = disk.image.lock().unwrap().clone().unwrap();
    let tree = active_tree(&committed).unwrap();
    assert!(matches!(tree.records.as_slice(), [placed] if
        matches!(&placed.entry, SessionEntry::SessionInfo { id, name, .. }
            if !id.is_empty() && name.as_deref() == Some("continued work"))));
    assert!(committed.controls.is_empty());
    drop(committed);

    let started = session
        .start(
            input("prompt"),
            HeldChoice::None,
            host::configuration(Arc::new(host::Provider::default())),
        )
        .unwrap();
    assert!(matches!(&started, StartOutcome::Started { .. }));
    let count = disk.commits.load(Ordering::SeqCst);
    assert!(matches!(
        session.write_name_classified("second"),
        Err(NameWriteError::Admission(Error::Runtime(
            sawyer_runtime::protocol::Error::Busy
        )))
    ));
    assert!(matches!(
        session.write_name("second"),
        Err(Error::Runtime(sawyer_runtime::protocol::Error::Busy))
    ));
    assert_eq!(disk.commits.load(Ordering::SeqCst), count);
    drop(started);
    assert_eq!(session.0.gate().unwrap().phase, GatePhase::NeedsReopen);
    let count = disk.commits.load(Ordering::SeqCst);
    assert!(matches!(
        session.write_name_classified("third"),
        Err(NameWriteError::Admission(Error::Reopen))
    ));
    assert!(matches!(session.write_name("third"), Err(Error::Reopen)));
    assert_eq!(disk.commits.load(Ordering::SeqCst), count);
}

#[test]
fn failed_rpc_cancel_neither_acknowledges_nor_signals_even_if_the_write_landed() {
    for persisted in [false, true] {
        let disk = Arc::new(Disk::default());
        let session = open_store(TestStore {
            disk: disk.clone(),
            release: None,
        });
        let external = tools::Inputs::new(false, false);
        let config = external.configure(host::configuration(external.provider.clone()));
        let StartOutcome::Started {
            mut stream,
            completion,
            ..
        } = session
            .start(input("n0"), HeldChoice::None, config)
            .unwrap()
        else {
            panic!("started")
        };
        assert!(!poll_until_wait(&mut stream).1);
        let signal = external.tool.signals.lock().unwrap()[0].clone();
        disk.persist_failure.store(persisted, Ordering::SeqCst);
        disk.fail_cancel.store(true, Ordering::SeqCst);
        let error = stream
            .submit_control(crate::native_admission::RunControl::Abort)
            .unwrap_err();
        assert!(error.is_storage_failure());
        assert!(!signal.aborted());
        let image = disk.image.lock().unwrap().clone().unwrap();
        assert_eq!(
            image.controls.iter().any(|record| record.principal
                == crate::provenance::SESSION_INPUT
                && matches!(record.kind, ControlKind::Cancel)),
            persisted
        );
        assert!(poll_until_wait(&mut stream).1);
        assert_eq!(completion.read(), Completion::StorageFailure);
    }
}

#[test]
fn rpc_abort_waits_for_running_tools_and_preserves_their_confirmed_results() {
    use sawyer_runtime_interfaces::{ToolCompletion, ToolOutput};

    let session = open_store_with_limits(
        TestStore {
            disk: Arc::new(Disk::default()),
            release: None,
        },
        Limits {
            parallel: 2,
            ..Limits::default()
        },
    );
    let mut external = tools::Inputs::new(true, true);
    let config = external.configure(host::configuration(external.provider.clone()));
    let StartOutcome::Started {
        mut stream,
        completion,
        ..
    } = session
        .start(input("n0"), HeldChoice::None, config)
        .unwrap()
    else {
        panic!("started")
    };
    assert!(!poll_until_wait(&mut stream).1);
    let calls = external.tool.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    let receipt = stream
        .submit_control(crate::native_admission::RunControl::Abort)
        .unwrap();
    assert!(!receipt.closed);
    assert!(external
        .tool
        .signals
        .lock()
        .unwrap()
        .iter()
        .all(|s| s.aborted()));
    let (mut events, ended) = poll_until_wait(&mut stream);
    assert!(!ended);
    assert_eq!(completion.read(), Completion::NotFinished);
    let result = ToolCompletion::Known {
        output: ToolOutput::text("finished after stop"),
        error: false,
    };
    external.unknown.take().unwrap().send(result).unwrap();
    let (tail, ended) = poll_until_wait(&mut stream);
    assert!(ended);
    events.extend(tail);
    assert!(!events
        .iter()
        .any(|e| matches!(e, crate::AgentEvent::ToolRecoveryRequired { .. })));
    let cp = session.0.runtime.snapshot_shared().unwrap();
    assert_eq!(cp.phase, Phase::Terminal(Terminal::Cancelled));
    let results: Vec<_> = cp
        .messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|part| {
            if let Content::ToolResult { call, .. } = part {
                Some(call.0.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(results, ["unknown", "sibling"]);
    assert_eq!(external.provider.0.load(Ordering::SeqCst), 1);
    assert_eq!(*external.tool.calls.lock().unwrap(), calls);
}

#[test]
fn the_open_report_names_a_nested_call_with_an_unknown_result() {
    use sawyer_runtime::conformance::calls;
    use sawyer_runtime::protocol::{EffectClass, Limits};
    use serde_json::json;
    let script = calls::call("tc1", "exec", json!({"code": "write"}));
    let (mut cp, owner, parent) = calls::script_run(
        "lane",
        "scope",
        Limits::default(),
        script,
        EffectClass::NonIdempotent,
    );
    let mut steps = (&mut cp, &owner);
    let nested = calls::run_nested(
        &mut steps,
        &parent,
        calls::call("", "write", json!({"path": "a.txt"})),
        EffectClass::NonIdempotent,
        true,
    );
    calls::lose_nested(&mut steps, &parent, &nested, "lost");
    // The call of the model, and then the call of its script: the call that
    // had the effect.
    let named: Vec<_> = unknown_tools(&cp)
        .into_iter()
        .map(|tool| (tool.id.0, tool.name, tool.reason))
        .collect();
    assert_eq!(
        named,
        [
            (
                "tc1".to_string(),
                "exec".to_string(),
                "nested call tc1.1 has an unknown result: lost".to_string()
            ),
            ("tc1.1".to_string(), "write".to_string(), "lost".to_string())
        ]
    );
}
