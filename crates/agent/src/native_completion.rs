//! Sawyer's view of the published run status. Frontends choose how to present
//! each reason after draining their stream and releasing the owner.
use crate::{
    composition::{Completion, OpenReport},
    AgentEvent,
};
use sawyer_runtime::protocol::{BudgetReason, SuccessorBlock};

#[derive(Debug, PartialEq, Eq)]
pub enum NativeRunEnd {
    NotFinished,
    CompletedStored,
    CompletedVolatile,
    ModelRounds,
    ToolDispatches,
    ModelAttempts,
    ContextPreparations,
    ContextOverflow,
    UnspecifiedBudget,
    RunFailed(String),
    StorageFailure,
    UnknownToolOutcome,
    NoPendingMessage,
    UnresolvedTools,
    StartBudget,
    DroppedEarly,
}

impl From<Completion> for NativeRunEnd {
    fn from(status: Completion) -> Self {
        match status {
            Completion::NotFinished => Self::NotFinished,
            Completion::CompletedStored => Self::CompletedStored,
            Completion::CompletedVolatile => Self::CompletedVolatile,
            Completion::BudgetEnd(reason) => match reason {
                Some(BudgetReason::ModelRounds) => Self::ModelRounds,
                Some(BudgetReason::ToolDispatches) => Self::ToolDispatches,
                Some(BudgetReason::ModelAttempts) => Self::ModelAttempts,
                Some(BudgetReason::ContextPreparations) => Self::ContextPreparations,
                Some(BudgetReason::ContextOverflow) => Self::ContextOverflow,
                _ => Self::UnspecifiedBudget,
            },
            Completion::RunFailed(reason) => Self::RunFailed(reason),
            Completion::StorageFailure => Self::StorageFailure,
            Completion::UnknownToolOutcome => Self::UnknownToolOutcome,
            Completion::NotStarted(blocker) => match blocker {
                SuccessorBlock::NoPendingMessage => Self::NoPendingMessage,
                SuccessorBlock::UnresolvedTools => Self::UnresolvedTools,
                SuccessorBlock::Budget => Self::StartBudget,
                other => Self::RunFailed(format!("run not started: {other:?}")),
            },
            Completion::DroppedEarly => Self::DroppedEarly,
        }
    }
}

impl OpenReport {
    /// Notices for the new observer. The old run has already settled.
    pub fn into_recovery_events(self) -> impl Iterator<Item = AgentEvent> {
        self.unknown
            .into_iter()
            .map(|tool| AgentEvent::ToolRecoveryRequired {
                tool_call_id: tool.id.0,
                tool_name: tool.name,
                reason: "the previous run has no confirmed result for this call.".into(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composition::UnknownTool;
    use sawyer_runtime::protocol::Id;

    #[test]
    fn statuses_keep_each_budget_and_start_reason() {
        use Completion as C;
        use NativeRunEnd as N;
        for (status, expected) in [
            (C::NotFinished, N::NotFinished),
            (C::CompletedStored, N::CompletedStored),
            (C::CompletedVolatile, N::CompletedVolatile),
            (
                C::BudgetEnd(Some(BudgetReason::ModelRounds)),
                N::ModelRounds,
            ),
            (
                C::BudgetEnd(Some(BudgetReason::ToolDispatches)),
                N::ToolDispatches,
            ),
            (
                C::BudgetEnd(Some(BudgetReason::ModelAttempts)),
                N::ModelAttempts,
            ),
            (
                C::BudgetEnd(Some(BudgetReason::ContextPreparations)),
                N::ContextPreparations,
            ),
            (
                C::BudgetEnd(Some(BudgetReason::ContextOverflow)),
                N::ContextOverflow,
            ),
            (C::BudgetEnd(None), N::UnspecifiedBudget),
            (C::RunFailed("reason".into()), N::RunFailed("reason".into())),
            (C::StorageFailure, N::StorageFailure),
            (C::UnknownToolOutcome, N::UnknownToolOutcome),
            (
                C::NotStarted(SuccessorBlock::NoPendingMessage),
                N::NoPendingMessage,
            ),
            (
                C::NotStarted(SuccessorBlock::UnresolvedTools),
                N::UnresolvedTools,
            ),
            (C::NotStarted(SuccessorBlock::Budget), N::StartBudget),
            (C::DroppedEarly, N::DroppedEarly),
        ] {
            assert_eq!(NativeRunEnd::from(status), expected);
        }
    }

    #[test]
    fn recovery_events_retain_call_order_and_only_the_public_reason() {
        let report = OpenReport {
            pending_child_result_count: 0,
            unknown: ["second", "first"]
                .map(|id| UnknownTool {
                    id: Id(id.into()),
                    name: "same".into(),
                    reason: "internal detail".into(),
                })
                .into(),
        };
        let events: Vec<_> = report
            .into_recovery_events()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect();
        assert_eq!(
            events,
            ["second", "first"].map(|id| serde_json::json!({
                "type":"tool_recovery_required", "toolCallId":id, "toolName":"same",
                "reason":"the previous run has no confirmed result for this call."
            }))
        );
    }
}
