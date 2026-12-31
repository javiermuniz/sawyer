//! The tool lists of a session whose list can change during a run.
//!
//! Model: `specs/agent-runtime/plan_mode_api.qnt`.
use super::*;
use crate::{
    native_authorization::Policy,
    native_configuration::{BoundTool, NativeTools},
};
use sawyer_runtime_host::controller::ToolList;

impl Composition {
    /// The tool lists of this session, for a caller that changes the list
    /// during a run. `list` is the list of the session now, and it has a
    /// label. The caller keeps the result for the session, and gives a copy
    /// to each run.
    pub fn session_tools(&self, policy: Policy, list: ToolList) -> Result<NativeTools, Error> {
        let checkpoint = self.0.runtime.snapshot_shared()?;
        Ok(NativeTools::resume(policy, list, &checkpoint)?)
    }

    /// The tool lists of this session for a caller with one list for each
    /// run: print mode, ACP, and a child. `label` names the list. The serial
    /// of the stored policy revision continues, as in
    /// [`Composition::session_tools`]. Thus a session that the terminal
    /// wrote continues here, and a later run of the terminal gets no
    /// revision that the session had before.
    pub fn fixed_tools(
        &self,
        policy: Policy,
        label: &str,
        tools: Vec<BoundTool>,
    ) -> Result<NativeTools, Error> {
        self.session_tools(policy, ToolList::labeled(label, tools))
    }

    /// Give the session a different tool list: with a live run, and with no
    /// run. The change is one commit of a new policy revision. The runtime
    /// then asks again for each call of a live run that has no dispatch
    /// reservation, and the next model request has the tools and the system
    /// text of `list`. On an error, the session keeps its list.
    ///
    /// The start of a run reads the revision of `tools` and commits it. The
    /// gate keeps this change out of that window.
    ///
    /// A session that needs a new open takes no change, as for each other
    /// commit with the gate.
    pub fn change_tool_list(&self, tools: &NativeTools, list: ToolList) -> Result<(), Error> {
        let mut gate = self.0.gate()?;
        if !matches!(gate.phase, GatePhase::Running(_) | GatePhase::Ready) {
            return Err(Error::Reopen);
        }
        let result = tools.lists.change(&self.0.runtime, list);
        if self.0.runtime.fenced() {
            gate.phase = GatePhase::Fenced;
        }
        Ok(result?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_configuration::{BUILD_LIST, PLAN_LIST};
    use crate::test_support::fixture;
    use futures::executor::block_on;
    use sawyer_runtime::protocol::Limits;

    /// The start of a run commits the revision of its lists. The result is
    /// the policy revision of the stored session after that commit.
    fn run_start(session: &Composition, tools: &NativeTools) -> String {
        let revision = tools.revision();
        session
            .0
            .runtime
            .transaction(|cp| cp.change_policy_revision(revision.to_string()))
            .unwrap();
        let stored = session.0.runtime.snapshot_shared().unwrap();
        stored.policy_revision.clone()
    }

    fn policy() -> Policy {
        crate::native_authorization::configuration()
    }

    /// A session with no run.
    fn session() -> Composition {
        let limits = Limits {
            rounds: 1,
            tools: 1,
            parallel: 1,
            model_retries: 0,
            nested: 1,
        };
        let (session, _) = block_on(Composition::ephemeral(
            fixture::natural_with_limits(fixture::Natural::Clean, limits.clone()),
            limits,
            policy().policy_revision,
        ))
        .unwrap();
        session
    }

    /// A session of the terminal continues in print mode, and then in the
    /// terminal again. Each process makes new lists from the stored session.
    /// The serial continues, so no revision of the session names two lists.
    #[test]
    fn the_serial_of_a_session_continues_from_one_mode_to_the_next() {
        let native = policy().policy_revision;
        let session = session();
        // The terminal in plan mode.
        let terminal = || {
            session
                .session_tools(
                    policy(),
                    ToolList::labeled(PLAN_LIST, Vec::<BoundTool>::new()),
                )
                .unwrap()
        };
        // Print mode: the list of the full tools.
        let print = || session.fixed_tools(policy(), BUILD_LIST, vec![]).unwrap();
        let mut stored = vec![run_start(&session, &terminal())];
        stored.push(run_start(&session, &print()));
        // The same list in the next process keeps its revision.
        assert_eq!(print().revision().as_ref(), stored[1].as_str());
        stored.push(run_start(&session, &terminal()));
        let expected = [(PLAN_LIST, 0), (BUILD_LIST, 1), (PLAN_LIST, 2)]
            .map(|(label, serial)| format!("{native}#tools:{label}:{serial}"));
        assert_eq!(stored, expected);
    }

    /// A session that needs a new open takes no change of its list: not a
    /// commit, and not a change of the lists of the caller.
    #[test]
    fn a_session_that_needs_a_new_open_refuses_a_change_of_the_list() {
        let session = session();
        let tools = session.fixed_tools(policy(), BUILD_LIST, vec![]).unwrap();
        let before = run_start(&session, &tools);
        let stored = || {
            let stored = session.0.runtime.snapshot_shared().unwrap();
            stored.policy_revision.clone()
        };
        let plan = || ToolList::labeled(PLAN_LIST, Vec::<BoundTool>::new());
        for phase in [GatePhase::NeedsReopen, GatePhase::Fenced] {
            session.0.gate().unwrap().phase = phase;
            let result = session.change_tool_list(&tools, plan());
            assert!(matches!(result, Err(Error::Reopen)));
            assert_eq!(stored(), before);
            assert_eq!(tools.revision().as_ref(), before.as_str());
        }
        // A session that can start a run takes the change.
        session.0.gate().unwrap().phase = GatePhase::Ready;
        session.change_tool_list(&tools, plan()).unwrap();
        assert_eq!(
            stored(),
            format!("{}#tools:{PLAN_LIST}:1", policy().policy_revision)
        );
        assert_eq!(tools.revision().as_ref(), stored().as_str());
    }
}
