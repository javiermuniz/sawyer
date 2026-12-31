//! An interactive parent registers a child before launch. The member links
//! and the single grouped observation commit together, including on replay.
use super::*;
use sawyer_runtime::{input, store::ChildContinuations};
use sawyer_runtime_session::child_record::{
    branch, key, ChildRegistration, ChildReportMeta, RECEIPT_PREFIX,
};
use serde::Deserialize;
use std::collections::BTreeSet;

fn decode_registration(
    row: &serde_json::Value,
) -> Result<ChildRegistration, sawyer_runtime::protocol::Error> {
    ChildRegistration::deserialize(row)
        .map_err(|e| sawyer_runtime::protocol::Error::Operation(e.to_string()))
}

fn encode_registration(
    registration: &ChildRegistration,
) -> Result<serde_json::Value, sawyer_runtime::protocol::Error> {
    serde_json::to_value(registration)
        .map_err(|e| sawyer_runtime::protocol::Error::Operation(e.to_string()))
}

/// Validate membership and install the links in the same transaction as
/// the observation. Both live callbacks and crash recovery use this rule.
fn prepare_report(
    cp: &mut Checkpoint,
    ids: &[&str],
    render: impl FnOnce(&[usize]) -> String,
) -> Result<Option<AdmittedControl>, sawyer_runtime::protocol::Error> {
    let active_branch = branch(cp);
    let mut seen = BTreeSet::new();
    let mut selected = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        if !seen.insert(id) {
            continue;
        }
        let k = key(id);
        let Some(value) = cp.host.get_inline(&k) else {
            continue;
        };
        let registration = decode_registration(value)?;
        if registration.is_pending(cp, active_branch) {
            selected.push((index, k, registration));
        }
    }
    if selected.is_empty() {
        return Ok(None);
    }
    let request = uuid::Uuid::new_v4();
    let receipt = Id(format!("{RECEIPT_PREFIX}{request}"));
    let positions = selected
        .iter()
        .map(|(index, _, _)| *index)
        .collect::<Vec<_>>();
    let body = render(&positions);
    for (_, k, mut registration) in selected {
        registration.report = None;
        registration.receipt = Some(receipt.0.clone());
        *cp.host
            .inline_mut(&k)
            .map_err(sawyer_runtime::protocol::Error::Operation)? =
            encode_registration(&registration)?;
    }
    Ok(Some(AdmittedControl {
        id: receipt,
        lane: cp.lane.clone(),
        scope: cp.scope.clone(),
        principal: crate::provenance::CHILD_MANAGER.into(),
        kind: ControlKind::Observation(
            input::external(
                Id(format!("child-message:{request}")),
                "subagent".into(),
                body,
            )
            .into(),
        ),
    }))
}

impl Composition {
    pub(super) fn child_operations(&self) -> &ChildContinuations {
        self.0
            .children
            .get_or_init(|| self.0.runtime.child_continuations())
    }

    pub fn enable_child_continuations(&self) {
        self.child_operations();
    }

    /// Check a background UI callback against the active branch. The durable
    /// admission repeats this check before applying any terminal result.
    pub fn expects_background_child(&self, id: &str) -> Result<bool, Error> {
        let cp = self.0.runtime.snapshot_shared()?;
        match cp.host.get_inline(&key(id)) {
            Some(row) => Ok(decode_registration(row)?.is_pending(&cp, branch(&cp))),
            None => Ok(false),
        }
    }

    /// Register the manager-generated child identity against this parent and
    /// branch. Caller input never chooses the identity.
    pub fn register_background_child(&self, id: &str) -> Result<(), Error> {
        self.register(id, None)
    }

    pub fn register_named_child(
        &self,
        id: &str,
        display: &str,
        kind: &str,
        description: &str,
        soft_turns: Option<usize>,
    ) -> Result<(), Error> {
        self.register(
            id,
            Some(ChildReportMeta {
                display: display.into(),
                kind: kind.into(),
                description: description.into(),
                soft_turns,
                order: 0,
            }),
        )
    }

    fn register(&self, id: &str, report: Option<ChildReportMeta>) -> Result<(), Error> {
        let mut gate = self.0.gate()?;
        if !matches!(gate.phase, GatePhase::Running(_) | GatePhase::Ready) {
            return Err(Error::Reopen);
        }
        let result = self.0.runtime.transaction(|cp| {
            let key = key(id);
            if id.is_empty()
                || cp
                    .host
                    .as_object()
                    .is_some_and(|host| host.records().contains_key(&key))
            {
                return Err(sawyer_runtime::protocol::Error::Conflict);
            }
            let next_order = cp.host.as_object().map_or(0, |o| o.records().len() as u64) + 1;
            let report = report.map(|mut meta| {
                meta.order = next_order;
                meta
            });
            let registration = ChildRegistration {
                parent: cp.lane.0.clone(),
                scope: cp.scope.clone(),
                branch: branch(cp),
                receipt: None,
                report,
                retired: false,
            };
            *cp.host
                .inline_mut(&key)
                .map_err(sawyer_runtime::protocol::Error::Operation)? =
                encode_registration(&registration)?;
            Ok(())
        });
        if self.0.runtime.fenced() {
            gate.phase = GatePhase::Fenced;
        }
        result?;
        self.child_operations();
        Ok(())
    }

    /// Admit a terminal callback from the parent-owned manager. Build its
    /// text only for new, registered members in the supplied group order.
    /// Returns false for duplicates, stale branches and another parent's child.
    pub fn deliver_background_children(
        &self,
        ids: &[&str],
        render: impl FnOnce(&[usize]) -> String,
    ) -> Result<bool, Error> {
        let mut gate = self.0.gate()?;
        if !matches!(gate.phase, GatePhase::Running(_) | GatePhase::Ready) {
            return Err(Error::Reopen);
        }
        let result = self
            .child_operations()
            .deliver(|cp| prepare_report(cp, ids, render));
        if self.0.runtime.fenced() {
            gate.phase = GatePhase::Fenced;
        }
        Ok(result?.is_some())
    }

    pub(crate) fn recovery_candidates(
        cp: &Checkpoint,
    ) -> Result<Vec<(&str, Option<ChildReportMeta>)>, Error> {
        let mut candidates = Vec::new();
        if let Some(host) = cp.host.as_object() {
            let mut active = None;
            for (key, entry) in host.records() {
                let sawyer_runtime::host_value::NamespaceRecord::Json(row) = entry else {
                    continue;
                };
                if let Some(id) = sawyer_runtime_session::child_record::registered_id(key) {
                    let registration = decode_registration(row)?;
                    if registration.is_pending(cp, *active.get_or_insert_with(|| branch(cp))) {
                        candidates.push((id, registration.report));
                    }
                }
            }
            candidates.sort_by_key(|(_, report)| report.as_ref().map(|meta| meta.order));
        }
        Ok(candidates)
    }

    /// The manager finishes the isolated worktree after the child commits its
    /// terminal answer. Persist just the note for the originally registered run.
    pub fn record_child_worktree_note(&self, note: &str) -> Result<(), Error> {
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        let runtime = &self.0.runtime;
        let result = runtime.transaction(|cp| {
            if cp.run != 1 || !matches!(cp.phase, Phase::Terminal(_)) {
                return Err(sawyer_runtime::protocol::Error::Conflict);
            }
            *cp.host
                .inline_mut(sawyer_runtime_session::child_record::WORKTREE_NOTE)
                .map_err(sawyer_runtime::protocol::Error::Operation)? = note.into();
            Ok(())
        });
        if runtime.fenced() {
            gate.phase = GatePhase::Fenced;
        }
        Ok(result?)
    }

    /// Record a result discovered at owning open. Only a live callback can
    /// grant permission to start the parent without a person's prompt.
    pub(crate) fn recover_background_children(
        &self,
        ids: &[&str],
        retired: &[&str],
        render: impl FnOnce(&[usize]) -> String,
    ) -> Result<bool, Error> {
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        let runtime = &self.0.runtime;
        let durability = runtime.durability()?;
        let result = runtime.transaction(|cp| {
            let active = branch(cp);
            for id in retired {
                let k = key(id);
                if let Some(value) = cp.host.get_inline(&k) {
                    let mut registration = decode_registration(value)?;
                    if registration.is_pending(cp, active) {
                        registration.report = None;
                        registration.retired = true;
                        *cp.host
                            .inline_mut(&k)
                            .map_err(sawyer_runtime::protocol::Error::Operation)? =
                            encode_registration(&registration)?;
                    }
                }
            }
            let Some(control) = prepare_report(cp, ids, render)? else {
                return Ok(false);
            };
            cp.admit(control, durability)?;
            Ok(true)
        });
        if runtime.fenced() {
            gate.phase = GatePhase::Fenced;
        }
        Ok(result?)
    }
}
