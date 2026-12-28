use super::*;
use crate::{
    composition::{Completion, Composition, StartOutcome},
    test_support::{fixture, host},
};
use futures::{executor::block_on, StreamExt};
use sawyer_ai::Message;
use sawyer_runtime::{
    checkpoint::{Checkpoint, Effect},
    protocol::*,
};
use serde_json::json;
use std::sync::Arc;

fn prompt(text: &str) -> UserMessage {
    UserMessage {
        content: sawyer_ai::UserContent::Text(text.into()),
        timestamp: 71,
    }
}
fn open(cp: Checkpoint) -> Composition {
    let limits = cp.limits.clone();
    block_on(Composition::ephemeral(cp, limits, Arc::from("local")))
        .unwrap()
        .0
}
fn finish(outcome: StartOutcome) -> Receipt {
    let StartOutcome::Started {
        receipt,
        stream,
        completion,
    } = outcome
    else {
        panic!("started")
    };
    let events = block_on(stream.collect::<Vec<_>>());
    assert!(!events
        .iter()
        .any(|e| matches!(e, crate::AgentEvent::RunError { .. })));
    assert_eq!(completion.read(), Completion::CompletedVolatile);
    receipt
}
fn suffix<'a>(id: &'a str, prefix: &str) -> &'a str {
    let suffix = id.strip_prefix(prefix).unwrap();
    assert_eq!(suffix.len(), 36);
    assert_eq!(uuid::Uuid::parse_str(suffix).unwrap().get_version_num(), 4);
    suffix
}

#[test]
fn native_admission_preserves_prompt_and_binds_uuid_ids_and_provenance() {
    let session = open(fixture::natural(fixture::Natural::Clean));
    let provider = Arc::new(host::Provider::default());
    let expected = prompt("new input");
    let receipt = finish(
        start_native(
            &session,
            expected.clone(),
            HeldAction::Refuse,
            host::configuration(provider.clone()),
        )
        .unwrap(),
    );
    let view = session.held_inputs().unwrap();
    let control = view
        .checkpoint
        .controls
        .iter()
        .find(|c| c.id == receipt.id)
        .unwrap();
    let ControlKind::Steer(message) = &control.kind else {
        panic!("Steer")
    };
    assert_eq!(
        suffix(&control.id.0, "input:"),
        suffix(&message.id.0, "message:")
    );
    assert_eq!(control.principal, "sawyer:session-input");
    assert!(control.applied);
    let stored = view
        .checkpoint
        .messages
        .iter()
        .find(|m| m.id == message.id)
        .unwrap();
    assert_eq!(stored, &**message);
    assert_eq!(
        sawyer_runtime_host::projection::decode(stored).unwrap(),
        Message::User(expected.clone())
    );
    assert_eq!(
        provider.requests.lock().unwrap()[0].messages,
        vec![Message::User(expected)]
    );
    assert_eq!(
        control.id.0.len() + message.id.0.len() + control.principal.len(),
        106
    );
    eprintln!("admission attribution: control_id={} message_id={} principal={} control_json={} paired_message_json={}", control.id.0.len(), message.id.0.len(), control.principal.len(), serde_json::to_vec(control).unwrap().len(), serde_json::to_vec(stored).unwrap().len());
}

#[test]
fn native_admission_default_refusal_leaves_whole_checkpoint_equal() {
    for (kind, action) in [
        (fixture::Natural::Held, HeldAction::Refuse),
        (fixture::Natural::Mixed, HeldAction::Refuse),
    ] {
        let session = open(fixture::natural(kind));
        let before = session.held_inputs().unwrap().checkpoint;
        let provider = Arc::new(host::Provider::default());
        let error = start_native(
            &session,
            prompt("not admitted"),
            action,
            host::configuration(provider.clone()),
        )
        .err()
        .unwrap();
        assert!(matches!(
            error,
            NativeAdmissionError::Composition(
                composition::Error::Held | composition::Error::HeldKind
            )
        ));
        assert_eq!(session.held_inputs().unwrap().checkpoint, before);
        assert!(provider.requests.lock().unwrap().is_empty());
    }
}

#[test]
fn native_admission_sends_captured_steers_in_order_before_the_new_prompt() {
    let session = open(fixture::natural(fixture::Natural::Held));
    let provider = Arc::new(host::Provider::default());
    finish(
        start_native(
            &session,
            prompt("new"),
            HeldAction::Send,
            host::configuration(provider.clone()),
        )
        .unwrap(),
    );
    assert_eq!(
        provider.requests.lock().unwrap()[0].messages,
        vec![
            Message::User(UserMessage {
                content: sawyer_ai::UserContent::Text("h0".into()),
                timestamp: 0
            }),
            Message::User(UserMessage {
                content: sawyer_ai::UserContent::Text("h1".into()),
                timestamp: 0
            }),
            Message::User(prompt("new")),
        ]
    );
    assert!(session.held_inputs().unwrap().ids.is_empty());
}

#[test]
fn native_admission_drop_covers_captured_kinds_with_unique_audits() {
    let first = open(fixture::natural(fixture::Natural::Clean));
    finish(
        start_native(
            &first,
            prompt("old"),
            HeldAction::Refuse,
            host::configuration(Arc::new(host::Provider::default())),
        )
        .unwrap(),
    );
    let mut cp = (*first.held_inputs().unwrap().checkpoint).clone();
    // A foreign kernel-valid Retry source. Sawyer's profile does not generate
    // Retract; the headless adapter still must handle its captured input kind.
    use sawyer_runtime::edits::{AdmittedEdit, EditKind};
    cp.edit(
        AdmittedEdit {
            lane: cp.lane.clone(),
            scope: cp.scope.clone(),
            principal: "fixture".into(),
            target: cp.edit_target(),
            kind: EditKind::Retract {
                settings: json!({}),
            },
            host: cp.host.clone(),
        },
        Durability::Volatile,
    )
    .unwrap();
    fixture::admit(&mut cp, "steer", ControlKind::Steer(fixture::user("steer")));
    fixture::admit(
        &mut cp,
        "follow",
        ControlKind::FollowUp(fixture::user("follow")),
    );
    fixture::admit(
        &mut cp,
        "mail",
        ControlKind::Observation(
            sawyer_runtime::input::external(Id("mail".into()), "agent".into(), "mail-body".into())
                .into(),
        ),
    );
    let session = open(cp);
    let captured = session.held_inputs().unwrap().ids;
    assert_eq!(captured.len(), 4);
    let provider = Arc::new(host::Provider::default());
    finish(
        start_native(
            &session,
            prompt("new"),
            HeldAction::Drop,
            host::configuration(provider.clone()),
        )
        .unwrap(),
    );
    let view = session.held_inputs().unwrap();
    assert!(view.ids.is_empty());
    let audits: Vec<_> = view
        .checkpoint
        .events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ControlDismissed(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(audits.len(), 4);
    let ids: std::collections::BTreeSet<_> =
        audits.iter().map(|a| suffix(&a.id.0, "dismiss:")).collect();
    assert_eq!(ids.len(), 4);
    for audit in audits {
        assert_eq!(audit.principal, "sawyer:session-input");
        assert_eq!(audit.reason, "headless-drop-held");
    }
    for id in captured {
        let control = view
            .checkpoint
            .controls
            .iter()
            .find(|c| c.id == id)
            .unwrap();
        assert!(control.closed && !control.applied);
    }
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].messages.last(),
        Some(&Message::User(prompt("new")))
    );
    assert!(!requests[0].messages.iter().any(|m| matches!(m,Message::User(u) if matches!(&u.content,sawyer_ai::UserContent::Text(t) if ["steer","follow","mail"].contains(&t.as_str())))));
}

fn unknown_source(with_held: bool) -> Checkpoint {
    let mut cp = fixture::natural(fixture::Natural::Clean);
    fixture::admit(&mut cp, "old", ControlKind::Steer(fixture::user("old")));
    let mut owner = cp.claim_owner().unwrap();
    assert!(cp.start_successor(&mut owner).unwrap());
    let Effect::PrepareContext(request) = cp.advance(&owner).unwrap() else {
        panic!("prepare context")
    };
    assert!(cp
        .context_result(&request, sawyer_runtime::context::ContextAnswer::Unchanged)
        .unwrap());
    let Effect::Model {
        operation,
        run,
        round,
        ..
    } = cp.advance(&owner).unwrap()
    else {
        panic!("model")
    };
    let message = sawyer_runtime_host::codec::encode(
        Id(format!("{run}:{round}:assistant")),
        &Message::Assistant(sawyer_ai::AssistantMessage {
            content: vec![sawyer_ai::AssistantContent::ToolCall(sawyer_ai::ToolCall {
                id: "unknown".into(),
                name: "echo".into(),
                arguments: json!({}),
                thought_signature: None,
            })],
            stop_reason: sawyer_ai::StopReason::ToolUse,
            ..Default::default()
        }),
    )
    .unwrap();
    cp.model_result(
        &operation,
        ModelResult {
            message,
            truncated: false,
            usage: json!({}),
        },
    )
    .unwrap();
    let Effect::Authorize {
        operation,
        policy_revision,
        run,
        round,
        epoch,
        scope,
        call,
    } = cp.advance(&owner).unwrap()
    else {
        panic!("authorization")
    };
    cp.authorize(Grant {
        authorization: operation,
        policy_revision,
        run,
        round,
        epoch,
        scope,
        call,
        effect: EffectClass::NonIdempotent,
        parallel: true,
        host: json!(null),
    })
    .unwrap();
    assert!(matches!(cp.advance(&owner).unwrap(), Effect::Execute(_)));
    if with_held {
        fixture::admit(&mut cp, "held", ControlKind::Steer(fixture::user("held")));
    }
    cp.validate().unwrap();
    cp
}

#[test]
fn native_admission_empty_flags_continue_unknown_without_held_drop_refusal() {
    for action in [HeldAction::Refuse, HeldAction::Send, HeldAction::Drop] {
        let session = open(unknown_source(false));
        assert!(session.held_inputs().unwrap().ids.is_empty());
        let provider = Arc::new(host::Provider::default());
        finish(
            start_native(
                &session,
                prompt("new"),
                action,
                host::configuration(provider.clone()),
            )
            .unwrap(),
        );
        let requests = provider.requests.lock().unwrap();
        let results: Vec<_> = requests[0]
            .messages
            .iter()
            .filter_map(|m| {
                if let Message::ToolResult(r) = m {
                    Some(r)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].tool_call_id, "unknown");
        assert!(results[0].is_error);
        assert_eq!(
            requests[0].messages.last(),
            Some(&Message::User(prompt("new")))
        );
    }
}

#[test]
fn native_admission_unknown_drop_refuses_without_partial_dismissal() {
    let session = open(unknown_source(true));
    let before = session.held_inputs().unwrap().checkpoint;
    let provider = Arc::new(host::Provider::default());
    assert!(matches!(
        start_native(
            &session,
            prompt("new"),
            HeldAction::Drop,
            host::configuration(provider.clone())
        ),
        Err(NativeAdmissionError::Composition(
            composition::Error::Unknown
        ))
    ));
    assert_eq!(session.held_inputs().unwrap().checkpoint, before);
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[test]
fn held_preflight_matches_real_start_for_all_kind_sets_choices_and_unknown_states() {
    #[derive(Debug, PartialEq)]
    enum Verdict {
        Start,
        List,
        CannotSend,
        CannotDrop,
    }
    for unknown in [false, true] {
        let source = if unknown {
            unknown_source(false)
        } else {
            fixture::natural(fixture::Natural::Clean)
        };
        for mask in 0_u8..16 {
            let mut cp = source.clone();
            for (bit, id, kind) in [
                (1, "s", ControlKind::Steer(fixture::user("s"))),
                (2, "f", ControlKind::FollowUp(fixture::user("f"))),
                (
                    4,
                    "m",
                    ControlKind::Observation(
                        sawyer_runtime::input::external(
                            Id("mail".into()),
                            "sender".into(),
                            "mail body".into(),
                        )
                        .into(),
                    ),
                ),
            ] {
                if mask & bit != 0 {
                    fixture::admit(&mut cp, id, kind);
                }
            }
            if mask & 8 != 0 {
                // A boundary fixture for an imported, kernel-valid image. Sawyer
                // does not produce Retry. The edit-based fixture above covers a
                // real Retry producer separately; this one exercises all mixes.
                let receipt = fixture::admit(&mut cp, "r", ControlKind::Steer(fixture::user("r")));
                let record = cp.controls.last_mut().unwrap();
                assert_eq!(record.id, receipt.id);
                record.kind = ControlKind::Retry(json!({"model":"x"}));
                record.barrier_epoch = None;
            }
            cp.validate().unwrap();
            for action in [HeldAction::Refuse, HeldAction::Send, HeldAction::Drop] {
                let session = open(cp.clone());
                let before = session.held_inputs().unwrap().checkpoint;
                let preflight = match session.preflight_held(action).unwrap() {
                    None => Verdict::Start,
                    Some(HeldRefusal::List(list)) => {
                        let kinds = list
                            .entries()
                            .map(|entry| match entry {
                                composition::HeldEntry::Prompt(_) => 1,
                                composition::HeldEntry::FollowUp(_) => 2,
                                composition::HeldEntry::Mail(_) => 4,
                                composition::HeldEntry::Retry(_) => 8,
                            })
                            .collect::<Vec<_>>();
                        let expected = [1, 2, 4, 8]
                            .into_iter()
                            .filter(|bit| mask & bit != 0)
                            .collect::<Vec<_>>();
                        assert_eq!(kinds, expected);
                        Verdict::List
                    }
                    Some(HeldRefusal::CannotSend) => Verdict::CannotSend,
                    Some(HeldRefusal::CannotDrop { all_prompts }) => {
                        assert_eq!(all_prompts, mask & !3 == 0);
                        Verdict::CannotDrop
                    }
                };
                assert!(Arc::ptr_eq(
                    &before,
                    &session.held_inputs().unwrap().checkpoint
                ));
                let result = start_native(
                    &session,
                    prompt("new"),
                    action,
                    host::configuration(Arc::new(host::Provider::default())),
                );
                let start = match result {
                    Ok(StartOutcome::Started { .. }) => Verdict::Start,
                    Err(NativeAdmissionError::Composition(composition::Error::Held)) => {
                        Verdict::List
                    }
                    Err(NativeAdmissionError::Composition(composition::Error::HeldKind)) => {
                        Verdict::CannotSend
                    }
                    Err(NativeAdmissionError::Composition(composition::Error::Unknown)) => {
                        Verdict::CannotDrop
                    }
                    Err(error) => panic!("unexpected start error {error}"),
                    Ok(StartOutcome::AcceptedButNotStarted { .. }) => panic!("claim failed"),
                };
                assert_eq!(preflight, start, "mask {mask}, unknown {unknown}");
                if matches!(action, HeldAction::Send) {
                    assert_eq!(
                        start,
                        if mask & !3 == 0 {
                            Verdict::Start
                        } else {
                            Verdict::CannotSend
                        }
                    );
                }
                if start != Verdict::Start {
                    assert!(Arc::ptr_eq(
                        &before,
                        &session.held_inputs().unwrap().checkpoint
                    ));
                }
            }
        }
    }
}
