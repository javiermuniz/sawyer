//! Pure open-time drain for an unfinished lane using runtime settlement.
use super::probe::{OpenPoint, TraceSink};
use super::*;

pub(super) fn cancel(runtime: &Runtime, revision: Option<&str>) -> Result<(), Error> {
    let durability = runtime.durability()?;
    runtime.transaction(|cp| {
        let id = loop {
            let id = Id(uuid::Uuid::new_v4().to_string());
            if !cp.controls.iter().any(|c| c.id == id) {
                break id;
            }
        };
        // This commit releases each call that waits for an approval. The
        // revision is the plain policy text, so the stored label and the
        // serial of the tool list are lost here: the next list of the
        // session starts at serial 0 again. No call of the old run starts
        // after this commit. javiermuniz/sawyer-runtime#22 asks for a
        // runtime function that gives the next revision of the stored list.
        if let Some(revision) = revision {
            cp.change_policy_revision(revision.into())?;
        }
        cp.admit(
            AdmittedControl {
                id,
                lane: cp.lane.clone(),
                scope: cp.scope.clone(),
                principal: crate::provenance::SESSION_COMPOSITION.into(),
                kind: ControlKind::Cancel,
            },
            durability,
        )?;
        Ok(())
    })?;
    Ok(())
}

pub(super) fn settle<T: TraceSink>(
    runtime: &Runtime,
    revision: &str,
    trace: &T,
) -> Result<(), Error> {
    if matches!(runtime.snapshot_shared()?.phase, Phase::Terminal(_)) {
        return Ok(());
    }
    cancel(runtime, Some(revision))?;
    trace.on_open(OpenPoint::CancelCommitted, runtime, None);
    let owner = runtime.claim()?;
    trace.on_open(OpenPoint::Claimed, runtime, None);
    owner
        .settle_cancelled(Some(revision))
        .map_err(|error| Error::Settle(error.to_string()))?;
    trace.on_open(OpenPoint::Drained, runtime, None);
    owner.release()?;
    // A release failure can happen before the snapshot check.
    let _ = runtime.snapshot_shared()?;
    trace.on_open(OpenPoint::Released, runtime, None);
    Ok(())
}
