use super::*;
use crate::test_support::fixture::{admit, natural, user, Natural};
use futures::executor::block_on;
use sawyer_ai::providers::faux::{
    faux_assistant_message, faux_text, register_faux_provider, RegisterFauxProviderOptions,
};
use sawyer_ai::{Message as NativeMessage, StopReason};
use sawyer_runtime::{checkpoint::Effect, context::ContextAnswer, repository::native};

fn model(cp: &mut Checkpoint, input: &str) -> (OwnerToken, OperationId) {
    admit(cp, input, ControlKind::Steer(user(input)));
    let mut owner = cp.claim_owner().unwrap();
    assert!(cp.start_successor(&mut owner).unwrap());
    let Effect::PrepareContext(request) = cp.advance(&owner).unwrap() else {
        panic!("expected context preparation");
    };
    cp.context_result(&request, ContextAnswer::Unchanged)
        .unwrap();
    let Effect::Model { operation, .. } = cp.advance(&owner).unwrap() else {
        panic!("expected model operation");
    };
    (owner, operation)
}

fn with_kept_partial(cancel: bool) -> Checkpoint {
    let mut cp = natural(Natural::Clean);
    let (owner, op) = model(&mut cp, "old input");
    let answer = |id: &str, text, stop| {
        sawyer_runtime_host::codec::encode(
            Id(id.into()),
            &NativeMessage::Assistant(faux_assistant_message(vec![faux_text(text)], stop)),
        )
        .unwrap()
    };
    cp.model_result(
        &op,
        ModelResult {
            message: answer("completed", "protected answer", StopReason::Stop),
            truncated: false,
            usage: serde_json::json!({}),
        },
    )
    .unwrap();
    assert!(matches!(cp.advance(&owner).unwrap(), Effect::Finished(_)));
    cp.release_owner(&owner).unwrap();
    let (owner, op) = model(&mut cp, "latest input");
    if cancel {
        admit(&mut cp, "cancel", ControlKind::Cancel);
    }
    let Some(Effect::ResolveStream {
        operation,
        resolution: StreamResolution::Keep,
        ..
    }) = cp
        .model_failure(
            &op,
            ModelFailure {
                message: "cancelled".into(),
                transient: false,
                output_started: true,
                partial: Some(answer(
                    "partial",
                    "only in stopped partial",
                    StopReason::Aborted,
                )),
                reset_supported: false,
                retry_after_ms: 0,
            },
        )
        .unwrap()
    else {
        panic!("expected Keep");
    };
    assert!(cp.stream_resolved(&operation).unwrap());
    let terminal = cp.advance(&owner).unwrap();
    assert!(matches!(
        (cancel, terminal),
        (true, Effect::Finished(Terminal::Cancelled))
            | (false, Effect::Finished(Terminal::Failed(_)))
    ));
    cp.release_owner(&owner).unwrap();
    cp
}

#[test]
fn manual_summary_keeps_unpaired_tools_and_stopped_partials_across_reopen() {
    for (cp, unknown) in [
        (natural(Natural::Interrupted), true),
        (with_kept_partial(true), false),
        (with_kept_partial(false), false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let limits = cp.limits.clone();
        let profile = Arc::new(sawyer_runtime_session::runtime_profile::SawyerProfile::new(
            cp.scope.clone(),
            limits.clone(),
        ));
        let open = || {
            native::open(
                root.path(),
                std::path::Path::new("folder"),
                "composition",
                profile.clone(),
            )
            .unwrap()
        };
        open().create(cp).unwrap();
        let session = || {
            block_on(Composition::open(
                open(),
                limits.clone(),
                Arc::from("local"),
            ))
            .unwrap()
            .0
        };
        let active = session();
        let before = active.held_inputs().unwrap().checkpoint;
        if unknown {
            assert!(before
                .tools
                .iter()
                .any(|t| matches!(t.state, ToolState::Uncertain { .. })));
        } else {
            assert_eq!(before.interrupted.len(), 1);
            let visible = before
                .messages
                .iter()
                .any(sawyer_runtime::interrupted::is_interrupted);
            assert_eq!(
                visible,
                matches!(before.phase, Phase::Terminal(Terminal::Cancelled))
            );
            assert_ne!(visible, before.pending_interruption.is_some());
        }
        let provider = register_faux_provider(RegisterFauxProviderOptions::default());
        provider.set_responses(vec![sawyer_ai::providers::faux::FauxResponseStep::Factory(
            Box::new(move |_, context| {
                let sent = serde_json::to_string(&context.messages).unwrap();
                assert!(sent.contains(if unknown { "history" } else { "old input" }));
                for protected in [
                    "only in stopped partial",
                    "protected answer",
                    "No result provided",
                    "h0",
                    "h1",
                ] {
                    assert!(!sent.contains(protected), "included {protected}");
                }
                faux_assistant_message(vec![faux_text("short summary")], StopReason::Stop)
            }),
        )]);
        let compacted = block_on(active.compact_idle(
            provider.get_model(),
            &CompactionSettings {
                keep_recent_tokens: 1,
                ..Default::default()
            },
            None,
        ))
        .unwrap()
        .unwrap();
        let cut = before.context.as_ref().unwrap().frontier;
        assert_eq!(compacted.first_kept_entry_id, before.messages[cut].id.0);
        assert_eq!(provider.call_count(), 1);
        drop(active);
        let after = session().held_inputs().unwrap().checkpoint;
        assert_eq!(after.messages, before.messages);
        assert_eq!(after.tools, before.tools);
        assert_eq!(after.interrupted, before.interrupted);
        assert_eq!(after.pending_interruption, before.pending_interruption);
        assert_eq!(after.controls, before.controls);
        assert_eq!(after.context.as_ref().unwrap().durable.cut, cut);
    }
}

#[test]
fn manual_abort_stops_a_pending_summary_without_changing_the_checkpoint() {
    use futures::FutureExt;
    use sawyer_ai::{
        ApiProvider, AssistantMessageEventStream, Context, SimpleStreamOptions, StreamOptions,
    };

    struct Stalled;
    impl ApiProvider for Stalled {
        fn api(&self) -> &str {
            "stalled-manual-summary"
        }

        fn stream(&self, _: &Model, _: &Context, _: StreamOptions) -> AssistantMessageEventStream {
            unreachable!()
        }

        fn stream_simple(
            &self,
            _: &Model,
            context: &Context,
            options: SimpleStreamOptions,
        ) -> AssistantMessageEventStream {
            assert!(options.base.signal.is_some());
            assert!(serde_json::to_string(context)
                .expect("request")
                .contains("keep file paths"));
            AssistantMessageEventStream::new(futures::stream::pending())
        }
    }

    let cp = with_kept_partial(true);
    let limits = cp.limits.clone();
    let (session, _) =
        block_on(Composition::ephemeral(cp, limits, Arc::from("local"))).expect("session");
    let before = session.held_inputs().expect("before").checkpoint;
    let mut model = register_faux_provider(Default::default())
        .get_model()
        .clone();
    model.api = Stalled.api().into();
    sawyer_ai::register_api_provider_with_source(Arc::new(Stalled), Some(model.api.clone()));
    let settings = CompactionSettings {
        keep_recent_tokens: 1,
        ..Default::default()
    };
    let signal = AbortSignal::new();
    let mut summary = std::pin::pin!(session.compact_idle_with_signal(
        &model,
        &settings,
        Some("keep file paths"),
        Some(signal.clone()),
    ));
    assert!(summary.as_mut().now_or_never().is_none());
    sawyer_ai::unregister_api_providers(&model.api);
    signal.abort();
    let result = summary
        .now_or_never()
        .expect("abort must not wait for provider output");
    assert!(matches!(result, Err(Error::Compaction(error)) if error.contains("aborted")));
    assert_eq!(session.held_inputs().expect("after").checkpoint, before);
}

#[test]
fn manual_cutoff_retry_commits_only_a_complete_summary() {
    for stop in [StopReason::Stop, StopReason::Length] {
        let cp = with_kept_partial(true);
        let limits = cp.limits.clone();
        let (session, _) =
            block_on(Composition::ephemeral(cp, limits, Arc::from("local"))).unwrap();
        let before = session.held_inputs().unwrap().checkpoint;
        let provider = register_faux_provider(RegisterFauxProviderOptions::default());
        provider.set_responses(vec![
            faux_assistant_message(vec![faux_text("partial draft")], StopReason::Length).into(),
            sawyer_ai::providers::faux::FauxResponseStep::Factory(Box::new(move |_, context| {
                let sent = serde_json::to_string(&context.messages).unwrap();
                assert!(sent.contains("Use at most 250 words"));
                assert!(!sent.contains("partial draft"));
                faux_assistant_message(vec![faux_text("second draft")], stop)
            })),
        ]);
        let result = block_on(session.compact_idle(
            provider.get_model(),
            &CompactionSettings {
                keep_recent_tokens: 1,
                ..Default::default()
            },
            None,
        ));
        assert_eq!(provider.call_count(), 2);
        let after = session.held_inputs().unwrap().checkpoint;
        if stop == StopReason::Stop {
            let result = result.unwrap().unwrap();
            assert!(result.summary.contains("second draft"));
            assert!(!result.summary.contains("partial draft"));
            assert_eq!(after.context.as_ref().unwrap().durable.summary.len(), 1);
            assert_eq!(before.messages, after.messages);
        } else {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("output limit after one retry"));
            assert_eq!(before, after);
        }
        provider.unregister();
    }
}

#[test]
fn manual_summary_cannot_replace_a_checkpoint_changed_during_its_request() {
    for clear in [false, true] {
        let cp = with_kept_partial(true);
        let limits = cp.limits.clone();
        let (session, _) =
            block_on(Composition::ephemeral(cp, limits, Arc::from("local"))).unwrap();
        let before = session.held_inputs().unwrap().checkpoint;
        let racing_caller = session.clone();
        let provider = register_faux_provider(RegisterFauxProviderOptions::default());
        provider.set_responses(vec![sawyer_ai::providers::faux::FauxResponseStep::Factory(
            Box::new(move |_, context| {
                assert!(serde_json::to_string(&context.messages)
                    .unwrap()
                    .contains("old input"));
                if clear {
                    racing_caller.clear_history().unwrap();
                } else {
                    racing_caller
                        .admit_idle_control(
                            Id("later".into()),
                            ControlKind::FollowUp(user("later")),
                        )
                        .unwrap()
                        .expect("queued input receipt");
                }
                faux_assistant_message(vec![faux_text("outdated summary")], StopReason::Stop)
            }),
        )]);
        let result = block_on(session.compact_idle(
            provider.get_model(),
            &CompactionSettings {
                keep_recent_tokens: 1,
                ..Default::default()
            },
            None,
        ));
        assert!(matches!(
            result,
            Err(Error::Input("session changed while compacting"))
        ));
        assert_eq!(provider.call_count(), 1);
        let after = session.held_inputs().unwrap().checkpoint;
        let context = after.context.as_ref().unwrap();
        assert!(context.durable.summary.is_empty());
        if clear {
            assert!(after.messages.is_empty());
            assert_eq!(context.durable.cut, 0);
        } else {
            assert_eq!(after.messages, before.messages);
            assert_eq!(after.context, before.context);
            assert!(after
                .controls
                .iter()
                .any(|c| c.id.0 == "later" && !c.applied));
        }
    }
}
