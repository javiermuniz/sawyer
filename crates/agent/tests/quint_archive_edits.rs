#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The common edit oracle, with Sawyer's real archive preparation.
use quint_connect::quint_run;
use sawyer_runtime::conformance::edits;
type EditDriver = edits::EditDriver<edit_archive::SawyerEdits>;
mod edit_archive {
    use super::edits::{Branch, EditFixture};
    use sawyer_runtime::{checkpoint::Checkpoint, edits::AdmittedEdit, protocol::Error};
    use serde_json::json;
    /// The shared driver describes neutral fixtures. Use the real typed encoder
    /// at their input boundary, including its thought_signature call metadata.
    /// Never repair a stored checkpoint at archive preparation, and never use
    /// the expected model state to construct these messages.
    pub struct SawyerEdits;
    impl EditFixture for SawyerEdits {
        fn fixture_message(
            message: sawyer_runtime::protocol::Message,
        ) -> sawyer_runtime::protocol::Message {
            use sawyer_ai::{AssistantContent, AssistantMessage, Message, TextContent, ToolCall};
            use sawyer_runtime::protocol::{Content, Role};
            let typed = if message.role == Role::Assistant {
                Message::Assistant(AssistantMessage {
                    content: message
                        .content
                        .iter()
                        .map(|block| match block {
                            Content::Text(text) => AssistantContent::Text(TextContent {
                                text: text.clone(),
                                text_signature: None,
                            }),
                            Content::ToolCall(call) => AssistantContent::ToolCall(ToolCall {
                                id: call.id.0.clone(),
                                name: call.name.clone(),
                                arguments: call.arguments.parsed().unwrap().into_owned(),
                                thought_signature: None,
                            }),
                            _ => panic!("unsupported neutral assistant fixture"),
                        })
                        .collect(),
                    ..Default::default()
                })
            } else {
                sawyer_agent::runtime_adapter::decode(&message).unwrap()
            };
            sawyer_agent::runtime_adapter::encode(message.id, &typed).unwrap()
        }
        fn prepare(cp: &Checkpoint) -> Result<Option<AdmittedEdit>, Error> {
            sawyer_runtime_session_traces::prepare(cp)
        }
        fn record(
            history: sawyer_runtime::protocol::HistoryEdit,
            refused: bool,
            cp: &Checkpoint,
            result: &Result<sawyer_runtime::edits::Edited, Error>,
        ) {
            use sawyer_runtime::protocol::{ControlKind, HistoryDisposition, HistoryEdit};
            if refused || history == HistoryEdit::Clear(HistoryDisposition::Preserve) {
                let changed = result.as_ref().is_ok_and(|r| r.changed);
                let pending = cp.controls.iter().any(|c| {
                    !c.applied
                        && !c.closed
                        && matches!(c.kind, ControlKind::Steer(_) | ControlKind::FollowUp(_))
                });
                eprintln!(
                    "SAWYER_EDIT_TRACE {}",
                    json!({"test":std::thread::current().name(),"preserve":u8::from(!refused && changed),"empty":u8::from(!refused && !changed),"pending_only":u8::from(!refused && changed && cp.messages.is_empty() && pending),"neutral_refused_attempt":u8::from(refused)})
                );
            }
        }
        fn branches(cp: &Checkpoint) -> Vec<Branch> {
            sawyer_runtime_session_traces::branches(cp)
        }
    }
}

#[quint_run(
    spec = "../../../shared/agent-runtime/specs/kernel/edits.qnt",
    main = "edits_fixed",
    init = "initImported",
    step = "traceStep",
    max_samples = 128,
    max_steps = 40
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_edits() -> impl Driver {
    EditDriver::default()
}

#[quint_run(
    spec = "../../../shared/agent-runtime/specs/kernel/edits.qnt",
    main = "edits_fixed",
    init = "initImportedAttachments",
    step = "traceStep",
    max_samples = 128,
    max_steps = 40
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_edits_imported_attachments() -> impl Driver {
    EditDriver::imported(true)
}

/// A closed run whose `exec` call made a nested call with an unknown
/// result. The edit driver of sawyer-runtime makes the state with real calls.
/// Preserve seals the branch with the real archive code of Sawyer, and the
/// model requires that the sealed branch names the nested call. The model is
/// `edits.qnt` in the checkout of sawyer-runtime that this build uses.
fn nested_unknown(retained: bool, init: &str, must_take: &[&str]) -> quint_connect::Result {
    edits::replay_nested_unknown::<edit_archive::SawyerEdits>(
        "sawyer-edits",
        retained,
        init,
        must_take,
    )
}

#[test]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_edits_nested_unknown() -> quint_connect::Result {
    nested_unknown(false, "initNestedUnknown", &["Preserve", "Clear"])
}

#[test]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_sawyer_edits_retained_nested_unknown() -> quint_connect::Result {
    nested_unknown(
        true,
        "initRetainedNestedUnknown",
        &["Retract", "Preserve", "Clear"],
    )
}
