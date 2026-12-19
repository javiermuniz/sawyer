//! Read-only headless preflight. The subsequent admission checks the choice
//! again under the gate and verifies the concrete dismissal identities.
use super::*;

#[derive(Clone, Copy)]
pub enum HeldAction {
    Refuse,
    Send,
    Drop,
}

pub enum HeldRefusal {
    List(HeldListing),
    CannotSend,
    CannotDrop { all_prompts: bool },
}

pub struct HeldListing(HeldView);

pub enum HeldEntry<'a> {
    Prompt(HeldMessage<'a>),
    FollowUp(HeldMessage<'a>),
    Mail(HeldMessage<'a>),
    Retry(&'a serde_json::Value),
}

pub struct HeldMessage<'a>(&'a Message);

impl<'a> HeldMessage<'a> {
    pub fn text_blocks(&self) -> impl Iterator<Item = &'a str> {
        self.0.content.iter().filter_map(|part| match part {
            Content::Text(text) => Some(text.as_str()),
            _ => None,
        })
    }

    pub fn image_types(&self) -> impl Iterator<Item = &'a str> {
        self.0.content.iter().filter_map(|part| match part {
            Content::Image { mime, .. } => Some(mime.as_str()),
            _ => None,
        })
    }
    /// Stored foreign inputs can have parts the native user-message encoder
    /// cannot produce. The listing identifies their kind without reading bodies.
    pub fn unsupported_kinds(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.0.content.iter().filter_map(|part| match part {
            Content::ToolCall(_) => Some("tool call"),
            Content::ToolResult { .. } => Some("tool result"),
            Content::Extension { .. } => Some("extension"),
            Content::Image { .. } | Content::Text(_) => None,
        })
    }
}

impl HeldListing {
    /// Unapplied reports are already authorized. They are separate from the
    /// controls for which the person must choose send or drop.
    pub fn pending_child_result_count(&self) -> usize {
        sawyer_runtime_session::child_record::pending_reports(&self.0.checkpoint).len()
    }

    pub fn count(&self) -> usize {
        self.0.ids.len()
    }

    /// The captured ids and controls have the same admission order. No body
    /// leaves the shared checkpoint or is copied into this projection.
    pub fn entries(&self) -> impl Iterator<Item = HeldEntry<'_>> {
        let mut ids = self.0.ids.iter().peekable();
        self.0
            .checkpoint
            .controls
            .iter()
            .filter_map(move |control| {
                if ids.peek().copied() != Some(&control.id) {
                    return None;
                }
                ids.next();
                match &control.kind {
                    ControlKind::Steer(message) => Some(HeldEntry::Prompt(HeldMessage(message))),
                    ControlKind::FollowUp(message) => {
                        Some(HeldEntry::FollowUp(HeldMessage(message)))
                    }
                    ControlKind::Observation(message) => {
                        Some(HeldEntry::Mail(HeldMessage(message)))
                    }
                    ControlKind::Retry(settings) => Some(HeldEntry::Retry(settings)),
                    _ => None,
                }
            })
    }
}

pub(super) fn view(gate: &Gate, checkpoint: Arc<Checkpoint>) -> HeldView {
    if gate.held.is_empty() {
        return HeldView {
            ids: Vec::new(),
            checkpoint,
        };
    }
    let ids = checkpoint
        .controls
        .iter()
        .filter(|control| {
            !control.closed && !control.applied && gate.held.contains_key(&control.id)
        })
        .map(|control| control.id.clone())
        .collect();
    HeldView { ids, checkpoint }
}

fn all_prompts(gate: &Gate) -> bool {
    gate.held
        .values()
        .all(|kind| matches!(kind, ControlClass::Steer | ControlClass::FollowUp))
}

pub(super) fn check(gate: &Gate, cp: &Checkpoint, action: HeldAction) -> Result<(), Error> {
    match action {
        HeldAction::Refuse if !gate.held.is_empty() => Err(Error::Held),
        HeldAction::Send if !all_prompts(gate) => Err(Error::HeldKind),
        HeldAction::Drop if !gate.held.is_empty() && unknown(cp) => Err(Error::Unknown),
        _ => Ok(()),
    }
}

impl Composition {
    /// Inspect only unapplied inputs captured at this open, in admission order.
    pub fn held_listing(&self) -> Result<HeldListing, Error> {
        Ok(HeldListing(self.held_inputs()?))
    }

    /// Explicit dialog Send, with no new user prompt. A crash before the
    /// first reservation leaves the original controls held on the next open.
    pub fn send_held(&self, configuration: Configuration) -> Result<PendingStart, Error> {
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        let cp = self.0.runtime.snapshot_shared()?;
        check(&gate, &cp, HeldAction::Send)?;
        if gate.held.is_empty() {
            return Err(Error::Input("no held inputs"));
        }
        if unknown(&cp) {
            return Err(Error::UnknownHeldSend);
        }
        if let Some(blocker) = cp.successor_blocker() {
            return Ok(PendingStart::NotStarted(Completion::NotStarted(blocker)));
        }
        let follow_ups = gate
            .held
            .iter()
            .filter(|(_, kind)| **kind == ControlClass::FollowUp)
            .map(|(id, _)| id.clone())
            .collect();
        self.claim_pending(&mut gate, cp, configuration, follow_ups)
    }

    /// Drop exactly the captured controls in one transaction without a claim.
    pub fn drop_held(&self) -> Result<(), Error> {
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        let runtime = &self.0.runtime;
        let cp = runtime.snapshot_shared()?;
        check(&gate, &cp, HeldAction::Drop)?;
        let durability = runtime.durability()?;
        let requests = crate::native_admission::dismissals(
            &view(&gate, cp),
            crate::provenance::INTERACTIVE_DROP_HELD,
        );
        let result = runtime.transaction(|cp| {
            for request in requests {
                cp.dismiss_control(request, durability.clone())?;
            }
            Ok(())
        });
        if runtime.fenced() {
            gate.phase = GatePhase::Fenced;
        }
        result?;
        gate.held.clear();
        Ok(())
    }

    pub fn preflight_held(&self, action: HeldAction) -> Result<Option<HeldRefusal>, Error> {
        let gate = self.0.gate()?;
        require_ready(&gate)?;
        let checkpoint = self.0.runtime.snapshot_shared()?;
        if gate.held.is_empty() {
            return Ok(None);
        }
        match check(&gate, &checkpoint, action) {
            Ok(()) => Ok(None),
            Err(Error::Held) => Ok(Some(HeldRefusal::List(HeldListing(view(
                &gate, checkpoint,
            ))))),
            Err(Error::HeldKind) => Ok(Some(HeldRefusal::CannotSend)),
            Err(Error::Unknown) => Ok(Some(HeldRefusal::CannotDrop {
                all_prompts: all_prompts(&gate),
            })),
            Err(error) => Err(error),
        }
    }
}
