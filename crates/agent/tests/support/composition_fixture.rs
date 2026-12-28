//! Reachable kernel inputs for the composition trace driver. No checkpoint,
//! gate or reducer field is assigned to imitate a model state.
use sawyer_runtime::{
    checkpoint::{Checkpoint, Effect},
    policy::{Backoff, ExecutionPolicy, SuccessorPolicy, UnknownOutcomePolicy},
    protocol::*,
};
use serde_json::json;

#[derive(Clone, Copy, Debug)]
pub enum Natural {
    Clean,
    Held,
    Mixed,
    Interrupted,
    ForeignPolicy,
    ChosenReset,
}

// Independent explicit values pin the reviewed policy rather than calling the
// production helper as the expected value.
pub fn local_policy() -> ExecutionPolicy {
    ExecutionPolicy {
        observation_continuation: false,
        successor: SuccessorPolicy {
            fresh_budget: true,
            unknown_outcome: UnknownOutcomePolicy::RequireNewMessage,
        },
        follow_up_batch: None,
        backoff: Backoff {
            base_ms: 2000,
            exponent_cap: 16,
            computed_cap_ms: None,
            retry_after_cap_ms: 60_000,
        },
    }
}

pub fn user(id: &str) -> sawyer_runtime::records::Record<Message> {
    sawyer_runtime_host::codec::encode(
        Id(id.into()),
        &sawyer_ai::Message::User(sawyer_ai::UserMessage {
            content: sawyer_ai::UserContent::Text(id.into()),
            timestamp: 0,
        }),
    )
    .unwrap()
    .into()
}

pub fn admit(cp: &mut Checkpoint, id: &str, kind: ControlKind) -> Receipt {
    cp.admit(
        AdmittedControl {
            id: Id(id.into()),
            lane: cp.lane.clone(),
            scope: cp.scope.clone(),
            principal: "fixture".into(),
            kind,
        },
        Durability::Volatile,
    )
    .unwrap()
}

fn held(cp: &mut Checkpoint, mixed: bool) {
    admit(cp, "h0", ControlKind::Steer(user("h0")));
    let message = user("h1");
    admit(
        cp,
        "h1",
        if mixed {
            ControlKind::FollowUp(message)
        } else {
            ControlKind::Steer(message)
        },
    );
}

pub fn natural(kind: Natural) -> Checkpoint {
    let limits = Limits {
        rounds: 20,
        tools: 20,
        parallel: 2,
        model_retries: 3,
        nested: 20,
    };
    natural_with_limits(kind, limits)
}

pub fn natural_with_limits(kind: Natural, limits: Limits) -> Checkpoint {
    let service = sawyer_runtime_session::owned::SessionService::new(
        "unused".into(),
        "folder".into(),
        "fixture".into(),
        limits,
    );
    let mut cp = service
        .initial_checkpoint(
            "composition",
            &sawyer_runtime_session::owned::Initial {
                created_at: "created".into(),
                cwd: "fixture".into(),
                name: None,
                parent_id: None,
                parent_session_path: None,
                settings: sawyer_runtime_session::runtime_import::Settings {
                    model: None,
                    thinking_level: None,
                    active_tool_names: None,
                },
            },
        )
        .unwrap();
    cp.configure_execution_policy(if matches!(kind, Natural::ForeignPolicy) {
        ExecutionPolicy::default()
    } else {
        local_policy()
    })
    .unwrap();
    cp.change_policy_revision("foreign-revision".into())
        .unwrap();
    match kind {
        Natural::Clean | Natural::ForeignPolicy => {}
        Natural::Held | Natural::Mixed => held(&mut cp, matches!(kind, Natural::Mixed)),
        Natural::Interrupted | Natural::ChosenReset => {
            // This earlier input is history, outside the four bounded input ids.
            admit(&mut cp, "history", ControlKind::Steer(user("history")));
            let mut owner = cp.claim_owner().unwrap();
            assert!(cp.start_successor(&mut owner).unwrap());
            let Effect::PrepareContext(request) = cp.advance(&owner).unwrap() else {
                panic!("prepare context")
            };
            assert!(cp
                .context_result(&request, sawyer_runtime::context::ContextAnswer::Unchanged)
                .unwrap());
            let Effect::Model { operation, .. } = cp.advance(&owner).unwrap() else {
                panic!("initial model request");
            };
            if matches!(kind, Natural::ChosenReset) {
                let partial = sawyer_runtime_host::codec::encode(
                    Id("partial".into()),
                    &sawyer_ai::Message::Assistant(sawyer_ai::AssistantMessage {
                        content: vec![sawyer_ai::AssistantContent::Text(sawyer_ai::TextContent {
                            text: "visible partial".into(),
                            ..Default::default()
                        })],
                        stop_reason: sawyer_ai::StopReason::Error,
                        ..Default::default()
                    }),
                )
                .unwrap();
                let effect = cp
                    .model_failure(
                        &operation,
                        ModelFailure {
                            message: "interrupted".into(),
                            transient: true,
                            output_started: true,
                            partial: Some(partial),
                            reset_supported: true,
                            retry_after_ms: 0,
                        },
                    )
                    .unwrap();
                assert!(matches!(
                    effect,
                    Some(Effect::ResolveStream {
                        resolution: StreamResolution::Reset,
                        ..
                    })
                ));
            } else {
                let message = sawyer_runtime_host::codec::encode(
                    Id(format!("{}:1:assistant", cp.run)),
                    &sawyer_ai::Message::Assistant(sawyer_ai::AssistantMessage {
                        content: vec![sawyer_ai::AssistantContent::ToolCall(sawyer_ai::ToolCall {
                            id: "unknown".into(),
                            name: "echo".into(),
                            arguments: json!({"value":1}),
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
                    panic!("authorization request");
                };
                assert!(cp
                    .authorize(Grant {
                        authorization: operation,
                        policy_revision,
                        run,
                        round,
                        epoch,
                        scope,
                        call,
                        effect: EffectClass::NonIdempotent,
                        parallel: true,
                        host: json!(null)
                    })
                    .unwrap());
                assert!(matches!(cp.advance(&owner).unwrap(), Effect::Execute(_)));
                held(&mut cp, false);
            }
            // Save a live image as at process loss. OwnerToken is a value,
            // not a live Runtime Owner; no release transaction is synthesized.
        }
    }
    cp.validate().unwrap();
    cp
}
