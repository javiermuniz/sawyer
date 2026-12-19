//! Every commit in open/settle and admission/unpolled drop, with both possible
//! failed-write outcomes. No observation hook is installed in these tests.
use super::tests::{fixture, host};
use super::*;
use sawyer_runtime::store::Store;
#[path = "../../tests/support/composition_phases.rs"]
mod phases;

struct MatrixDisk {
    persisted: Arc<Checkpoint>,
    attempts: Vec<Arc<Checkpoint>>,
    fail: usize,
    persist_failure: bool,
}
struct MatrixStore(Arc<Mutex<MatrixDisk>>);
impl Store for MatrixStore {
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
        cp.validate()?;
        let mut disk = self.0.lock().unwrap();
        disk.attempts.push(cp.clone());
        let failed = disk.attempts.len() == disk.fail;
        if !failed || disk.persist_failure {
            disk.persisted = cp.clone();
        }
        if failed {
            Err(sawyer_runtime::protocol::Error::Storage(
                "matrix write failure".into(),
            ))
        } else {
            Ok(())
        }
    }
}
fn disk(cp: &Checkpoint, fail: usize, persist_failure: bool) -> Arc<Mutex<MatrixDisk>> {
    Arc::new(Mutex::new(MatrixDisk {
        persisted: Arc::new(cp.clone()),
        attempts: vec![],
        fail,
        persist_failure,
    }))
}
fn open(cp: Checkpoint, disk: Arc<Mutex<MatrixDisk>>) -> Result<Composition, Error> {
    compatible(&cp)?;
    let runtime = Runtime::open(cp, Box::new(MatrixStore(disk)))?;
    Ok(Composition::finish_open(
        runtime,
        None,
        Limits::default(),
        Arc::from("local"),
        probe::TraceSlot::noop(),
    )?
    .0)
}
fn persisted(disk: &Arc<Mutex<MatrixDisk>>) -> Arc<Checkpoint> {
    disk.lock().unwrap().persisted.clone()
}
fn assert_failed_boundary(
    disk: &Arc<Mutex<MatrixDisk>>,
    original: &Checkpoint,
    fail: usize,
    persisted_failure: bool,
) {
    let disk = disk.lock().unwrap();
    assert_eq!(
        disk.attempts.len(),
        fail,
        "fence must prevent later store calls"
    );
    let expected = if persisted_failure {
        disk.attempts[fail - 1].as_ref()
    } else if fail > 1 {
        disk.attempts[fail - 2].as_ref()
    } else {
        original
    };
    assert_eq!(
        disk.persisted.as_ref(),
        expected,
        "the failed write has exactly the selected old/new outcome"
    );
}
#[test]
fn every_open_settle_commit_failure_refuses_ready_and_reopens_without_consuming_held_input() {
    use phases::Case;
    for case in [
        Case::Ready,
        Case::Finishing,
        Case::Model,
        Case::FailedKeep,
        Case::Pending,
        Case::Authorizing,
        Case::WaitingApproval,
        Case::Prepared,
        Case::Running,
        Case::Terminal,
    ] {
        let mut source = phases::source(case);
        for id in ["h0", "h1"] {
            fixture::admit(&mut source, id, ControlKind::Steer(fixture::user(id)));
        }
        let baseline = disk(&source, 0, false);
        let session = open(source.clone(), baseline.clone()).unwrap();
        let commits = baseline.lock().unwrap().attempts.len();
        assert!(commits > 0, "{case:?}");
        println!(
            "open-settle {case:?}: {commits} commits, {} failure outcomes",
            2 * commits
        );
        drop(session);
        for fail in 1..=commits {
            for persists in [false, true] {
                let store = disk(&source, fail, persists);
                assert!(
                    open(source.clone(), store.clone()).is_err(),
                    "{case:?} commit {fail}, persists={persists}"
                );
                assert_failed_boundary(&store, &source, fail, persists);
                let saved = persisted(&store);
                let reopened = open((*saved).clone(), disk(&saved, 0, false)).unwrap();
                let view = reopened.held_inputs().unwrap();
                assert!(matches!(view.checkpoint.phase, Phase::Terminal(_)));
                assert!(!view.checkpoint.owner_active);
                for id in ["h0", "h1"] {
                    let before = source.controls.iter().find(|c| c.id.0 == id).unwrap();
                    let after = view
                        .checkpoint
                        .controls
                        .iter()
                        .find(|c| c.id.0 == id)
                        .unwrap();
                    assert!(!after.closed && !after.applied);
                    let mut expected = before.clone();
                    expected.run = after.run;
                    assert_eq!(
                        &expected, after,
                        "{case:?} commit {fail}: only scheduling run may transfer"
                    );
                    assert!(view.ids.contains(&after.id));
                }
            }
        }
    }
}
fn choice(drop_held: bool) -> HeldChoice {
    if !drop_held {
        return HeldChoice::Send;
    }
    HeldChoice::Drop(
        ["h0", "h1"]
            .into_iter()
            .map(|id| AdmittedDismissal {
                id: Id(format!("drop-{id}")),
                lane: Id("composition".into()),
                scope: "fixture".into(),
                principal: "person".into(),
                control: Id(id.into()),
                reason: "explicit drop".into(),
            })
            .collect(),
    )
}
fn new_input() -> AdmittedControl {
    AdmittedControl {
        id: Id("n0".into()),
        lane: Id("composition".into()),
        scope: "fixture".into(),
        principal: "person".into(),
        kind: ControlKind::Steer(fixture::user("n0")),
    }
}
#[test]
fn every_start_commit_failure_preserves_receipt_boundary_and_atomic_drop() {
    for drop_held in [false, true] {
        let source = fixture::natural(fixture::Natural::Held);
        let baseline = disk(&source, 0, false);
        let session = open(source.clone(), baseline.clone()).unwrap();
        baseline.lock().unwrap().attempts.clear();
        let provider = Arc::new(host::Provider::default());
        let StartOutcome::Started { stream, .. } = session
            .start(
                new_input(),
                choice(drop_held),
                host::configuration(provider),
            )
            .unwrap()
        else {
            panic!("started")
        };
        drop(stream);
        let commits = baseline.lock().unwrap().attempts.len();
        assert_eq!(
            commits, 4,
            "admission, claim, successor, unpolled owner release"
        );
        println!(
            "start drop_held={drop_held}: {commits} commits, {} failure outcomes",
            2 * commits
        );
        drop(session);
        for fail in 1..=commits {
            for persists in [false, true] {
                let store = disk(&source, 0, false);
                let session = open(source.clone(), store.clone()).unwrap();
                let original = persisted(&store);
                {
                    let mut d = store.lock().unwrap();
                    d.attempts.clear();
                    d.fail = fail;
                    d.persist_failure = persists;
                }
                let provider = Arc::new(host::Provider::default());
                let result = session.start(
                    new_input(),
                    choice(drop_held),
                    host::configuration(provider.clone()),
                );
                match result {
                    Err(Error::Runtime(_)) => {
                        assert_eq!(fail, 1, "no receipt before admission commits")
                    }
                    Ok(StartOutcome::AcceptedButNotStarted {
                        receipt,
                        completion,
                    }) => {
                        assert!((2..=3).contains(&fail));
                        assert_eq!(receipt.id.0, "n0");
                        assert_eq!(completion, Completion::StorageFailure);
                    }
                    Ok(StartOutcome::Started {
                        receipt,
                        stream,
                        completion,
                    }) => {
                        assert_eq!(fail, 4);
                        assert_eq!(receipt.id.0, "n0");
                        drop(stream);
                        assert_eq!(completion.read(), Completion::StorageFailure);
                    }
                    _ => panic!("unexpected start result"),
                }
                assert!(provider.requests.lock().unwrap().is_empty());
                assert!(session.0.runtime.fenced());
                let retry = crate::native_admission::start_native(
                    &session,
                    sawyer_ai::UserMessage {
                        content: sawyer_ai::UserContent::Text("another prompt".into()),
                        timestamp: 0,
                    },
                    HeldAction::Refuse,
                    host::configuration(provider.clone()),
                );
                assert!(matches!(
                    retry,
                    Err(crate::native_admission::NativeAdmissionError::Composition(
                        Error::Reopen
                    ))
                ));
                assert!(provider.requests.lock().unwrap().is_empty());
                assert_failed_boundary(&store, &original, fail, persists);
                let saved = persisted(&store);
                let input_saved = saved.controls.iter().any(|c| c.id.0 == "n0");
                for id in ["h0", "h1"] {
                    let c = saved.controls.iter().find(|c| c.id.0 == id).unwrap();
                    assert_eq!(
                        c.closed,
                        drop_held && input_saved,
                        "dismissal and new input commit together"
                    );
                    assert!(!c.applied);
                }
                drop(session);
                let reopened = open((*saved).clone(), disk(&saved, 0, false)).unwrap();
                let view = reopened.held_inputs().unwrap();
                assert_eq!(view.ids.contains(&Id("n0".into())), input_saved);
                assert_eq!(
                    view.checkpoint
                        .controls
                        .iter()
                        .filter(|c| c.id.0 == "n0")
                        .count(),
                    usize::from(input_saved)
                );
            }
        }
    }
}

#[test]
fn write_name_metadata_refusal_preserves_the_checkpoint_and_ready_gate() {
    let mut source = fixture::natural(fixture::Natural::Clean);
    // The generic test store permits this malformed Sawyer field. Profile
    // validation normally refuses it before a native composition opens.
    *source
        .host
        .inline_mut(sawyer_runtime_session::runtime_import::HEADER)
        .unwrap() = serde_json::Value::Null;
    let store = disk(&source, 0, false);
    let session = open(source, store.clone()).unwrap();
    let before = persisted(&store);
    let attempts = store.lock().unwrap().attempts.len();
    assert!(matches!(
        session.write_name("new"),
        Err(Error::Metadata(
            sawyer_runtime_session::metadata::MetadataError::Invalid(_)
        ))
    ));
    assert!(matches!(
        session.write_name_classified("new"),
        Err(NameWriteError::Warning(Error::Metadata(
            sawyer_runtime_session::metadata::MetadataError::Invalid(_)
        )))
    ));
    assert_eq!(store.lock().unwrap().attempts.len(), attempts);
    assert!(Arc::ptr_eq(&before, &persisted(&store)));
    assert_eq!(session.0.gate().unwrap().phase, GatePhase::Ready);
    assert!(!session.0.runtime.fenced());
}

#[test]
fn write_name_failed_commit_fences_before_a_competing_start() {
    use std::{sync::mpsc, thread, time::Duration};

    struct PausedStore {
        inner: MatrixStore,
        entered: mpsc::Sender<()>,
        resume: mpsc::Receiver<()>,
    }
    impl Store for PausedStore {
        fn durability(&self) -> Durability {
            self.inner.durability()
        }
        fn commit(&mut self, cp: &Checkpoint) -> Result<(), sawyer_runtime::protocol::Error> {
            self.commit_shared(&Arc::new(cp.clone()))
        }
        fn commit_shared(
            &mut self,
            cp: &Arc<Checkpoint>,
        ) -> Result<(), sawyer_runtime::protocol::Error> {
            if cp
                .host
                .inline(sawyer_runtime_session::runtime_import::HEADER)
                .unwrap()["name"]
                .as_str()
                == Some("renamed")
            {
                self.entered.send(()).unwrap();
                self.resume.recv_timeout(Duration::from_secs(10)).unwrap();
            }
            self.inner.commit_shared(cp)
        }
    }

    for persisted_failure in [false, true] {
        let source = fixture::natural(fixture::Natural::Clean);
        let store = disk(&source, 0, persisted_failure);
        let (entered, wait) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let runtime = Runtime::open(
            source.clone(),
            Box::new(PausedStore {
                inner: MatrixStore(store.clone()),
                entered,
                resume,
            }),
        )
        .unwrap();
        let (session, _) = Composition::finish_open(
            runtime,
            None,
            Limits::default(),
            Arc::from("local"),
            probe::TraceSlot::noop(),
        )
        .unwrap();
        let fail = store.lock().unwrap().attempts.len() + 1;
        store.lock().unwrap().fail = fail;
        thread::scope(|scope| {
            let writer = scope.spawn(|| session.write_name("renamed"));
            wait.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(matches!(
                session.0.gate.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            let (attempt, waiting) = mpsc::channel();
            let second = &session;
            let starter = scope.spawn(move || {
                let input = new_input();
                let configuration = host::configuration(Arc::new(host::Provider::default()));
                attempt.send(()).unwrap();
                matches!(
                    second.start(input, HeldChoice::None, configuration),
                    Err(Error::Reopen)
                )
            });
            waiting.recv_timeout(Duration::from_secs(10)).unwrap();
            release.send(()).unwrap();
            assert!(matches!(
                writer.join().unwrap(),
                Err(Error::Runtime(sawyer_runtime::protocol::Error::Storage(_)))
            ));
            assert!(starter.join().unwrap());
        });
        assert_eq!(session.0.gate().unwrap().phase, GatePhase::Fenced);
        assert!(matches!(session.write_name("again"), Err(Error::Reopen)));
        assert_failed_boundary(&store, &source, fail, persisted_failure);
        assert!(persisted(&store).controls.is_empty());
    }
}

#[test]
fn failed_acp_follow_up_fences_the_next_command_and_reopens_without_replay() {
    use crate::native_admission::RunControl;
    use sawyer_ai::{UserContent, UserMessage};

    for live in [false, true] {
        for persisted_failure in [false, true] {
            let source = fixture::natural(fixture::Natural::Clean);
            let store = disk(&source, 0, persisted_failure);
            let session = open(source, store.clone()).unwrap();
            let provider = Arc::new(host::Provider::default());
            let mut active = live.then(|| {
                let StartOutcome::Started { stream, .. } = session
                    .start(
                        new_input(),
                        HeldChoice::None,
                        host::configuration(provider.clone()),
                    )
                    .unwrap()
                else {
                    panic!("expected active ACP stream")
                };
                stream
            });
            let before = persisted(&store);
            {
                let mut d = store.lock().unwrap();
                d.attempts.clear();
                d.fail = 1;
            }
            for text in ["first follow-up", "retry while fenced"] {
                let follow = RunControl::FollowUp(UserMessage {
                    content: UserContent::Text(text.into()),
                    timestamp: 1,
                });
                let result = if let Some(stream) = &mut active {
                    stream.submit_control(follow).map(Some)
                } else {
                    session.submit_idle_control(follow)
                };
                assert!(result.is_err());
                assert!(session.0.runtime.fenced());
                assert_eq!(store.lock().unwrap().attempts.len(), 1);
            }
            let attempted = store.lock().unwrap().attempts[0]
                .controls
                .last()
                .unwrap()
                .id
                .clone();
            drop(active);
            drop(session);
            assert_eq!(store.lock().unwrap().attempts.len(), 1);
            let image = persisted(&store);
            assert_eq!(
                image.next_control - before.next_control,
                u64::from(persisted_failure)
            );
            let reopened = open((*image).clone(), store.clone()).unwrap();
            let held = reopened.held_inputs().unwrap();
            assert_eq!(
                held.ids.iter().filter(|id| **id == attempted).count(),
                usize::from(persisted_failure)
            );
            assert_eq!(
                persisted(&store)
                    .controls
                    .iter()
                    .filter(|c| {
                        matches!(&c.kind, ControlKind::FollowUp(_))
                            && c.sequence > before.next_control
                    })
                    .count(),
                usize::from(persisted_failure),
            );
            assert!(provider.requests.lock().unwrap().is_empty());
        }
    }
}
