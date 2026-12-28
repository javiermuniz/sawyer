//! Session identity and the admission/branch gate. The controller holds one
//! session-wide admission mutex across these decisions and the corresponding
//! Runtime transactions. Filesystem I/O never supplies an inferred sync proof:
//! every reopen and every new binding require an acknowledged file+directory sync.
use crate::SessionEntry;
use sawyer_runtime::{
    checkpoint::{Checkpoint, Phase as RunPhase, ToolState},
    protocol::Id,
};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub session: String,
    pub marker: Option<String>,
    pub lane: Id,
}
impl Identity {
    /// Versioned, unambiguous encoding. Storage hashes this opaque identity for
    /// directory names; untrusted session/entry text is never used as a path.
    pub fn new(session: &str, marker: Option<&str>) -> Self {
        let encoded = serde_json::to_string(&(1_u32, session, marker))
            .expect("strings and an integer always serialize");
        Self {
            session: session.into(),
            marker: marker.map(str::to_owned),
            lane: Id(format!("sawyer:{encoded}")),
        }
    }
    pub fn from_entries(session: &str, entries: &[SessionEntry]) -> Self {
        let marker = entries
            .iter()
            .rev()
            .find(|entry| !entry.id().starts_with("runtime:") && changes_context(entry))
            .map(SessionEntry::id);
        Self::new(session, marker)
    }
}
pub(crate) fn changes_context(entry: &SessionEntry) -> bool {
    // Compaction is interpreted by build_session_context's range pass, not
    // entry_to_message. Leaf changes the branch without adding a message.
    match entry {
        SessionEntry::Leaf { .. } | SessionEntry::Compaction { .. } => true,
        SessionEntry::Message { .. }
        | SessionEntry::BranchSummary { .. }
        | SessionEntry::CustomMessage { .. } => {
            crate::compaction::entry_to_message(entry, 0).is_some()
        }
        SessionEntry::ThinkingLevelChange { .. }
        | SessionEntry::ModelChange { .. }
        | SessionEntry::ActiveToolsChange { .. }
        | SessionEntry::Custom { .. }
        | SessionEntry::Label { .. }
        | SessionEntry::SessionInfo { .. } => false,
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneSummary {
    pub lane: Id,
    pub terminal: bool,
    pub pending: bool,
    pub owner: bool,
    pub unresolved: bool,
}
impl LaneSummary {
    pub fn from_checkpoint(checkpoint: &Checkpoint) -> Self {
        Self {
            lane: checkpoint.lane.clone(),
            terminal: matches!(checkpoint.phase, RunPhase::Terminal(_)),
            pending: checkpoint.controls.iter().any(|c| !c.applied && !c.closed),
            owner: checkpoint.owner_active,
            unresolved: checkpoint
                .tools
                .iter()
                .any(|t| matches!(t.state, ToolState::Running(_) | ToolState::Uncertain { .. })),
        }
    }
    pub fn quiescent(&self) -> bool {
        self.terminal && !self.pending && !self.owner && !self.unresolved
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Ready,
    Branch,
    Sync,
    Fenced,
    Recovery,
    Conflict(BTreeSet<Id>),
}
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("control targets another session lane")]
    StaleLane,
    #[error("session binding is not ready: {0:?}")]
    NotReady(Phase),
    #[error("the previous lane still has pending or active work")]
    PendingWork,
    #[error("a branch cannot change session identity")]
    ForeignSession,
}
#[derive(Clone, Debug)]
pub struct Gate {
    identity: Identity,
    phase: Phase,
    conflicts: BTreeSet<Id>,
}
impl Gate {
    /// Inventory is read under the stable session-identity lease, including
    /// recovery copies. Recover old checkpoint owners before summarizing them.
    pub fn reopen(identity: Identity, inventory: &[LaneSummary], torn: bool) -> Self {
        let conflicts = inventory
            .iter()
            .filter(|s| s.lane != identity.lane && !s.quiescent())
            .map(|s| s.lane.clone())
            .collect::<BTreeSet<_>>();
        let phase = if !conflicts.is_empty() {
            Phase::Conflict(conflicts.clone())
        } else if torn {
            Phase::Recovery
        } else {
            Phase::Sync
        };
        Self {
            identity,
            phase,
            conflicts,
        }
    }
    pub fn conflicts(&self) -> &BTreeSet<Id> {
        &self.conflicts
    }
    pub fn identity(&self) -> &Identity {
        &self.identity
    }
    pub fn phase(&self) -> &Phase {
        &self.phase
    }
    pub fn admit(&self, target: &Id) -> Result<(), Error> {
        if target != &self.identity.lane {
            return Err(Error::StaleLane);
        }
        self.require(&Phase::Ready)
    }
    pub fn begin_branch(&mut self, current: &LaneSummary) -> Result<(), Error> {
        self.require(&Phase::Ready)?;
        if current.lane != self.identity.lane {
            return Err(Error::StaleLane);
        }
        if !current.quiescent() {
            return Err(Error::PendingWork);
        }
        self.phase = Phase::Branch;
        Ok(())
    }
    /// Call only after a complete append answer. Any error or cancellation
    /// after I/O starts must fence the gate, even if all bytes reached the log.
    pub fn appended(&mut self, identity: Identity) -> Result<(), Error> {
        self.require(&Phase::Branch)?;
        if identity.session != self.identity.session {
            self.fence();
            return Err(Error::ForeignSession);
        }
        self.identity = identity;
        self.phase = Phase::Sync;
        Ok(())
    }
    pub fn copied_recovery(&mut self) -> Result<(), Error> {
        self.require(&Phase::Recovery)?;
        self.phase = Phase::Sync;
        Ok(())
    }
    pub fn synced(&mut self) -> Result<(), Error> {
        self.require(&Phase::Sync)?;
        self.phase = Phase::Ready;
        Ok(())
    }
    pub fn fence(&mut self) {
        self.phase = Phase::Fenced;
    }
    pub fn refresh_inventory(
        &mut self,
        inventory: &[LaneSummary],
        torn: bool,
    ) -> Result<(), Error> {
        if !matches!(self.phase, Phase::Conflict(_)) {
            return Err(Error::NotReady(self.phase.clone()));
        }
        *self = Self::reopen(self.identity.clone(), inventory, torn);
        Ok(())
    }
    fn require(&self, expected: &Phase) -> Result<(), Error> {
        if &self.phase == expected {
            Ok(())
        } else {
            Err(Error::NotReady(self.phase.clone()))
        }
    }
}

#[cfg(test)]
#[path = "runtime_binding_tests.rs"]
mod tests;
