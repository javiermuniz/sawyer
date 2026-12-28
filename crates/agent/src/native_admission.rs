//! Local user-message adaptation over the existing composition admission gate.
//! No retry, receipt synthesis, execution or completion calculation lives here.
use crate::{composition, provenance};
use sawyer_ai::UserMessage;
use sawyer_runtime::protocol::{AdmittedControl, AdmittedDismissal, ControlKind, Id, Receipt};
use sawyer_runtime_host::controller::Configuration;
use std::borrow::Borrow;

pub use composition::{HeldAction, HeldRefusal};

#[derive(Debug, thiserror::Error)]
pub enum NativeAdmissionError {
    #[error(transparent)]
    Encode(#[from] serde_json::Error),
    #[error(transparent)]
    Composition(#[from] composition::Error),
}

impl NativeAdmissionError {
    /// A failed durable save may already have installed the prompt.
    pub fn is_storage_failure(&self) -> bool {
        matches!(
            self,
            Self::Composition(composition::Error::Runtime(
                sawyer_runtime::protocol::Error::Storage(_)
            ))
        )
    }
}

/// Commands accepted by an idle session or its running stream. The wire command
/// ID correlates the RPC response; the local host mints the receipt identity.
pub enum RunControl {
    Steer(UserMessage),
    /// Refuse if this stream can no longer apply input to its own run.
    SteerCurrent(UserMessage),
    /// Steering prompt injected when a child hits its soft turn limit.
    WrapUp(UserMessage),
    FollowUp(UserMessage),
    Abort,
}

fn encode_prompt(
    request: uuid::Uuid,
    prompt: &UserMessage,
) -> Result<sawyer_runtime::protocol::Message, serde_json::Error> {
    sawyer_runtime_host::codec::encode_user(Id(format!("message:{request}")), prompt)
}

impl RunControl {
    fn encode(self) -> Result<(Id, ControlKind), serde_json::Error> {
        let request = uuid::Uuid::new_v4();
        let (id, kind) = match self {
            RunControl::Steer(prompt) | RunControl::SteerCurrent(prompt) => (
                Id(format!("input:{request}")),
                ControlKind::Steer(encode_prompt(request, &prompt)?.into()),
            ),
            RunControl::WrapUp(prompt) => (
                Id(format!(
                    "{}{request}",
                    sawyer_runtime_session::child_record::WRAP_UP_PREFIX
                )),
                ControlKind::Steer(encode_prompt(request, &prompt)?.into()),
            ),
            RunControl::FollowUp(prompt) => (
                Id(format!("input:{request}")),
                ControlKind::FollowUp(encode_prompt(request, &prompt)?.into()),
            ),
            RunControl::Abort => (Id(format!("input:{request}")), ControlKind::Cancel),
        };
        Ok((id, kind))
    }
}

impl composition::RunStream {
    /// Admit once against this stream's ticket. Only a committed, open Cancel
    /// signals its running tools. A late message's receipt names its successor.
    pub fn submit_control(&mut self, control: RunControl) -> Result<Receipt, NativeAdmissionError> {
        let active_only = matches!(control, RunControl::SteerCurrent(_));
        let (id, kind) = control.encode()?;
        Ok(self.admit_control(id, kind, active_only)?)
    }
}

impl composition::Composition {
    /// Queue input without claiming the lane. An idle abort is acknowledged
    /// without a receipt because there is no run to cancel.
    pub fn submit_idle_control(
        &self,
        control: RunControl,
    ) -> Result<Option<Receipt>, NativeAdmissionError> {
        if matches!(control, RunControl::SteerCurrent(_) | RunControl::WrapUp(_)) {
            return Err(composition::Error::Input("the run has ended").into());
        }
        let (id, kind) = control.encode()?;
        Ok(self.admit_idle_control(id, kind)?)
    }
}

pub(crate) fn dismissals(view: &composition::HeldView, reason: &str) -> Vec<AdmittedDismissal> {
    view.ids
        .iter()
        .map(|control| AdmittedDismissal {
            id: Id(format!("dismiss:{}", uuid::Uuid::new_v4())),
            lane: view.checkpoint.lane.clone(),
            scope: view.checkpoint.scope.clone(),
            principal: provenance::SESSION_INPUT.into(),
            control: control.clone(),
            reason: reason.into(),
        })
        .collect()
}

/// Submit once. An accepted-but-not-started outcome requires reopen; callers
/// must not retry by minting new ids. The composition owns the authoritative
/// held-set check and the atomic dismissal/admission, claim and release rules.
pub fn start_native(
    session: &composition::Composition,
    prompt: impl Borrow<UserMessage>,
    held: HeldAction,
    configuration: Configuration,
) -> Result<composition::StartOutcome, NativeAdmissionError> {
    let view = session.held_at_start()?;
    let lane = view.checkpoint.lane.clone();
    let scope = view.checkpoint.scope.clone();
    let choice = if view.ids.is_empty() {
        // An empty Drop would otherwise trigger the gate's unknown-tool check.
        composition::HeldChoice::None
    } else {
        match held {
            HeldAction::Refuse => composition::HeldChoice::None,
            HeldAction::Send => composition::HeldChoice::Send,
            HeldAction::Drop => {
                composition::HeldChoice::Drop(dismissals(&view, provenance::HEADLESS_DROP_HELD))
            }
        }
    };
    drop(view);
    let request = uuid::Uuid::new_v4();
    let message = encode_prompt(request, prompt.borrow())?;
    drop(prompt);
    Ok(session.start(
        AdmittedControl {
            id: Id(format!("input:{request}")),
            lane,
            scope,
            principal: provenance::SESSION_INPUT.into(),
            kind: ControlKind::Steer(message.into()),
        },
        choice,
        configuration,
    )?)
}

#[cfg(test)]
#[path = "native_admission_tests.rs"]
mod tests;
