//! Kernel reachability prerequisite for the composition trace driver. The
//! five composition prefixes and whole model projection are separate evidence.
#![allow(clippy::unwrap_used)]
#[path = "support/composition_fixture.rs"]
mod fixture;
#[path = "support/composition_host.rs"]
mod host;

use fixture::{natural, Natural};
use futures::{executor::block_on, StreamExt};
use sawyer_agent::composition::{Completion, Composition, Error, HeldChoice, StartOutcome};
use sawyer_runtime::protocol::{AdmittedControl, AdmittedDismissal, ControlKind, Id, Limits};
use sawyer_runtime::{
    checkpoint::{Phase, ToolState},
    protocol::{ControlClass, StreamResolution, Terminal},
    store::{MemoryStore, Runtime},
};
use std::sync::Arc;

fn input(id: &str) -> AdmittedControl {
    AdmittedControl {
        id: Id(id.into()),
        lane: Id("composition".into()),
        scope: "fixture".into(),
        principal: "person".into(),
        kind: ControlKind::Steer(fixture::user(id)),
    }
}
fn open(kind: Natural) -> Composition {
    block_on(Composition::ephemeral(
        natural(kind),
        Limits::default(),
        Arc::from("local"),
    ))
    .unwrap()
    .0
}

#[test]
fn six_natural_inputs_are_built_by_kernel_transitions() {
    for kind in [
        Natural::Clean,
        Natural::Held,
        Natural::Mixed,
        Natural::Interrupted,
        Natural::ForeignPolicy,
        Natural::ChosenReset,
    ] {
        let cp = natural(kind);
        cp.validate().unwrap();
        let queued: Vec<_> = cp
            .controls
            .iter()
            .filter(|c| !c.closed && !c.applied)
            .map(|c| (c.id.0.as_str(), c.kind.class()))
            .collect();
        match kind {
            Natural::Clean | Natural::ForeignPolicy => assert!(queued.is_empty()),
            Natural::Held | Natural::Interrupted => assert_eq!(
                queued,
                vec![("h0", ControlClass::Steer), ("h1", ControlClass::Steer)]
            ),
            Natural::Mixed => assert_eq!(
                queued,
                vec![("h0", ControlClass::Steer), ("h1", ControlClass::FollowUp)]
            ),
            Natural::ChosenReset => assert!(queued.is_empty()),
        }
        assert_eq!(
            cp.execution_policy() == &fixture::local_policy(),
            !matches!(kind, Natural::ForeignPolicy)
        );
        assert_eq!(cp.policy_revision, "foreign-revision");
        match kind {
            Natural::Interrupted => {
                assert_eq!(cp.tools.len(), 1);
                assert!(matches!(cp.tools[0].state, ToolState::Running(_)));
                assert!(!matches!(cp.phase, Phase::Terminal(_)));
                assert!(cp.owner_active);
            }
            Natural::ChosenReset => assert!(matches!(
                cp.phase,
                Phase::ModelFailed {
                    chosen_resolution: Some(StreamResolution::Reset),
                    ..
                }
            )),
            _ => {
                assert_eq!(cp.phase, Phase::Terminal(Terminal::Completed));
                assert!(!cp.owner_active);
            }
        }
    }
}

#[test]
fn interrupted_source_is_running_before_open_and_uncertain_after_recovery() {
    let before = natural(Natural::Interrupted);
    let controls = before.controls.clone();
    let runtime = Runtime::open(before, Box::new(MemoryStore)).unwrap();
    let recovered = runtime.snapshot_shared().unwrap();
    assert!(matches!(
        recovered.tools[0].state,
        ToolState::Uncertain { .. }
    ));
    assert_eq!(recovered.controls, controls);
    assert!(!recovered.owner_active);
}

#[test]
fn reset_choice_survives_recovery_and_is_not_a_sawyer_keep_state() {
    let runtime = Runtime::open(natural(Natural::ChosenReset), Box::new(MemoryStore)).unwrap();
    assert!(matches!(
        runtime.snapshot_shared().unwrap().phase,
        Phase::ModelFailed {
            chosen_resolution: Some(StreamResolution::Reset),
            ..
        }
    ));
}

#[test]
fn session_import_uses_the_composition_execution_policy() {
    let doc = sawyer_runtime_session::session::legacy::LegacyDocument::decode(
        b"{\"type\":\"session\",\"version\":3,\"id\":\"composition\",\"timestamp\":\"created\",\"cwd\":\"fixture\"}\n",
        "composition",
    ).unwrap();
    let cp = sawyer_runtime_session::runtime_import::convert(&doc, "fixture", Default::default())
        .unwrap();
    assert_eq!(cp.execution_policy(), &fixture::local_policy());
}

#[test]
fn default_refuses_held_inputs_before_admission() {
    for (kind, choice) in [
        (Natural::Held, HeldChoice::None),
        (Natural::Mixed, HeldChoice::None),
    ] {
        let session = open(kind);
        let before = session.held_inputs().unwrap().checkpoint;
        let provider = Arc::new(host::Provider::default());
        assert!(matches!(
            session.start(input("n0"), choice, host::configuration(provider.clone())),
            Err(Error::Held)
        ));
        assert_eq!(*session.held_inputs().unwrap().checkpoint, *before);
        assert!(provider.requests.lock().unwrap().is_empty());
    }
}

#[test]
fn held_send_claims_without_application_and_then_sends_in_order() {
    let session = open(Natural::Mixed);
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::Started {
        receipt,
        mut stream,
        completion,
    } = session
        .start(
            input("n0"),
            HeldChoice::Send,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("started")
    };
    assert_eq!(receipt.id.0, "n0");
    assert_eq!(
        session.held_inputs().unwrap().ids,
        vec![Id("h0".into()), Id("h1".into())]
    );
    assert_eq!(completion.read(), Completion::NotFinished);
    assert!(provider.requests.lock().unwrap().is_empty());
    assert!(session.held_inputs().unwrap().checkpoint.tools.is_empty());
    // A committed application removes the held view even while the final
    // presentation drain still owns the stream reservation.
    block_on(async {
        while !session
            .held_inputs()
            .unwrap()
            .checkpoint
            .controls
            .iter()
            .any(|c| c.id.0 == "h0" && c.applied)
        {
            stream.next().await.expect("input application");
        }
    });
    assert!(session.held_inputs().unwrap().ids.is_empty());
    block_on(async { while stream.next().await.is_some() {} });
    assert_eq!(completion.read(), Completion::CompletedVolatile);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let text: Vec<_> = requests[0]
        .messages
        .iter()
        .filter_map(|m| match m {
            sawyer_ai::Message::User(u) => match &u.content {
                sawyer_ai::UserContent::Text(t) => Some(t.as_str()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(text, ["h0", "h1", "n0"]);
    assert!(session.held_inputs().unwrap().ids.is_empty());
}

#[test]
fn unpolled_drop_preserves_held_and_requires_reopen() {
    let session = open(Natural::Mixed);
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::Started {
        stream, completion, ..
    } = session
        .start(
            input("n0"),
            HeldChoice::Send,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("started")
    };
    drop(stream);
    assert_eq!(completion.read(), Completion::DroppedEarly);
    let view = session.held_inputs().unwrap();
    assert!(!view.checkpoint.owner_active);
    assert_eq!(view.ids.len(), 2);
    assert!(provider.requests.lock().unwrap().is_empty());
    assert!(matches!(
        session.start(input("n1"), HeldChoice::Send, host::configuration(provider)),
        Err(Error::Reopen)
    ));
    let (reopened, _) = block_on(Composition::ephemeral(
        (*view.checkpoint).clone(),
        Limits::default(),
        Arc::from("local"),
    ))
    .unwrap();
    assert_eq!(
        reopened.held_inputs().unwrap().ids,
        vec![Id("h0".into()), Id("h1".into()), Id("n0".into())]
    );
}

#[test]
fn drop_is_atomic_with_new_input_and_covers_only_captured_ids() {
    let session = open(Natural::Mixed);
    let provider = Arc::new(host::Provider::default());
    let requests = ["h0", "h1"]
        .into_iter()
        .map(|id| AdmittedDismissal {
            id: Id(format!("drop-{id}")),
            lane: Id("composition".into()),
            scope: "fixture".into(),
            principal: "person".into(),
            control: Id(id.into()),
            reason: "explicit drop".into(),
        })
        .collect();
    let StartOutcome::Started {
        stream, completion, ..
    } = session
        .start(
            input("n0"),
            HeldChoice::Drop(requests),
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("started")
    };
    let cp = session.held_inputs().unwrap().checkpoint;
    assert!(cp
        .controls
        .iter()
        .filter(|c| c.id.0.starts_with('h'))
        .all(|c| c.closed && !c.applied));
    assert!(!cp.controls.iter().find(|c| c.id.0 == "n0").unwrap().closed);
    block_on(stream.collect::<Vec<_>>());
    assert_eq!(completion.read(), Completion::CompletedVolatile);
    assert_eq!(provider.requests.lock().unwrap()[0].messages.len(), 1);
}

#[test]
fn running_source_settles_and_reports_without_replaying_work() {
    let (session, report) = block_on(Composition::ephemeral(
        natural(Natural::Interrupted),
        Limits::default(),
        Arc::from("local"),
    ))
    .unwrap();
    assert_eq!(report.unknown.len(), 1);
    assert_eq!(report.unknown[0].id.0, "unknown");
    assert_eq!(
        session.no_input().unwrap(),
        Completion::NotStarted(sawyer_runtime::protocol::SuccessorBlock::UnresolvedTools)
    );
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::Started {
        stream, completion, ..
    } = session
        .start(
            input("n0"),
            HeldChoice::Send,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("started")
    };
    block_on(stream.collect::<Vec<_>>());
    assert_eq!(completion.read(), Completion::CompletedVolatile);
    let cp = session.held_inputs().unwrap().checkpoint;
    assert!(cp.tools.is_empty());
    assert_eq!(cp.unknown_archive.len(), 1);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[test]
fn incompatible_images_refuse_before_execution() {
    assert!(matches!(
        block_on(Composition::ephemeral(
            natural(Natural::ForeignPolicy),
            Limits::default(),
            Arc::from("local")
        )),
        Err(Error::Policy)
    ));
    assert!(matches!(
        block_on(Composition::ephemeral(
            natural(Natural::ChosenReset),
            Limits::default(),
            Arc::from("local")
        )),
        Err(Error::Reset)
    ));
}

#[test]
fn held_view_preserves_admission_order_not_identifier_order() {
    let mut cp = natural(Natural::Clean);
    fixture::admit(
        &mut cp,
        "z-first",
        ControlKind::Steer(fixture::user("z-first")),
    );
    fixture::admit(
        &mut cp,
        "a-second",
        ControlKind::Steer(fixture::user("a-second")),
    );
    let (session, _) = block_on(Composition::ephemeral(
        cp,
        Limits::default(),
        Arc::from("local"),
    ))
    .unwrap();
    assert_eq!(
        session.held_inputs().unwrap().ids,
        vec![Id("z-first".into()), Id("a-second".into())]
    );
}

#[test]
fn invalid_second_dismissal_rolls_back_the_entire_start() {
    let session = open(Natural::Held);
    let before = session.held_inputs().unwrap().checkpoint;
    let requests = ["h0", "h1"]
        .into_iter()
        .map(|id| AdmittedDismissal {
            id: Id(format!("drop-{id}")),
            lane: Id("composition".into()),
            scope: "fixture".into(),
            principal: if id == "h1" {
                String::new()
            } else {
                "person".into()
            },
            control: Id(id.into()),
            reason: "explicit drop".into(),
        })
        .collect();
    assert!(session
        .start(
            input("n0"),
            HeldChoice::Drop(requests),
            host::configuration(Arc::new(host::Provider::default()))
        )
        .is_err());
    assert_eq!(*session.held_inputs().unwrap().checkpoint, *before);
    assert_eq!(session.held_inputs().unwrap().ids.len(), 2);
}

#[test]
fn clean_round_limit_keeps_its_own_completion_and_no_run_error() {
    let limits = Limits {
        rounds: 0,
        ..Limits::default()
    };
    let (session, _) = block_on(Composition::ephemeral(
        natural(Natural::Clean),
        limits,
        Arc::from("local"),
    ))
    .unwrap();
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::Started {
        stream, completion, ..
    } = session
        .start(
            input("n0"),
            HeldChoice::None,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("started")
    };
    let events = block_on(stream.collect::<Vec<_>>());
    assert!(events
        .iter()
        .any(|e| matches!(e, sawyer_runtime_host::AgentEvent::MaxTurns { .. })));
    assert!(!events.iter().any(|e| matches!(
        e,
        sawyer_runtime_host::AgentEvent::RunError { .. }
            | sawyer_runtime_host::AgentEvent::RunBlocked { .. }
    )));
    assert_eq!(
        completion.read(),
        Completion::BudgetEnd(Some(sawyer_runtime::protocol::BudgetReason::ModelRounds))
    );
    assert!(provider.requests.lock().unwrap().is_empty());
    assert_eq!(
        session.no_input().unwrap(),
        Completion::NotStarted(sawyer_runtime::protocol::SuccessorBlock::Budget)
    );
}

#[test]
fn repeated_applied_input_returns_its_receipt_without_starting_another_run() {
    let session = open(Natural::Clean);
    assert_eq!(
        session.no_input().unwrap(),
        Completion::NotStarted(sawyer_runtime::protocol::SuccessorBlock::NoPendingMessage)
    );
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::Started {
        receipt, stream, ..
    } = session
        .start(
            input("n0"),
            HeldChoice::None,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("started")
    };
    block_on(stream.collect::<Vec<_>>());
    let StartOutcome::AcceptedButNotStarted {
        receipt: repeated,
        completion,
    } = session
        .start(
            input("n0"),
            HeldChoice::None,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("already applied input must not run twice")
    };
    assert_eq!(repeated.id, receipt.id);
    assert_eq!(repeated.sequence, receipt.sequence);
    assert_eq!(repeated.admission_run, receipt.admission_run);
    assert!(repeated.applied);
    assert_eq!(
        completion,
        Completion::NotStarted(sawyer_runtime::protocol::SuccessorBlock::NoPendingMessage)
    );
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert!(!session.held_inputs().unwrap().checkpoint.owner_active);
    assert!(matches!(session.no_input(), Err(Error::Reopen)));
}

#[test]
fn eof_failure_is_published_after_release_and_allows_a_new_prompt() {
    struct Eof;
    impl sawyer_ai::ApiProvider for Eof {
        fn api(&self) -> &str {
            "fixture"
        }
        fn stream(
            &self,
            _: &sawyer_ai::Model,
            _: &sawyer_ai::Context,
            _: sawyer_ai::StreamOptions,
        ) -> sawyer_ai::AssistantMessageEventStream {
            sawyer_ai::AssistantMessageEventStream::new(futures::stream::empty())
        }
        fn stream_simple(
            &self,
            m: &sawyer_ai::Model,
            c: &sawyer_ai::Context,
            o: sawyer_ai::SimpleStreamOptions,
        ) -> sawyer_ai::AssistantMessageEventStream {
            self.stream(m, c, o.base)
        }
    }
    let session = open(Natural::Clean);
    let StartOutcome::Started {
        mut stream,
        completion,
        ..
    } = session
        .start(
            input("n0"),
            HeldChoice::None,
            host::configuration(Arc::new(Eof)),
        )
        .unwrap()
    else {
        panic!("started")
    };
    let mut errors = vec![];
    block_on(async {
        while let Some(event) = stream.next().await {
            assert_eq!(completion.read(), Completion::NotFinished);
            if let sawyer_runtime_host::AgentEvent::RunError { error } = event {
                errors.push(error);
            }
        }
    });
    drop(stream);
    assert_eq!(errors, vec!["model stream ended without completion"]);
    assert_eq!(completion.read(), Completion::RunFailed(errors.remove(0)));
    assert!(!session.held_inputs().unwrap().checkpoint.owner_active);
    let provider = Arc::new(host::Provider::default());
    let StartOutcome::Started {
        stream, completion, ..
    } = session
        .start(
            input("n1"),
            HeldChoice::None,
            host::configuration(provider.clone()),
        )
        .unwrap()
    else {
        panic!("new prompt starts a successor")
    };
    block_on(stream.collect::<Vec<_>>());
    assert_eq!(completion.read(), Completion::CompletedVolatile);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[test]
fn successor_uses_local_limits_even_when_stored_limits_are_lower_or_higher() {
    for (stored, local, should_call) in [(0, 1, true), (100, 0, false)] {
        let cp = fixture::natural_with_limits(
            Natural::Clean,
            Limits {
                rounds: stored,
                tools: 100,
                parallel: 8,
                model_retries: 10,
                nested: 100,
            },
        );
        let local_limits = Limits {
            rounds: local,
            tools: 2,
            parallel: 1,
            model_retries: 0,
            nested: 2,
        };
        let (session, _) = block_on(Composition::ephemeral(
            cp,
            local_limits.clone(),
            Arc::from("local"),
        ))
        .unwrap();
        let provider = Arc::new(host::Provider::default());
        let StartOutcome::Started { stream, .. } = session
            .start(
                input("n0"),
                HeldChoice::None,
                host::configuration(provider.clone()),
            )
            .unwrap()
        else {
            panic!("started")
        };
        assert_eq!(
            session.held_inputs().unwrap().checkpoint.limits,
            local_limits
        );
        assert!(provider.requests.lock().unwrap().is_empty());
        block_on(stream.collect::<Vec<_>>());
        assert_eq!(!provider.requests.lock().unwrap().is_empty(), should_call);
    }
}

#[test]
fn configuration_selected_after_start_only_reaches_the_next_run() {
    let session = open(Natural::Clean);
    let first = Arc::new(host::Provider::default());
    let second = Arc::new(host::Provider::default());
    let StartOutcome::Started { stream, .. } = session
        .start(
            input("n0"),
            HeldChoice::None,
            host::configuration(first.clone()),
        )
        .unwrap()
    else {
        panic!("started")
    };
    let next_configuration = host::configuration(second.clone());
    block_on(stream.collect::<Vec<_>>());
    assert_eq!(first.requests.lock().unwrap().len(), 1);
    assert!(second.requests.lock().unwrap().is_empty());
    let StartOutcome::Started { stream, .. } = session
        .start(input("n1"), HeldChoice::None, next_configuration)
        .unwrap()
    else {
        panic!("started")
    };
    block_on(stream.collect::<Vec<_>>());
    assert_eq!(first.requests.lock().unwrap().len(), 1);
    assert_eq!(second.requests.lock().unwrap().len(), 1);
}

#[test]
fn dropping_an_exhausted_old_stream_cannot_clear_the_next_ticket() {
    let session = open(Natural::Clean);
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
    block_on(async { while stream.next().await.is_some() {} });
    assert_eq!(completion.read(), Completion::CompletedVolatile);
    let StartOutcome::Started {
        stream: next,
        completion: next_completion,
        ..
    } = session
        .start(
            input("n1"),
            HeldChoice::None,
            host::configuration(Arc::new(host::Provider::default())),
        )
        .unwrap()
    else {
        panic!("started")
    };
    drop(stream);
    assert_eq!(next_completion.read(), Completion::NotFinished);
    assert!(matches!(
        session.start(
            input("n2"),
            HeldChoice::None,
            host::configuration(Arc::new(host::Provider::default()))
        ),
        Err(Error::Runtime(sawyer_runtime::protocol::Error::Busy))
    ));
    assert!(!session
        .held_inputs()
        .unwrap()
        .checkpoint
        .controls
        .iter()
        .any(|c| c.id.0 == "n2"));
    block_on(next.collect::<Vec<_>>());
    assert_eq!(next_completion.read(), Completion::CompletedVolatile);
}

#[test]
fn invalid_start_inputs_and_configuration_leave_the_checkpoint_unchanged() {
    let session = open(Natural::Clean);
    let before = session.held_inputs().unwrap().checkpoint;
    for field in ["lane", "scope", "kind", "configuration"] {
        let mut request = input("n0");
        let provider = Arc::new(host::Provider::default());
        let mut configuration = host::configuration(provider.clone());
        match field {
            "lane" => request.lane = Id("wrong".into()),
            "scope" => request.scope = "wrong".into(),
            "kind" => request.kind = ControlKind::Cancel,
            "configuration" => configuration.model.model.api = "wrong".into(),
            _ => unreachable!(),
        }
        let result = session.start(request, HeldChoice::None, configuration);
        if field == "configuration" {
            assert!(matches!(result, Err(Error::Configuration(_))));
        } else {
            assert!(matches!(result, Err(Error::Input(_))));
        }
        assert_eq!(*session.held_inputs().unwrap().checkpoint, *before);
        assert!(provider.requests.lock().unwrap().is_empty());
    }
}

#[test]
fn invalid_held_drop_sets_and_unknown_drop_leave_all_inputs_held() {
    let session = open(Natural::Held);
    let before = session.held_inputs().unwrap().checkpoint;
    for ids in [vec!["h0", "h0"], vec!["h0"], vec!["h0", "other"]] {
        let requests = ids
            .into_iter()
            .enumerate()
            .map(|(n, id)| AdmittedDismissal {
                id: Id(format!("drop-{n}")),
                lane: Id("composition".into()),
                scope: "fixture".into(),
                principal: "person".into(),
                control: Id(id.into()),
                reason: "drop".into(),
            })
            .collect();
        assert!(matches!(
            session.start(
                input("n0"),
                HeldChoice::Drop(requests),
                host::configuration(Arc::new(host::Provider::default()))
            ),
            Err(Error::Input(_))
        ));
        assert_eq!(*session.held_inputs().unwrap().checkpoint, *before);
    }
    let unknown = open(Natural::Interrupted);
    let before = unknown.held_inputs().unwrap().checkpoint;
    assert!(matches!(
        unknown.start(
            input("n0"),
            HeldChoice::Drop(vec![]),
            host::configuration(Arc::new(host::Provider::default()))
        ),
        Err(Error::Unknown)
    ));
    assert_eq!(*unknown.held_inputs().unwrap().checkpoint, *before);
}

#[test]
fn no_input_does_not_start_an_eligible_held_queue() {
    let session = open(Natural::Held);
    let before = session.held_inputs().unwrap().checkpoint;
    assert_eq!(before.successor_blocker(), None);
    assert_eq!(
        session.no_input().unwrap(),
        Completion::NotStarted(sawyer_runtime::protocol::SuccessorBlock::NoPendingMessage)
    );
    assert_eq!(*session.held_inputs().unwrap().checkpoint, *before);
}

#[test]
fn zero_parallel_limit_refuses_before_open_settlement() {
    assert!(matches!(
        block_on(Composition::ephemeral(
            natural(Natural::Held),
            Limits {
                parallel: 0,
                ..Limits::default()
            },
            Arc::from("local")
        )),
        Err(Error::Input("parallel limit must be nonzero"))
    ));
}

mod platform_tests {
    use super::*;
    use sawyer_runtime::repository::native;
    use std::path::Path;

    #[test]
    fn written_name_is_listed_exported_and_reopened_for_new_and_imported_sessions() {
        use sawyer_runtime_session::{
            owned::{Initial, SessionService},
            read_only::{capture_prefix, decode_canonical},
            runtime_archive::active_tree,
            runtime_import::Settings,
            runtime_profile::{ListHeader, SawyerProfile},
            session::SessionEntry,
        };
        use std::io::Read;

        for import in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let folder = Path::new("folder");
            let limits = Limits::default();
            let profile = SawyerProfile::new("fixture".into(), limits.clone());
            let service = SessionService::new(
                root.path().into(),
                folder.into(),
                "fixture".into(),
                limits.clone(),
            );
            let id = "composition";
            let repo = if import {
                let source = root.path().join(folder).join("previous.jsonl");
                std::fs::create_dir(root.path().join(folder)).unwrap();
                std::fs::write(&source, concat!(
                    "{\"type\":\"session\",\"version\":3,\"id\":\"composition\",\"timestamp\":\"then\",\"cwd\":\"work\"}\n",
                    "{\"type\":\"message\",\"id\":\"user1\",\"parentId\":null,\"timestamp\":\"then\",\"message\":{\"role\":\"user\",\"content\":\"original prompt\",\"timestamp\":0}}\n",
                )).unwrap();
                service.open_existing(id, Some(&source)).unwrap()
            } else {
                service
                    .create(
                        id,
                        &Initial {
                            cwd: "work".into(),
                            created_at: "then".into(),
                            name: None,
                            parent_id: None,
                            parent_session_path: None,
                            settings: Settings {
                                model: None,
                                thinking_level: None,
                                active_tool_names: None,
                            },
                        },
                        None,
                    )
                    .unwrap()
            };
            let before = repo.read_checkpoint().unwrap().unwrap();
            let preview = ListHeader::project(&before).unwrap().preview;
            let history = before.messages.clone();
            drop(before);
            let (session, _) =
                block_on(Composition::open(repo, limits.clone(), Arc::from("local"))).unwrap();
            session.write_name("  resumed work  ").unwrap();
            let path = root
                .path()
                .join(folder)
                .join(".runtime/composition.session");
            let mut exported = Vec::new();
            capture_prefix(&path, id, &profile)
                .unwrap()
                .read_to_end(&mut exported)
                .unwrap();
            let saved = decode_canonical(&exported, id, &profile)
                .unwrap()
                .checkpoint;
            let listed = ListHeader::project(&saved).unwrap();
            let name = listed.name.unwrap();
            assert_eq!(name.value, "resumed work");
            assert!(!name.cut);
            assert_eq!(listed.preview, preview);
            assert_eq!(saved.messages, history);
            let tree = active_tree(&saved).unwrap();
            assert!(matches!(tree.records.as_slice(), [placed] if matches!(
                &placed.entry, SessionEntry::SessionInfo { id, name, .. }
                    if !id.is_empty() && name.as_deref() == Some("resumed work")
            )));
            drop(session);
            let repo = service.open_existing(id, None).unwrap();
            let (reopened, _) =
                block_on(Composition::open(repo, limits, Arc::from("local"))).unwrap();
            assert_eq!(
                reopened.session_metadata().unwrap().0.name.as_deref(),
                Some("resumed work")
            );
        }
    }

    #[test]
    fn missing_checkpoint_refuses_without_creating_an_image() {
        let root = tempfile::tempdir().unwrap();
        let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            "fixture".into(),
            Limits::default(),
        ));
        let repo = native::open(root.path(), Path::new("folder"), "composition", profile).unwrap();
        assert!(matches!(
            block_on(Composition::open(
                repo,
                Limits::default(),
                Arc::from("local")
            )),
            Err(Error::Input("missing checkpoint"))
        ));
        assert!(!root
            .path()
            .join("folder/.runtime/composition.session")
            .exists());
    }

    #[test]
    fn native_admission_partial_and_lost_append_keep_atomic_drop_and_recover_receipts() {
        struct Clock;
        impl sawyer_runtime::repository::Clock for Clock {
            fn seconds(&self) -> u64 {
                123
            }
        }
        for fault in [
            native::Fault::PartialAppend,
            native::Fault::LostAppendAnswer,
        ] {
            let root = tempfile::tempdir().unwrap();
            let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
                "fixture".into(),
                Limits::default(),
            ));
            let fault_fs = Arc::new(native::FaultFs::default());
            let repo = native::open_with_fs(
                root.path(),
                Path::new("folder"),
                "composition",
                profile.clone(),
                fault_fs.clone(),
            )
            .unwrap();
            repo.set_test_clock(Arc::new(Clock)).unwrap();
            repo.create(natural(Natural::Held)).unwrap();
            let (session, _) = block_on(Composition::open(
                repo,
                Limits::default(),
                Arc::from("local"),
            ))
            .unwrap();
            let provider = Arc::new(host::Provider::default());
            let requests = ["h0", "h1"]
                .into_iter()
                .map(|id| AdmittedDismissal {
                    id: Id(format!("drop-{id}")),
                    lane: Id("composition".into()),
                    scope: "fixture".into(),
                    principal: "person".into(),
                    control: Id(id.into()),
                    reason: "explicit drop".into(),
                })
                .collect();
            fault_fs.arm(fault);
            assert!(matches!(
                session.start(
                    input("n0"),
                    HeldChoice::Drop(requests),
                    host::configuration(provider.clone())
                ),
                Err(Error::Runtime(_))
            ));
            assert!(provider.requests.lock().unwrap().is_empty());
            assert!(matches!(session.held_inputs(), Err(Error::Runtime(_))));
            drop(session);
            let repo = native::open_with_test_clock(
                root.path(),
                Path::new("folder"),
                "composition",
                profile,
                Arc::new(Clock),
            )
            .unwrap();
            let (reopened, _) = block_on(Composition::open(
                repo,
                Limits::default(),
                Arc::from("local"),
            ))
            .unwrap();
            let view = reopened.held_inputs().unwrap();
            let written = matches!(fault, native::Fault::LostAppendAnswer);
            let expected = if written {
                vec![Id("n0".into())]
            } else {
                vec![Id("h0".into()), Id("h1".into())]
            };
            assert_eq!(view.ids, expected);
            for id in ["h0", "h1"] {
                let c = view
                    .checkpoint
                    .controls
                    .iter()
                    .find(|c| c.id.0 == id)
                    .unwrap();
                assert_eq!(c.closed, written);
                assert!(!c.applied);
            }
            assert_eq!(
                view.checkpoint
                    .controls
                    .iter()
                    .filter(|c| c.id.0 == "n0")
                    .count(),
                usize::from(written)
            );
            assert!(!view.checkpoint.owner_active);
        }
    }

    #[test]
    fn incompatible_native_images_keep_bytes_and_remain_readable() {
        for kind in [Natural::ForeignPolicy, Natural::ChosenReset] {
            let root = tempfile::tempdir().unwrap();
            let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
                "fixture".into(),
                Limits::default(),
            ));
            let repo = native::open(
                root.path(),
                Path::new("folder"),
                "composition",
                profile.clone(),
            )
            .unwrap();
            repo.create(natural(kind)).unwrap();
            let image = root.path().join("folder/.runtime/composition.session");
            let before = std::fs::read(&image).unwrap();
            let result = block_on(Composition::open(
                repo,
                Limits::default(),
                Arc::from("local"),
            ));
            assert!(matches!(
                (kind, result),
                (Natural::ForeignPolicy, Err(Error::Policy))
                    | (Natural::ChosenReset, Err(Error::Reset))
            ));
            assert_eq!(std::fs::read(&image).unwrap(), before);
            let reopened =
                native::open(root.path(), Path::new("folder"), "composition", profile).unwrap();
            assert!(reopened.read_checkpoint().unwrap().is_some());
            assert_eq!(std::fs::read(&image).unwrap(), before);
        }
    }

    #[test]
    fn exhausted_native_run_reports_stored_after_release() {
        let root = tempfile::tempdir().unwrap();
        let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            "fixture".into(),
            Limits::default(),
        ));
        let repo = native::open(
            root.path(),
            Path::new("folder"),
            "composition",
            profile.clone(),
        )
        .unwrap();
        repo.create(natural(Natural::Clean)).unwrap();
        let (session, _) = block_on(Composition::open(
            repo,
            Limits::default(),
            Arc::from("local"),
        ))
        .unwrap();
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
        block_on(stream.collect::<Vec<_>>());
        assert_eq!(completion.read(), Completion::CompletedStored);
        drop(session);
        let reopened =
            native::open(root.path(), Path::new("folder"), "composition", profile).unwrap();
        let cp = reopened.read_checkpoint().unwrap().unwrap();
        assert!(!cp.owner_active);
        assert_eq!(cp.phase, Phase::Terminal(Terminal::Completed));
        assert!(cp.controls.iter().any(|c| c.id.0 == "n0" && c.applied));
    }

    #[test]
    fn stream_lease_excludes_a_second_process_until_drop() {
        use std::io::{BufRead, Read, Write};
        use std::process::{Command, Stdio};
        const CHILD_ROOT: &str = "SAWYER_U5_COMPOSITION_LEASE_CHILD_ROOT";
        let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            "fixture".into(),
            Limits::default(),
        ));
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = std::path::PathBuf::from(root);
            assert!(matches!(
                native::open(&root, Path::new("folder"), "composition", profile.clone()),
                Err(sawyer_runtime::protocol::Error::Busy)
            ));
            println!("U5_COMPOSITION_BUSY");
            std::io::stdout().flush().unwrap();
            let mut go = [0];
            std::io::stdin().read_exact(&mut go).unwrap();
            assert_eq!(go, [b'G']);
            let repo = native::open(&root, Path::new("folder"), "composition", profile).unwrap();
            assert!(!repo.read_checkpoint().unwrap().unwrap().owner_active);
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let repo = native::open(root.path(), Path::new("folder"), "composition", profile).unwrap();
        repo.create(natural(Natural::Clean)).unwrap();
        let (session, _) = block_on(Composition::open(
            repo,
            Limits::default(),
            Arc::from("local"),
        ))
        .unwrap();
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
        drop(session);
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform_tests::stream_lease_excludes_a_second_process_until_drop",
                "--nocapture",
            ])
            .env(CHILD_ROOT, root.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
        loop {
            let mut line = String::new();
            assert_ne!(
                output.read_line(&mut line).unwrap(),
                0,
                "child did not report Busy"
            );
            if line.trim() == "U5_COMPOSITION_BUSY" {
                break;
            }
        }
        drop(stream);
        assert_eq!(completion.read(), Completion::DroppedEarly);
        child.stdin.take().unwrap().write_all(b"G").unwrap();
        let mut rest = String::new();
        output.read_to_string(&mut rest).unwrap();
        assert!(child.wait().unwrap().success(), "{rest}");
    }

    #[test]
    fn unpolled_stream_retains_native_identity_lease_after_surface_drop() {
        let root = tempfile::tempdir().unwrap();
        let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            "fixture".into(),
            Limits::default(),
        ));
        let repo = native::open(
            root.path(),
            Path::new("folder"),
            "composition",
            profile.clone(),
        )
        .unwrap();
        repo.create(natural(Natural::Clean)).unwrap();
        let (session, _) = block_on(Composition::open(
            repo,
            Limits::default(),
            Arc::from("local"),
        ))
        .unwrap();
        assert!(matches!(
            native::open(
                root.path(),
                Path::new("folder"),
                "composition",
                profile.clone()
            ),
            Err(sawyer_runtime::protocol::Error::Busy)
        ));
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
        let diagnostics = stream.diagnostics();
        drop(session);
        assert!(matches!(
            native::open(
                root.path(),
                Path::new("folder"),
                "composition",
                profile.clone()
            ),
            Err(sawyer_runtime::protocol::Error::Busy)
        ));
        drop(stream);
        assert_eq!(completion.read(), Completion::DroppedEarly);
        drop(completion);
        assert_eq!(diagnostics.read(), Default::default());
        let reopened =
            native::open(root.path(), Path::new("folder"), "composition", profile).unwrap();
        assert!(!reopened.read_checkpoint().unwrap().unwrap().owner_active);
    }
}

#[test]
fn startup_metadata_reflects_the_committed_session_info() {
    use sawyer_runtime_session::{
        metadata::{self, MetadataUpdate},
        runtime_profile::SawyerProfile,
    };

    let mut cp = natural(Natural::Clean);
    let profile = SawyerProfile::new("fixture".into(), Limits::default());
    metadata::apply(
        &mut cp,
        MetadataUpdate::SessionInfo {
            id: "rename".into(),
            timestamp: "later".into(),
            name: Some("  resumed work  ".into()),
        },
        &profile,
    )
    .unwrap();
    metadata::apply(
        &mut cp,
        MetadataUpdate::ModelChange {
            id: "select".into(),
            timestamp: "latest".into(),
            provider: "fixture-provider".into(),
            model_id: "stored-model".into(),
        },
        &profile,
    )
    .unwrap();
    let (session, _) = block_on(Composition::ephemeral(
        cp,
        Limits::default(),
        Arc::from("local"),
    ))
    .unwrap();
    let (header, settings) = session.session_metadata().unwrap();
    drop(session);
    assert_eq!(header.id, "composition");
    assert_eq!(header.name.as_deref(), Some("resumed work"));
    assert_eq!(header.updated_at, "latest");
    let model = settings.model.unwrap();
    assert_eq!(
        (model.provider.as_str(), model.model_id.as_str()),
        ("fixture-provider", "stored-model")
    );
}

#[test]
fn released_follow_ups_must_exist_and_precede_the_new_prompt() {
    let runtime = Runtime::open(natural(Natural::Mixed), Box::new(MemoryStore)).unwrap();
    let mut owner = runtime.claim().unwrap();
    let claimed = runtime.snapshot_shared().unwrap();
    let token = owner.token().clone();
    // The fixture has steer h0, then follow-up h1. No new steer follows it.
    for id in ["h0", "h1", "missing"] {
        let ids = [Id(id.into())].into_iter().collect();
        assert!(owner
            .start_successor_with_follow_ups(Limits::default(), ids)
            .is_err());
        assert!(Arc::ptr_eq(&claimed, &runtime.snapshot_shared().unwrap()));
        assert_eq!(owner.token(), &token);
    }
    runtime.admit(input("fresh")).unwrap();
    assert!(owner
        .start_successor_with_follow_ups(Limits::default(), [Id("h1".into())].into_iter().collect())
        .unwrap());
}

#[test]
fn dialog_release_requires_pending_follow_up_ids_and_needs_no_new_prompt() {
    let runtime = Runtime::open(natural(Natural::Mixed), Box::new(MemoryStore)).unwrap();
    let mut owner = runtime.claim().unwrap();
    let claimed = runtime.snapshot_shared().unwrap();
    let token = owner.token().clone();
    for id in ["h0", "missing"] {
        let ids = [Id("h1".into()), Id(id.into())].into_iter().collect();
        assert!(owner
            .start_successor_from_held(Limits::default(), ids)
            .is_err());
        assert!(Arc::ptr_eq(&claimed, &runtime.snapshot_shared().unwrap()));
        assert_eq!(owner.token(), &token);
    }
    assert!(owner
        .start_successor_from_held(Limits::default(), [Id("h1".into())].into_iter().collect())
        .unwrap());
}

#[test]
fn promptless_held_choices_preserve_the_unknown_outcome_and_its_inputs() {
    let provider = Arc::new(host::Provider::default());
    let unknown = open(Natural::Interrupted);
    let before = unknown.held_inputs().unwrap().checkpoint;
    assert!(matches!(
        unknown.send_held(host::configuration(provider.clone())),
        Err(Error::UnknownHeldSend)
    ));
    assert!(matches!(unknown.drop_held(), Err(Error::Unknown)));
    assert!(Arc::ptr_eq(
        &before,
        &unknown.held_inputs().unwrap().checkpoint
    ));
    assert!(provider.requests.lock().unwrap().is_empty());
}
