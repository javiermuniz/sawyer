//! Reach a model-intent checkpoint using actual Sawyer messages and kernel calls.
#![allow(clippy::expect_used)]
use sawyer_runtime::{
    checkpoint::{Checkpoint, Effect},
    context::ContextAnswer,
    protocol::*,
    repository::{
        envelope::{Body, Envelope, Live, SCHEMA},
        Profile,
    },
};
use sawyer_runtime_host::codec::encode;
use sawyer_runtime_messages::{
    AssistantMessage, Message as TypedMessage, UserContent, UserMessage,
};
use sawyer_runtime_session::{
    owned::{Initial, SessionService},
    runtime_import::Settings,
    runtime_profile::SawyerProfile,
};
use serde_json::json;

pub fn profile() -> SawyerProfile {
    SawyerProfile::new("scope".into(), Limits::default())
}
pub fn user(id: &str, text: &str) -> Message {
    encode(
        Id(id.into()),
        &TypedMessage::User(UserMessage {
            content: UserContent::Text(text.into()),
            timestamp: 123,
        }),
    )
    .expect("encode user fixture")
}
pub fn admission(cp: &Checkpoint, id: &str, text: &str) -> AdmittedControl {
    AdmittedControl {
        id: Id(id.into()),
        lane: cp.lane.clone(),
        scope: cp.scope.clone(),
        principal: "fixture".into(),
        kind: ControlKind::Steer(user(&format!("{id}-message"), text).into()),
    }
}
pub fn prepared(
    text: &str,
    messages: usize,
) -> (
    Checkpoint,
    OwnerToken,
    sawyer_runtime::context::ContextRequest,
) {
    prepared_with_pinned(text, messages, false)
}

pub fn prepared_with_pinned(
    text: &str,
    messages: usize,
    pinned: bool,
) -> (
    Checkpoint,
    OwnerToken,
    sawyer_runtime::context::ContextRequest,
) {
    // `initial_checkpoint` does not open the path.
    // This tests storage policy. Service boundary tests check creator enablement separately.
    let service = SessionService::new(
        "unused".into(),
        "folder".into(),
        "scope".into(),
        Limits::default(),
    );
    let mut cp = service
        .initial_checkpoint(
            "context-storage",
            &Initial {
                created_at: "created".into(),
                cwd: "scope".into(),
                name: None,
                parent_id: None,
                parent_session_path: None,
                settings: Settings {
                    model: None,
                    thinking_level: None,
                    active_tool_names: None,
                },
            },
        )
        .expect("create initial checkpoint");
    if pinned {
        // A valid foreign context may contain pinned messages. Build it with
        // public kernel configuration, preserving only the opaque Sawyer header.
        let mut foreign =
            Checkpoint::new_closed(cp.lane.clone(), cp.scope.clone(), vec![], cp.limits.clone());
        foreign
            .configure_execution_policy(sawyer_runtime_session::execution_policy::sawyer())
            .expect("configure foreign execution policy");
        foreign.host = cp.host;
        foreign
            .configure_context(vec![user("pinned", "pinned context")], 1)
            .expect("configure pinned context");
        cp = foreign;
    } else if cp.context.is_none() {
        cp.configure_context(vec![], 1)
            .expect("configure context fixture");
    }
    for n in 0..messages {
        cp.admit(
            admission(&cp, &format!("history-{n}"), text),
            Durability::RestartSafe,
        )
        .expect("admit history message");
    }
    let mut owner = cp.claim_owner().expect("claim history owner");
    assert!(cp
        .start_successor(&mut owner)
        .expect("start history successor"));
    let Effect::PrepareContext(request) = cp.advance(&owner).expect("prepare history context")
    else {
        panic!("prepare history")
    };
    cp.context_result(&request, ContextAnswer::Unchanged)
        .expect("accept unchanged history context");
    let Effect::Model { operation, .. } = cp.advance(&owner).expect("reserve history model") else {
        panic!("history model")
    };
    cp.model_result(
        &operation,
        ModelResult {
            message: encode(
                Id("assistant".into()),
                &TypedMessage::Assistant(AssistantMessage {
                    timestamp: 123,
                    ..Default::default()
                }),
            )
            .expect("encode assistant fixture"),
            truncated: false,
            usage: json!({}),
        },
    )
    .expect("complete history model");
    assert!(matches!(
        cp.advance(&owner).expect("finish history run"),
        Effect::Finished(_)
    ));
    cp.release_owner(&owner).expect("release history owner");
    cp.admit(admission(&cp, "new", "tiny"), Durability::RestartSafe)
        .expect("admit next prompt");
    let mut owner = cp.claim_owner().expect("claim successor owner");
    assert!(cp
        .start_successor(&mut owner)
        .expect("start next successor"));
    let Effect::PrepareContext(request) = cp.advance(&owner).expect("prepare successor context")
    else {
        panic!("prepare successor")
    };
    (cp, owner, request)
}
pub fn envelope(cp: Checkpoint, revision: u64) -> Envelope {
    let profile = profile();
    Envelope {
        changed_secs: 123,
        schema: SCHEMA,
        profile: profile.format(),
        identity: cp.lane.0.clone(),
        revision,
        body: Body::Live(Box::new(Live {
            display: profile.metadata(&cp).expect("derive display metadata"),
            checkpoint: cp.into(),
        })),
    }
}
