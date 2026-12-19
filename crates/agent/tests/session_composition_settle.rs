//! Rule S on reachable kernel phases through the public composition boundary.
#![allow(clippy::unwrap_used)]
use futures::executor::block_on;
use sawyer_agent::composition::Composition;
use sawyer_runtime::{checkpoint::Phase, protocol::*};
use std::sync::Arc;
#[allow(dead_code)]
#[path = "support/composition_fixture.rs"]
mod fixture;

#[path = "support/composition_phases.rs"]
mod phases;
use phases::{source, Case};

#[test]
fn each_interrupted_phase_settles_without_external_capabilities_or_applying_held_inputs() {
    for case in [
        Case::Ready,
        Case::Finishing,
        Case::Model,
        Case::FailedKeep,
        Case::Pending,
        Case::Authorizing,
        Case::WaitingApproval,
        Case::Prepared,
        Case::Running,
        Case::Terminal,
    ] {
        let mut cp = source(case);
        fixture::admit(&mut cp, "h0", ControlKind::Steer(fixture::user("h0")));
        fixture::admit(&mut cp, "h1", ControlKind::Steer(fixture::user("h1")));
        cp.validate().unwrap();
        let mut held: Vec<_> = cp
            .controls
            .iter()
            .filter(|c| !c.applied && !c.closed)
            .cloned()
            .collect();
        let expected_ids: Vec<_> = held.iter().map(|c| c.id.clone()).collect();
        assert!(expected_ids.contains(&Id("h0".into())));
        assert!(expected_ids.contains(&Id("h1".into())));
        // Before the first model request, even the original input has not
        // been applied. It is held too; its label does not make it history.
        // terminal() transfers unapplied input to the next run. Its scheduling
        // run changes; the original admission_run, body and receipt fields do
        // not. This is the existing kernel transition, not a new release choice.
        let transferred: Vec<_> = held
            .iter()
            .filter(|c| c.run == cp.run)
            .map(|c| c.id.clone())
            .collect();
        for control in &mut held {
            if control.run == cp.run {
                control.run = cp.run + 1;
            }
        }
        // open constructs only the inert capabilities. If any provider or
        // authorization entry is reached it returns a settlement failure.
        let (session, report) = block_on(Composition::ephemeral(
            cp,
            Limits::default(),
            Arc::from("local"),
        ))
        .unwrap_or_else(|e| panic!("{case:?}: {e}"));
        let view = session.held_inputs().unwrap();
        assert_eq!(view.ids, expected_ids, "{case:?}");
        let after: Vec<_> = view
            .checkpoint
            .controls
            .iter()
            .filter(|c| view.ids.contains(&c.id))
            .cloned()
            .collect();
        assert_eq!(held, after, "{case:?}");
        for id in transferred {
            assert!(view.checkpoint.events.iter().any(|event|matches!(&event.kind, EventKind::Transferred {id: moved, ..} if *moved == id)), "{case:?}: missing transfer");
        }
        assert!(!view.checkpoint.owner_active, "{case:?}");
        assert!(
            matches!(view.checkpoint.phase, Phase::Terminal(_)),
            "{case:?}"
        );
        assert_eq!(
            report.unknown.len(),
            usize::from(case == Case::Running),
            "{case:?}"
        );
    }
}
