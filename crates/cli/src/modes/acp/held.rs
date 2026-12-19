//! Explain how to resume a session that has held inputs.
use sawyer_agent::composition::HeldRefusal;

pub(super) fn refusal(refusal: &HeldRefusal) -> &'static str {
    match refusal {
        HeldRefusal::List(_) => "this session has held inputs. Set heldInputs to \"send\" to send them before the new prompt, or to \"drop\" to remove them.",
        HeldRefusal::CannotSend => "this session has held inputs that this mode cannot send. Set heldInputs to \"drop\" to remove them.",
        HeldRefusal::CannotDrop { all_prompts: true } => "held inputs cannot be dropped while a tool result is unknown. Set heldInputs to \"send\" to continue with the held prompts.",
        HeldRefusal::CannotDrop { all_prompts: false } => "held inputs cannot be dropped while a tool result is unknown.",
    }
}
