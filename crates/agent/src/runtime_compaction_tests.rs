use super::*;
use sawyer_ai::{Message, UserContent, UserMessage};
use sawyer_runtime::{
    checkpoint::Effect,
    protocol::{AdmittedControl, ControlKind, Durability, Limits, ModelResult},
    store::{MemoryStore, Runtime},
};
use sawyer_runtime_host::context_preparation::{compact, Boundary, CompactionRequest};

fn user(text: &str) -> Message {
    Message::User(UserMessage {
        content: UserContent::Text(text.into()),
        timestamp: 0,
    })
}

#[test]
fn committed_compaction_refuses_malformed_records_bounds_and_wrapping() {
    use sawyer_runtime::protocol::OperationId;
    let prompts = crate::compaction::prompts();
    let mut checkpoint = Checkpoint::new_closed(
        Id("lane".into()),
        "scope".into(),
        (0..3)
            .map(|i| encode(Id(i.to_string()), &user("retained")).unwrap())
            .collect::<Vec<_>>(),
        Limits::default(),
    );
    let mut summary = encode(
        Id("summary".into()),
        &user(&format!(
            "{}text{}",
            prompts.summary_prefix, prompts.summary_suffix
        )),
    )
    .unwrap();
    summary.metadata.insert(INFO.into(), serde_json::json!({
        "tokens_before":100,"tokens_after":50,"omission":{"omitted_messages":0,"truncated_items":0},"read_files":[],"modified_files":[]
    }));
    checkpoint.events.push(Event {
        sequence: 1,
        run: 1,
        epoch: 0,
        kind: EventKind::ContextResult {
            request: ContextRequest {
                operation: OperationId {
                    lane: Id("lane".into()),
                    owner: 1,
                    run: 1,
                    sequence: 1,
                },
                length: 3,
                frontier: 2,
                overflow: false,
                finishing: false,
                start: 0,
                summary: vec![].into(),
            },
            answer: ContextAnswer::Compacted {
                start: 0,
                cut: 1,
                summary: vec![summary],
            },
        },
    });
    assert!(
        committed_compaction(&checkpoint.events[0], &checkpoint, &prompts)
            .unwrap()
            .is_some()
    );
    for case in 0..10 {
        let mut bad = checkpoint.clone();
        let EventKind::ContextResult {
            request,
            answer:
                ContextAnswer::Compacted {
                    start,
                    cut,
                    summary,
                },
        } = &mut bad.events[0].kind
        else {
            unreachable!()
        };
        match case {
            0 => *cut = 0,
            1 => *cut = request.length,
            2 => request.frontier = 4,
            3 => *start = 2,
            4 => summary.clear(),
            5 => summary.push(summary[0].clone()),
            6 => {
                summary[0].metadata.remove(INFO);
            }
            7 => {
                summary[0].metadata.get_mut(INFO).unwrap()["first_kept"] =
                    serde_json::json!("old copy")
            }
            8 => {
                let metadata = summary[0].metadata.clone();
                summary[0] = encode(Id("summary".into()), &user("unwrapped")).unwrap();
                summary[0].metadata = metadata;
            }
            9 => request.length = 4,
            _ => unreachable!(),
        }
        assert!(
            committed_compaction(&bad.events[0], &bad, &prompts).is_err(),
            "case {case}"
        );
    }
    let mut wrong_event = checkpoint.events[0].clone();
    wrong_event.epoch += 1;
    assert!(committed_compaction(&wrong_event, &checkpoint, &prompts).is_err());
}

#[test]
fn committed_compaction_uses_its_branch_checkpoint_and_preserves_embedded_wrappers() {
    let prompts = crate::compaction::prompts();
    let provider = sawyer_ai::providers::faux::register_faux_provider(Default::default());
    let model = provider.get_model();
    let settings = crate::CompactionSettings {
        enabled: true,
        threshold_percent: 100,
        reserve_tokens: 10_000_000,
        keep_recent_tokens: 1,
    };
    let mut initial = Checkpoint::new_closed(
        Id("compaction-branches".into()),
        "scope".into(),
        (0..3)
            .map(|i| {
                encode(
                    Id(i.to_string()),
                    &user(&format!("seed-{i}{}", "x".repeat(10000))),
                )
                .unwrap()
            })
            .collect::<Vec<_>>(),
        Limits::default(),
    );
    initial.configure_context(vec![], 0).unwrap();
    let runtime = Runtime::open(initial, Box::new(MemoryStore)).unwrap();
    let mut saved = Vec::new();
    for branch in 0..2 {
        runtime
            .admit(AdmittedControl {
                id: Id(format!("prompt-{branch}")),
                lane: Id("compaction-branches".into()),
                scope: "scope".into(),
                principal: "operator".into(),
                kind: ControlKind::FollowUp(
                    encode(Id("prompt".into()), &user(&"next prompt ".repeat(1000)))
                        .unwrap()
                        .into(),
                ),
            })
            .unwrap();
        let mut owner = runtime.claim().unwrap();
        assert!(owner.start_successor().unwrap());
        let mut expected = None;
        loop {
            match owner.advance().unwrap() {
                Effect::PrepareContext(request) => {
                    let answer = if expected.is_none()
                        && request.frontier > request.start
                        && request.length > request.start + 1
                    {
                        let snapshot = runtime.snapshot().unwrap();
                        let mut input = request
                            .summary
                            .iter()
                            .map(decode)
                            .collect::<Result<Vec<_>, _>>()
                            .unwrap();
                        input.extend(
                            snapshot.messages[request.start..request.length]
                                .iter()
                                .map(|m| decode(m))
                                .collect::<Result<Vec<_>, _>>()
                                .unwrap(),
                        );
                        provider.set_responses(vec![
                            sawyer_ai::providers::faux::faux_assistant_message(
                                vec![sawyer_ai::providers::faux::faux_text(format!(
                                    "branch-{branch}{}embedded{}",
                                    prompts.summary_suffix, prompts.summary_prefix
                                ))],
                                sawyer_ai::StopReason::Stop,
                            )
                            .into(),
                        ]);
                        let (compacted, info) = futures::executor::block_on(compact(
                            CompactionRequest {
                                messages: &input,
                                settings: &settings,
                                model,
                                reasoning: None,
                                headers: None,
                                session_id: None,
                                parent_session_id: None,
                                signal: None,
                                boundary: Boundary {
                                    min_cut: request.summary.len() + 1,
                                    max_cut: request.summary.len() + 1,
                                    force: true,
                                },
                                prompts: crate::compaction::prompts(),
                                extract_file_ops: crate::compaction::extract_file_ops_from_message,
                            },
                            |context, options| async move {
                                sawyer_ai::complete_simple(model, context, options)
                                    .await
                                    .map_err(|e| e.to_string())
                            },
                            crate::native_configuration::now_ms,
                        ))
                        .unwrap()
                        .unwrap();
                        let cut = request.length - info.messages_kept;
                        let mut summary = encode(Id("summary".into()), &compacted[0]).unwrap();
                        summary.metadata.insert(
                            INFO.into(),
                            serde_json::to_value(StoredCompaction::from(&info)).unwrap(),
                        );
                        expected = Some(info);
                        ContextAnswer::Compacted {
                            start: request.start,
                            cut,
                            summary: vec![summary],
                        }
                    } else {
                        ContextAnswer::Unchanged
                    };
                    assert!(runtime
                        .transaction(|cp| cp.context_result(&request, answer))
                        .unwrap());
                }
                Effect::Model { operation, .. } => {
                    let answer =
                        Message::Assistant(sawyer_ai::providers::faux::faux_assistant_message(
                            vec![sawyer_ai::providers::faux::faux_text("answer")],
                            sawyer_ai::StopReason::Stop,
                        ));
                    runtime
                        .transaction(|cp| {
                            cp.model_result(
                                &operation,
                                ModelResult {
                                    message: encode(Id("answer".into()), &answer).unwrap(),
                                    truncated: false,
                                    usage: serde_json::json!({}),
                                },
                            )
                        })
                        .unwrap();
                    if expected.is_none() {
                        runtime
                            .admit(AdmittedControl {
                                id: Id(format!("continuation-{branch}")),
                                lane: Id("compaction-branches".into()),
                                scope: "scope".into(),
                                principal: "operator".into(),
                                kind: ControlKind::FollowUp(
                                    encode(Id("continuation".into()), &user("continue"))
                                        .unwrap()
                                        .into(),
                                ),
                            })
                            .unwrap();
                    }
                }
                Effect::Finished(_) => break,
                effect => panic!("unexpected effect: {effect:?}"),
            }
        }
        drop(owner);
        let checkpoint = runtime.snapshot().unwrap();
        let event = checkpoint
            .events
            .iter()
            .find(|e| {
                matches!(
                    e.kind,
                    EventKind::ContextResult {
                        answer: ContextAnswer::Compacted { .. },
                        ..
                    }
                )
            })
            .unwrap()
            .clone();
        let info = committed_compaction(&event, &checkpoint, &prompts)
            .unwrap()
            .unwrap();
        // Compare the entire callback to the value returned by the actual
        // compactor for this exact summary, not an expected field inventory.
        assert_eq!(Some(info), expected);
        for (old_event, old_checkpoint) in &saved {
            assert!(committed_compaction(old_event, &checkpoint, &prompts).is_err());
            assert!(committed_compaction(&event, old_checkpoint, &prompts).is_err());
            assert!(committed_compaction(old_event, old_checkpoint, &prompts)
                .unwrap()
                .is_some());
        }
        saved.push((event, checkpoint));
        runtime
            .transaction(|cp| {
                let edit = crate::runtime_archive::prepare(cp, "operator")?;
                cp.edit(edit, Durability::Volatile)
            })
            .unwrap();
    }
    provider.unregister();
}
