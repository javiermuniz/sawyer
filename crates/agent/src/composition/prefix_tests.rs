//! Real composition-prefix seeds. Subsequent action traces remain a separate
//! obligation; no model state is installed here.
use super::tests::{fixture, host, tools};
use super::*;
use futures::{executor::block_on, FutureExt, StreamExt};
use quint_connect::{quint_test, switch, Config, Driver, Result, State, Step};
use sawyer_runtime::repository::native;
use std::{collections::BTreeSet, path::Path, sync::mpsc, thread::JoinHandle, time::Duration};
#[path = "../../tests/support/composition_model.rs"]
mod model;
use model::{bounded_id, Image};

#[derive(Clone, Copy)]
enum Prefix {
    ReadyUnknown,
    Admission,
    Unpolled,
    Finished,
    AfterSiblingCrash,
}
struct PrefixDriver {
    root: Option<tempfile::TempDir>,
    session: Option<Composition>,
    report: Option<OpenReport>,
    stream: Option<RunStream>,
    barrier: Option<probe::Observation>,
    release: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<StartOutcome>>,
    prior_claims: u64,
    trace: Arc<probe::TestTrace>,
    fault_fs: Arc<native::FaultFs>,
}
impl Drop for PrefixDriver {
    fn drop(&mut self) {
        self.clear();
    }
}
impl PrefixDriver {
    fn new() -> Self {
        Self {
            root: None,
            session: None,
            report: None,
            stream: None,
            barrier: None,
            release: None,
            worker: None,
            prior_claims: 0,
            trace: Arc::new(probe::TestTrace::default()),
            fault_fs: Arc::new(native::FaultFs::default()),
        }
    }
    fn clear(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
        if let Some(worker) = self.worker.take() {
            drop(worker.join().unwrap());
        }
        self.stream = None;
        self.session = None;
        self.report = None;
        self.barrier = None;
        self.root = None;
        self.prior_claims = 0;
    }
    fn build(&mut self, prefix: Prefix) {
        self.build_with_provider(prefix, Arc::new(host::Provider::default()));
    }
    fn build_with_provider(&mut self, prefix: Prefix, provider: Arc<dyn sawyer_ai::ApiProvider>) {
        self.build_with_configuration(prefix, host::configuration(provider));
    }
    fn build_with_configuration(&mut self, prefix: Prefix, configuration: Configuration) {
        self.clear();
        self.trace = Arc::new(probe::TestTrace::default());
        self.fault_fs = Arc::new(native::FaultFs::default());
        let root = tempfile::tempdir().unwrap();
        let limits = Limits {
            rounds: 3,
            parallel: 2,
            ..Limits::default()
        };
        let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            "fixture".into(),
            limits.clone(),
        ));
        if matches!(prefix, Prefix::AfterSiblingCrash) {
            self.prior_claims = crash_source(root.path());
            let repo = native::open_with_fs(
                root.path(),
                Path::new("folder"),
                "composition",
                profile,
                self.fault_fs.clone(),
            )
            .unwrap();
            let source = repo.read_checkpoint().unwrap().unwrap();
            assert!(source.owner_active);
            assert_eq!(
                source
                    .tools
                    .iter()
                    .filter(|t| matches!(t.state, ToolState::Running(_)))
                    .count(),
                1
            );
            assert_eq!(
                source
                    .tools
                    .iter()
                    .filter(|t| matches!(t.state, ToolState::Uncertain { .. }))
                    .count(),
                1
            );
            drop(source);
            let (session, report) = block_on(Composition::open_with_trace(
                repo,
                limits,
                Arc::from("local"),
                probe::TraceSlot::from_sink(self.trace.clone()),
            ))
            .unwrap();
            assert_eq!(report.unknown.len(), 2);
            self.root = Some(root);
            self.session = Some(session);
            self.report = Some(report);
            return;
        }
        let repo = native::open_with_fs(
            root.path(),
            Path::new("folder"),
            "composition",
            profile,
            self.fault_fs.clone(),
        )
        .unwrap();
        repo.create(fixture::natural(
            if matches!(prefix, Prefix::ReadyUnknown) {
                fixture::Natural::Interrupted
            } else {
                fixture::Natural::Held
            },
        ))
        .unwrap();
        let (session, report) = block_on(Composition::open_with_trace(
            repo,
            limits,
            Arc::from("local"),
            probe::TraceSlot::from_sink(self.trace.clone()),
        ))
        .unwrap();
        self.root = Some(root);
        self.report = Some(report);
        self.session = Some(session.clone());
        if matches!(prefix, Prefix::ReadyUnknown) {
            return;
        }
        let input = AdmittedControl {
            id: Id("n0".into()),
            lane: Id("composition".into()),
            scope: "fixture".into(),
            principal: "person".into(),
            kind: ControlKind::Steer(fixture::user("n0")),
        };
        if matches!(prefix, Prefix::Admission) {
            let (send, receive) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            self.release = Some(release);
            let trace = self.trace.clone();
            self.worker = Some(std::thread::spawn(move || {
                trace.with_observer(
                    move |view| {
                        if view.point == probe::Point::AdmissionCommitted {
                            send.send(view).unwrap();
                            match wait.recv_timeout(Duration::from_secs(30)) {
                                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
                                Err(mpsc::RecvTimeoutError::Timeout) => {
                                    panic!("trace barrier timed out")
                                }
                            }
                        }
                    },
                    || {
                        session
                            .start(input, HeldChoice::Send, configuration)
                            .unwrap()
                    },
                )
            }));
            self.barrier = Some(receive.recv_timeout(Duration::from_secs(30)).unwrap());
            return;
        }
        let StartOutcome::Started { mut stream, .. } = session
            .start(input, HeldChoice::Send, configuration)
            .unwrap()
        else {
            panic!("started")
        };
        if matches!(prefix, Prefix::Finished) {
            block_on(async {
                loop {
                    if matches!(
                        stream.next().await.expect("AgentEnd"),
                        sawyer_runtime_host::AgentEvent::AgentEnd { .. }
                    ) {
                        break;
                    }
                }
            });
        }
        self.stream = Some(stream);
    }
}
impl State<PrefixDriver> for Image {
    fn from_driver(d: &PrefixDriver) -> Result<Self> {
        let session = d.session.as_ref().unwrap();
        let (phase, next_ticket, captured) = if let Some(view) = &d.barrier {
            (view.phase, view.next_ticket, view.held.clone())
        } else {
            let gate = session.0.gate().unwrap();
            (gate.phase, gate.next_ticket, gate.held.clone())
        };
        let cp = if let Some(view) = &d.barrier {
            view.checkpoint.clone()
        } else if phase == GatePhase::Fenced {
            // The fenced owner cannot read its checkpoint. Observe the durable
            // image through the same read-only boundary used for export.
            let path = d
                .root
                .as_ref()
                .unwrap()
                .path()
                .join("folder/.runtime/composition.session");
            let profile = sawyer_runtime_session::runtime_profile::SawyerProfile::new(
                "fixture".into(),
                session.0.limits.clone(),
            );
            sawyer_runtime_session::read_only::read_canonical(&path, "composition", &profile)?
                .checkpoint
                .as_arc()
                .clone()
        } else {
            session.0.runtime.snapshot_shared()?
        };
        let mut image = Image::unopened(&cp, true);
        image.settled = true;
        image.report_returned = d.report.is_some();
        image.report = if d.report.as_ref().is_some_and(|r| !r.unknown.is_empty()) {
            BTreeSet::from([0])
        } else {
            BTreeSet::new()
        };
        image.held = cp
            .controls
            .iter()
            .filter(|c| captured.contains_key(&c.id) && !c.applied && !c.closed)
            .filter_map(|c| bounded_id(&c.id))
            .collect();
        image.outcome = match &cp.phase {
            Phase::Terminal(Terminal::Cancelled) => "cancelled",
            _ => "completed",
        }
        .into();
        image.stage = if phase == GatePhase::Fenced {
            "fenced"
        } else if d.barrier.is_some() {
            "admitted"
        } else if d.stream.is_some() {
            if matches!(cp.phase, Phase::Terminal(_)) {
                "finished"
            } else {
                "running"
            }
        } else {
            "ready"
        }
        .into();
        // The caller supplied Send and n0 in each prefix that has a start.
        // These are recorded external inputs, not fields copied from Quint.
        if d.barrier.is_some() || d.stream.is_some() || d.prior_claims > 0 {
            image.request = 2;
            image.choice = "send".into();
            image.released = captured.keys().filter_map(bounded_id).collect();
            image.after_close = cp
                .controls
                .iter()
                .filter(|c| c.id.0 == "n0" && !c.applied && !c.closed)
                .filter_map(|c| bounded_id(&c.id))
                .collect();
        }
        if d.prior_claims > 0 {
            image.crashed = true;
            image.reopened = true;
            image.sibling = cp.tools.iter().any(|t| {
                t.call.id.0 == "sibling" && matches!(t.state, ToolState::Uncertain { .. })
            });
            image.cooperative = false;
            image.next_ticket = (d.prior_claims + next_ticket).try_into()?;
        }
        if let GatePhase::Running(ticket) = phase {
            image.active = ticket.try_into()?;
            image.streams.insert(image.active);
            image.next_ticket = next_ticket.try_into()?;
            assert_eq!(
                d.stream.as_ref().unwrap().completion().read(),
                Completion::NotFinished
            );
            // The stream reservation includes the final presentation drain,
            // even when Controller has already released the kernel Owner.
            image.owners.insert(image.active);
        } else {
            assert!(
                !cp.owner_active,
                "owner without a start/settle call or stream"
            );
        }
        Ok(image)
    }
}
impl Driver for PrefixDriver {
    type State = Image;
    fn config() -> Config {
        Config {
            state: &["session_composition_prefix_trace::session_composition_protocol::k"],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            initReadyUnknown=>self.build(Prefix::ReadyUnknown),
            initAdmissionCommitted=>self.build(Prefix::Admission),
            initStreamUnpolled=>self.build(Prefix::Unpolled),
            initFinishedObserved=>self.build(Prefix::Finished),
            initReadyAfterSibling=>self.build(Prefix::AfterSiblingCrash),
        })
    }
}

const CRASH_ROOT: &str = "SAWYER_U5_COMPOSITION_CRASH_ROOT";
fn crash_source(root: &Path) -> u64 {
    use std::io::{BufRead, Read, Write};
    use std::process::{Command, Stdio};
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "composition::platform_prefix_tests::crash_with_unknown_and_running_sibling_source",
            "--nocapture",
        ])
        .env(CRASH_ROOT, root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut claims = BTreeSet::new();
    let (local_ticket, next_ticket) = loop {
        let mut line = String::new();
        assert_ne!(
            output.read_line(&mut line).unwrap(),
            0,
            "child did not reach crash boundary"
        );
        if let Some(value) = line.trim().strip_prefix("U5_CLAIM ") {
            assert!(
                claims.insert(value.parse::<u64>().unwrap()),
                "duplicate observed claim"
            );
        } else if let Some(value) = line.trim().strip_prefix("U5_CRASH_TICKET ") {
            let values: Vec<u64> = value
                .split_whitespace()
                .map(|v| v.parse().unwrap())
                .collect();
            assert_eq!(values.len(), 2);
            break (values[0], values[1]);
        }
    };
    assert_eq!(next_ticket, local_ticket + 1);
    assert!(claims.contains(&local_ticket));
    assert_eq!(next_ticket, claims.len() as u64);
    child.stdin.take().unwrap().write_all(b"X").unwrap();
    let mut rest = String::new();
    output.read_to_string(&mut rest).unwrap();
    assert!(child.wait().unwrap().success(), "{rest}");
    next_ticket
}

#[test]
fn crash_with_unknown_and_running_sibling_source() {
    use std::io::{Read, Write};
    let Some(root) = std::env::var_os(CRASH_ROOT) else {
        return;
    };
    let limits = Limits {
        rounds: 3,
        parallel: 2,
        ..Limits::default()
    };
    let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
        "fixture".into(),
        limits.clone(),
    ));
    let repo = native::open(
        Path::new(&root),
        Path::new("folder"),
        "composition",
        profile,
    )
    .unwrap();
    repo.create(fixture::natural(fixture::Natural::Held))
        .unwrap();
    let trace = Arc::new(probe::TestTrace::default());
    let (session, _) = block_on(Composition::open_with_trace(
        repo,
        limits,
        Arc::from("local"),
        probe::TraceSlot::from_sink(trace.clone()),
    ))
    .unwrap();
    let mut external = tools::Inputs::new(true, false);
    let configuration = external.configure(host::configuration(external.provider.clone()));
    let input = AdmittedControl {
        id: Id("n0".into()),
        lane: Id("composition".into()),
        scope: "fixture".into(),
        principal: "person".into(),
        kind: ControlKind::Steer(fixture::user("n0")),
    };
    trace.with_observer(
        move |view| {
            if view.point == probe::Point::OwnerClaimed {
                assert!(view.checkpoint.owner_active);
                println!("U5_CLAIM {}", view.next_ticket);
                std::io::stdout().flush().unwrap();
            }
            if view.point == probe::Point::UnknownObserved {
                assert_eq!(
                    view.checkpoint
                        .tools
                        .iter()
                        .filter(|t| matches!(t.state, ToolState::Running(_)))
                        .count(),
                    1
                );
                assert_eq!(
                    view.checkpoint
                        .tools
                        .iter()
                        .filter(|t| matches!(t.state, ToolState::Uncertain { .. }))
                        .count(),
                    1
                );
                let GatePhase::Running(ticket) = view.phase else {
                    panic!("running")
                };
                println!("U5_CRASH_TICKET {ticket} {}", view.next_ticket);
                std::io::stdout().flush().unwrap();
                let mut command = [0];
                std::io::stdin().read_exact(&mut command).unwrap();
                assert_eq!(command, [b'X']);
                // Process loss, deliberately no Rust destructor or owner release.
                std::process::exit(0);
            }
        },
        || {
            let StartOutcome::Started { mut stream, .. } = session
                .start(input, HeldChoice::Send, configuration)
                .unwrap()
            else {
                panic!("started")
            };
            for _ in 0..200 {
                if external.tool.calls.lock().unwrap().len() == 2 {
                    break;
                }
                let _ = stream.next().now_or_never();
            }
            assert_eq!(external.tool.calls.lock().unwrap().len(), 2);
            external.lose_unknown();
            block_on(async { while stream.next().await.is_some() {} });
            panic!("crash boundary was not reached");
        },
    );
}

#[quint_test(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_prefix_trace",
    test = "refine_afterSiblingTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_prefix_after_sibling() -> impl Driver {
    PrefixDriver::new()
}

#[test]
fn successor_after_crashed_sibling_starts_fresh_and_archives_unknowns() {
    let mut driver = PrefixDriver::new();
    driver.build(Prefix::AfterSiblingCrash);
    let session = driver.session.as_ref().unwrap();
    let provider = Arc::new(host::Provider::default());
    let input = AdmittedControl {
        id: Id("n1".into()),
        lane: Id("composition".into()),
        scope: "fixture".into(),
        principal: "person".into(),
        kind: ControlKind::Steer(fixture::user("n1")),
    };
    let StartOutcome::Started {
        stream, completion, ..
    } = session
        .start(
            input,
            HeldChoice::None,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("new successor")
    };
    block_on(stream.collect::<Vec<_>>());
    assert_eq!(completion.read(), Completion::CompletedStored);
    let cp = session.0.runtime.snapshot_shared().unwrap();
    assert!(cp.tools.is_empty());
    assert_eq!(cp.unknown_archive.len(), 2);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert!(!cp.owner_active);
}
#[quint_test(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_prefix_trace",
    test = "refine_readyUnknownTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_prefix_ready_unknown() -> impl Driver {
    PrefixDriver::new()
}
#[quint_test(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_prefix_trace",
    test = "refine_admittedTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_prefix_admitted() -> impl Driver {
    PrefixDriver::new()
}
#[quint_test(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_prefix_trace",
    test = "refine_unpolledTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_prefix_unpolled() -> impl Driver {
    PrefixDriver::new()
}
#[quint_test(
    spec = "../../specs/agent-runtime/session_composition_trace.qnt",
    main = "session_composition_prefix_trace",
    test = "refine_finishedTest",
    max_samples = 1
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_session_composition_prefix_finished() -> impl Driver {
    PrefixDriver::new()
}

#[path = "action_tests.rs"]
mod actions;

#[path = "start_action_tests.rs"]
mod starts;

#[path = "open_action_tests.rs"]
mod opens;

#[path = "drop_action_tests.rs"]
mod drops;

#[path = "unknown_action_tests.rs"]
mod unknown_actions;

#[path = "name_action_tests.rs"]
mod names;
