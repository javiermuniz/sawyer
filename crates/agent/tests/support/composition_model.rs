use sawyer_runtime::{
    checkpoint::{Checkpoint, Phase, ToolState},
    protocol::*,
};
use serde::Deserialize;
use std::collections::BTreeSet;

pub(crate) fn bounded_id(id: &Id) -> Option<i64> {
    match id.0.as_str() {
        "h0" => Some(0),
        "h1" => Some(1),
        "n0" => Some(2),
        "n1" => Some(3),
        _ => None,
    }
}
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Image {
    pub(crate) stage: String,
    pub(crate) alive: bool,
    pub(crate) terminal: bool,
    pub(crate) settled: bool,
    pub(crate) outcome: String,
    pub(crate) after_close: BTreeSet<i64>,
    pub(crate) compatible: bool,
    pub(crate) reset: bool,
    pub(crate) revision: bool,
    pub(crate) local_limits: bool,
    pub(crate) pending: BTreeSet<i64>,
    pub(crate) applied: BTreeSet<i64>,
    pub(crate) closed: BTreeSet<i64>,
    pub(crate) committed: BTreeSet<i64>,
    pub(crate) order: Vec<i64>,
    pub(crate) other: BTreeSet<i64>,
    pub(crate) held: BTreeSet<i64>,
    pub(crate) released: BTreeSet<i64>,
    pub(crate) choice: String,
    pub(crate) request: i64,
    pub(crate) latest: i64,
    pub(crate) selected: i64,
    pub(crate) owners: BTreeSet<i64>,
    pub(crate) streams: BTreeSet<i64>,
    pub(crate) active: i64,
    pub(crate) next_ticket: i64,
    pub(crate) last_ticket: i64,
    pub(crate) lease: bool,
    pub(crate) surface: bool,
    pub(crate) crashed: bool,
    pub(crate) reopened: bool,
    pub(crate) needs_reopen: bool,
    pub(crate) unknown: bool,
    pub(crate) sibling: bool,
    pub(crate) cooperative: bool,
    pub(crate) cancelled: BTreeSet<i64>,
    pub(crate) signalled: BTreeSet<i64>,
    pub(crate) report: BTreeSet<i64>,
    pub(crate) report_returned: bool,
    pub(crate) status: String,
    pub(crate) published: bool,
    pub(crate) release_failed: bool,
}
impl Image {
    pub(crate) fn unopened(cp: &Checkpoint, alive: bool) -> Self {
        let input = |predicate: fn(&ControlRecord) -> bool| {
            cp.controls
                .iter()
                .filter(|c| predicate(c))
                .filter_map(|c| bounded_id(&c.id))
                .collect()
        };
        // The source's owner bit is a crashed process's durable fact, not
        // an execution owner of this unopened composition. Running is the
        // prospective unknown captured by the model's interrupted seed;
        // a separate real-open test pins Running -> Uncertain recovery.
        Self {
            stage: "opening".into(),
            alive,
            terminal: matches!(cp.phase, Phase::Terminal(_)),
            settled: false,
            outcome: "completed".into(),
            after_close: BTreeSet::new(),
            compatible: cp.execution_policy()
                == &sawyer_runtime_session::execution_policy::sawyer(),
            reset: matches!(
                cp.phase,
                Phase::ModelFailed {
                    chosen_resolution: Some(StreamResolution::Reset),
                    ..
                }
            ),
            revision: cp.policy_revision == "local",
            local_limits: cp.limits
                == Limits {
                    rounds: 3,
                    parallel: 2,
                    ..Limits::default()
                },
            pending: input(|c| !c.applied && !c.closed),
            applied: input(|c| c.applied),
            closed: input(|c| c.closed),
            committed: input(|_| true),
            order: cp
                .controls
                .iter()
                .filter_map(|c| bounded_id(&c.id))
                .collect(),
            other: input(|c| !matches!(c.kind, ControlKind::Steer(_))),
            held: BTreeSet::new(),
            released: BTreeSet::new(),
            choice: "none".into(),
            request: -1,
            latest: 0,
            selected: 0,
            owners: BTreeSet::new(),
            streams: BTreeSet::new(),
            active: -1,
            next_ticket: 0,
            last_ticket: -1,
            lease: alive,
            surface: alive,
            crashed: false,
            reopened: false,
            needs_reopen: false,
            unknown: cp
                .tools
                .iter()
                .any(|t| matches!(t.state, ToolState::Running(_) | ToolState::Uncertain { .. })),
            sibling: false,
            cooperative: true,
            cancelled: BTreeSet::new(),
            signalled: BTreeSet::new(),
            report: BTreeSet::new(),
            report_returned: false,
            status: "pending".into(),
            published: false,
            release_failed: false,
        }
    }
}
