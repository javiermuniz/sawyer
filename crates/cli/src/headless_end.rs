//! End-of-run output decisions. The published status is read after EOF.
use sawyer_agent::{native_completion::NativeRunEnd, AgentEvent};
use sawyer_ai::{Message, StopReason};
use std::borrow::Cow;

pub(super) const SAVED_BUT_NOT_STARTED: &str =
    "the prompt was saved, but the run could not start. Reopen the session to continue.";
pub(super) const SAVE_FAILURE: &str =
    "the session could not be saved. Reopen it before continuing.";

#[derive(Debug, PartialEq)]
pub(super) enum End {
    Success,
    TurnLimit,
    Failure(Option<Cow<'static, str>>),
    MissingPrompt,
    Refused(&'static str),
}

#[derive(Default)]
pub(super) struct Reported {
    run_error: bool,
    last_message_error: bool,
    final_assistant: bool,
}

fn assistant_error(message: &Message) -> bool {
    matches!(message, Message::Assistant(a)
        if matches!(a.stop_reason, StopReason::Error | StopReason::Aborted)
            && a.error_message.as_deref().is_some_and(|s| !s.is_empty()))
}

impl Reported {
    /// For MessageEnd, written means its assistant error text was displayed
    /// (print) or the whole event was serialized and written (JSON).
    pub(super) fn observe(&mut self, event: &AgentEvent, written: bool) {
        match event {
            AgentEvent::RunError { .. } => self.run_error |= written,
            AgentEvent::MessageEnd { message } => {
                self.last_message_error = written && assistant_error(message);
            }
            AgentEvent::AgentEnd { messages } => {
                self.final_assistant =
                    self.last_message_error && messages.last().is_some_and(assistant_error);
            }
            _ => {}
        }
    }

    pub(super) fn finish(&self, status: NativeRunEnd, receipt_saved: bool) -> End {
        use NativeRunEnd as N;
        let reason = match status {
            N::CompletedStored | N::CompletedVolatile => return End::Success,
            N::ModelRounds => return End::TurnLimit,
            N::RunFailed(error) => {
                return End::Failure((!self.run_error && !self.final_assistant).then(|| error.into()));
            }
            N::NoPendingMessage | N::UnresolvedTools | N::StartBudget if receipt_saved => {
                return End::Failure(Some(SAVED_BUT_NOT_STARTED.into()));
            }
            N::NoPendingMessage | N::UnresolvedTools => return End::MissingPrompt,
            N::StartBudget => return End::Refused("the session cannot start another run with its current budget"),
            N::NotFinished => "the run ended before its final status was available",
            N::ToolDispatches => "the tool call limit was reached",
            N::ModelAttempts => "the model attempt limit was reached",
            N::ContextPreparations => "the context preparation limit was reached",
            N::ContextOverflow => "the conversation still exceeds the model's context window",
            N::UnspecifiedBudget => "the run stopped at a budget limit",
            N::StorageFailure => SAVE_FAILURE,
            N::UnknownToolOutcome => "the run stopped because a tool result is unknown. Resume with a new prompt to continue.",
            N::DroppedEarly => "the run stopped before it finished",
        };
        End::Failure(Some(reason.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn assistant(reason: &str, error: Option<&str>) -> Message {
        let mut value = json!({"role":"assistant","content":[],"api":"test","provider":"test","model":"test","timestamp":1,
            "stopReason":reason,"usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"totalTokens":0,
            "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}}});
        if let Some(e) = error {
            value["errorMessage"] = Value::from(e);
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn failure_suppression_requires_the_final_assistant_and_its_rendered_error() {
        let failed = || NativeRunEnd::RunFailed("final failure".into());
        for (stop, error, written, suppress) in [
            ("error", Some("shown"), true, true),
            ("aborted", Some("shown"), true, true),
            ("error", Some("unwritten"), false, false),
            ("error", None, true, false),
            ("error", Some(""), true, false),
            ("stop", Some("unused"), true, false),
        ] {
            let mut reported = Reported::default();
            reported.observe(
                &AgentEvent::MessageEnd {
                    message: assistant("error", Some("earlier retry")),
                },
                true,
            );
            let last = assistant(stop, error);
            reported.observe(
                &AgentEvent::MessageEnd {
                    message: last.clone(),
                },
                written,
            );
            reported.observe(
                &AgentEvent::AgentEnd {
                    messages: vec![last],
                },
                true,
            );
            let expected = End::Failure((!suppress).then_some("final failure".into()));
            assert_eq!(reported.finish(failed(), true), expected);
            assert_eq!(
                reported.finish(NativeRunEnd::CompletedStored, true),
                End::Success
            );
        }
    }

    #[test]
    fn two_run_errors_suppress_only_a_run_failure() {
        let mut reported = Reported::default();
        let event = AgentEvent::RunError {
            error: "stream reason".into(),
        };
        reported.observe(&event, false);
        assert_eq!(
            reported.finish(NativeRunEnd::RunFailed("terminal".into()), true),
            End::Failure(Some("terminal".into()))
        );
        reported.observe(&event, true);
        reported.observe(&event, true);
        assert_eq!(
            reported.finish(NativeRunEnd::RunFailed("terminal".into()), true),
            End::Failure(None)
        );
        assert_eq!(
            reported.finish(NativeRunEnd::StorageFailure, true),
            End::Failure(Some(SAVE_FAILURE.into()))
        );
        assert_eq!(reported.finish(NativeRunEnd::UnknownToolOutcome, true),End::Failure(Some("the run stopped because a tool result is unknown. Resume with a new prompt to continue.".into())));
    }

    #[test]
    fn completion_mapping_keeps_each_budget_and_refusal() {
        use NativeRunEnd as N;
        let reported = Reported::default();
        for (status, expected) in [
            (
                N::NotFinished,
                "the run ended before its final status was available",
            ),
            (N::ToolDispatches, "the tool call limit was reached"),
            (N::ModelAttempts, "the model attempt limit was reached"),
            (
                N::ContextPreparations,
                "the context preparation limit was reached",
            ),
            (
                N::ContextOverflow,
                "the conversation still exceeds the model's context window",
            ),
            (N::UnspecifiedBudget, "the run stopped at a budget limit"),
            (N::DroppedEarly, "the run stopped before it finished"),
        ] {
            assert_eq!(
                reported.finish(status, true),
                End::Failure(Some(expected.into()))
            );
        }
        for blocked in [N::NoPendingMessage, N::UnresolvedTools, N::StartBudget] {
            assert_eq!(
                reported.finish(blocked, true),
                End::Failure(Some(SAVED_BUT_NOT_STARTED.into()))
            );
        }
        assert_eq!(reported.finish(N::ModelRounds, true), End::TurnLimit);
        assert_eq!(reported.finish(N::CompletedVolatile, true), End::Success);
        assert_eq!(
            reported.finish(N::NoPendingMessage, false),
            End::MissingPrompt
        );
        assert_eq!(
            reported.finish(N::UnresolvedTools, false),
            End::MissingPrompt
        );
        assert_eq!(
            reported.finish(N::StartBudget, false),
            End::Refused("the session cannot start another run with its current budget")
        );
    }
}
