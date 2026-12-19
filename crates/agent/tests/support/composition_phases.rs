//! Reachable interrupted phases built solely with kernel transitions.
use super::fixture;
use sawyer_runtime::{
    checkpoint::{Checkpoint, Effect},
    protocol::*,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    Ready,
    Finishing,
    Model,
    FailedKeep,
    Pending,
    Authorizing,
    WaitingApproval,
    Prepared,
    Running,
    Terminal,
}
pub fn source(case: Case) -> Checkpoint {
    let mut cp = fixture::natural(fixture::Natural::Clean);
    fixture::admit(
        &mut cp,
        "history",
        ControlKind::Steer(fixture::user("history")),
    );
    let mut owner = cp.claim_owner().unwrap();
    assert!(cp.start_successor(&mut owner).unwrap());
    if case == Case::Finishing {
        return cp;
    }
    let Effect::PrepareContext(request) = cp.advance(&owner).unwrap() else {
        panic!("prepare context")
    };
    assert!(cp
        .context_result(&request, sawyer_runtime::context::ContextAnswer::Unchanged)
        .unwrap());
    let Effect::Model { operation, .. } = cp.advance(&owner).unwrap() else {
        panic!("model request")
    };
    if case == Case::Model {
        return cp;
    }
    if case == Case::Ready {
        cp.recover().unwrap();
        return cp;
    }
    if case == Case::FailedKeep {
        let message = sawyer_ai::Message::Assistant(sawyer_ai::AssistantMessage {
            api: "fixture".into(),
            provider: "fixture".into(),
            model: "fixture".into(),
            stop_reason: sawyer_ai::StopReason::Error,
            content: vec![sawyer_ai::AssistantContent::Text(sawyer_ai::TextContent {
                text: "partial".into(),
                ..Default::default()
            })],
            ..Default::default()
        });
        let id = Id(format!(
            "{}:{}:{}:interrupted",
            operation.owner, operation.run, operation.sequence
        ));
        cp.model_failure(
            &operation,
            ModelFailure {
                message: "stopped".into(),
                transient: true,
                output_started: true,
                partial: Some(sawyer_runtime_host::codec::encode(id, &message).unwrap()),
                reset_supported: false,
                retry_after_ms: 0,
            },
        )
        .unwrap();
        return cp;
    }
    let message = sawyer_ai::Message::Assistant(sawyer_ai::AssistantMessage {
        api: "fixture".into(),
        provider: "fixture".into(),
        model: "fixture".into(),
        stop_reason: if case == Case::Terminal {
            sawyer_ai::StopReason::Stop
        } else {
            sawyer_ai::StopReason::ToolUse
        },
        content: if case == Case::Terminal {
            vec![]
        } else {
            vec![sawyer_ai::AssistantContent::ToolCall(sawyer_ai::ToolCall {
                id: "call".into(),
                name: "unavailable-at-open".into(),
                arguments: serde_json::json!({}),
                thought_signature: None,
            })]
        },
        ..Default::default()
    });
    cp.model_result(
        &operation,
        ModelResult {
            message: sawyer_runtime_host::codec::encode(
                Id(format!("{}:1:assistant", cp.run)),
                &message,
            )
            .unwrap(),
            truncated: false,
            usage: serde_json::json!({}),
        },
    )
    .unwrap();
    if case == Case::Terminal {
        assert!(matches!(cp.advance(&owner).unwrap(), Effect::Finished(_)));
        return cp;
    }
    if case == Case::Pending {
        return cp;
    }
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
        panic!("authorize")
    };
    if case == Case::Authorizing {
        return cp;
    }
    if case == Case::WaitingApproval {
        cp.wait_approval(&operation, &policy_revision).unwrap();
        return cp;
    }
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
        host: serde_json::json!("foreign-grant"),
    })
    .unwrap();
    if case == Case::Running {
        assert!(matches!(cp.advance(&owner).unwrap(), Effect::Execute(_)));
    }
    cp
}
