//! Drive a child on its own Sawyer composition and project live activity into
//! its manager record. The lane owns the transcript used by later resumes.

use std::time::{SystemTime, UNIX_EPOCH};

use futures::StreamExt;

use sawyer_agent::{
    composition::{Completion, StartOutcome},
    native_admission::{start_native, HeldAction, RunControl},
    native_configuration::{self, NativeControllerInputs, NativeModelSettings, NativeRunSettings},
    native_session::OpenedSession,
    AgentEvent, SessionIds, ToolExecutionMode,
};
use sawyer_ai::{
    AbortSignal, AssistantContent, AssistantMessageEvent, Message, Model, StopReason,
    ThinkingLevel, UserContent, UserMessage,
};
use sawyer_tools::native_tool::SelectedTool;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::error::SubagentError;
use crate::record::{SubagentRecord, SubagentStatus};

/// Receives live mutations and progress updates for one child record.
///
/// Implementations must release any lock before invoking external callbacks.
pub trait RecordSink: Send {
    /// Return the id of the child record.
    fn record_id(&self) -> &str;

    /// Mutate the child record in place.
    ///
    /// If `notify` is true, emit a progress snapshot after the update finishes.
    fn update(&mut self, notify: bool, f: impl FnOnce(&mut SubagentRecord));
}

impl RecordSink for SubagentRecord {
    fn record_id(&self) -> &str {
        &self.id
    }

    fn update(&mut self, _notify: bool, f: impl FnOnce(&mut SubagentRecord)) {
        f(self);
    }
}

/// Steering message injected when a sub-agent reaches its soft turn limit.
const WRAP_UP: &str = include_str!("../prompts/wrap-up.md");

/// Error message used when a run stops at the output-token cap with no answer.
const TRUNCATED_EMPTY: &str = sawyer_agent::TRUNCATED_EMPTY;

/// Everything needed to run one sub-agent. Assembled by the manager.
pub struct RunSpec {
    pub system_prompt: String,
    pub tools: Vec<SelectedTool>,
    pub model: Model,
    pub reasoning: Option<ThinkingLevel>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u64>,
    /// Soft turn limit (`None` = unlimited). The hard cap is `soft + grace`.
    pub soft_max_turns: Option<usize>,
    pub grace_turns: usize,
    /// The task prompt.
    pub prompt: String,
    /// Parent-linked abort signal (cascades a top-level Esc to the child).
    pub parent_signal: Option<AbortSignal>,
    pub signal: AbortSignal,
    /// Commands sent by the manager before and during this child run.
    pub steering: UnboundedReceiver<UserMessage>,
    /// Parent run session id sent on every child request as
    /// `x-sawyer-parent-session-id`. `None` when the parent has no session.
    pub parent_session_id: Option<String>,
}

pub(crate) fn child_limits(
    soft: Option<usize>,
    grace: usize,
) -> Result<NativeRunSettings, SubagentError> {
    let hard = soft.map_or(usize::MAX, |turns| turns.saturating_add(grace));
    NativeRunSettings::new(
        hard as u64,
        sawyer_agent::config::DEFAULT_MAX_RETRIES as u32,
    )
    .map_err(|err| SubagentError::Runner(err.to_string()))
}

/// Publish the terminal record only after the child's stream releases its owner.
pub async fn run_subagent<S: RecordSink>(spec: RunSpec, sink: &mut S, session: &OpenedSession) {
    if let Err(error) = drive(spec, sink, session).await {
        let message = error.to_string();
        sink.update(true, |r| {
            if r.status != SubagentStatus::Stopped {
                r.status = SubagentStatus::Error;
            }
            r.error = Some(message);
            r.completed_at = Some(now_ms());
            r.activity.active_tools.clear();
        });
    }
}

async fn drive<S: RecordSink>(
    spec: RunSpec,
    sink: &mut S,
    session: &OpenedSession,
) -> Result<(), SubagentError> {
    let RunSpec {
        system_prompt,
        tools,
        model,
        reasoning,
        temperature,
        max_tokens,
        soft_max_turns,
        grace_turns: _,
        prompt,
        signal,
        parent_signal,
        mut steering,
        parent_session_id,
    } = spec;

    sink.update(false, |r| {
        // A pre-set Stopped (the manager aborted this child before — or just as —
        // it started) must survive; don't reset it to Running.
        if r.status != SubagentStatus::Stopped {
            r.status = SubagentStatus::Running;
        }
    });

    let child_id = sink.record_id().to_string();
    let provider = sawyer_ai::get_api_provider(&model.api).ok_or_else(|| {
        SubagentError::Runner(sawyer_ai::Error::NoProvider(model.api.clone()).to_string())
    })?;
    let (clock, delay) = native_configuration::production_timing();
    // The list of a child has the label of the full tools, so the serial of
    // a stored child session continues.
    let tools = session
        .composition
        .fixed_tools(
            sawyer_agent::native_authorization::configuration(),
            native_configuration::BUILD_LIST,
            tools
                .into_iter()
                .map(|tool| {
                    let (bound, mode) = tool.bind(ToolExecutionMode::Parallel);
                    sawyer_agent::ToolRegistration::from((bound, mode))
                })
                .collect(),
        )
        .map_err(|error| SubagentError::Runner(error.to_string()))?;
    let config = native_configuration::configuration(
        NativeControllerInputs {
            provider,
            model: NativeModelSettings {
                model,
                reasoning,
                temperature,
                max_tokens,
                session: SessionIds {
                    session_id: Some(child_id.clone()),
                    parent_session_id,
                },
                subagent_tag: Some(child_id),
            },
            system: system_prompt.into(),
            tools,
            tool_mode: ToolExecutionMode::Parallel,
            job_timeout: None,
            jobs: None,
            compaction: None,
            skills: None,
        },
        clock,
        delay,
    );
    let prompt = UserMessage {
        content: UserContent::Text(prompt),
        timestamp: now_ms(),
    };
    let outcome = start_native(&session.composition, prompt, HeldAction::Refuse, config)
        .map_err(|e| SubagentError::Runner(e.to_string()))?;
    let StartOutcome::Started {
        mut stream,
        completion,
        ..
    } = outcome
    else {
        return Err(SubagentError::Runner(
            "child prompt was saved but its run could not start".into(),
        ));
    };
    let stop = async {
        if let Some(parent) = parent_signal {
            tokio::select! { _ = signal.wait() => {}, _ = parent.wait() => {} }
        } else {
            signal.wait().await;
        }
    };
    futures::pin_mut!(stop);
    let mut cancelled = false;
    let mut steering_open = true;
    // The first model call sees the launch prompt. A steer accepted while the
    // child waited for a slot belongs at the first subsequent turn boundary.
    let mut first_answer_started = false;
    let mut turns = 0usize;
    let mut soft_steered = false;
    let mut hit_max_turns = false;
    let mut error: Option<String> = None;
    let mut last_stop: Option<StopReason> = None;
    let mut final_messages: Vec<Message> = Vec::new();
    // Whether the next text delta starts a new assistant message. The shown
    // text of the last message stays until the new one has text.
    let mut new_message = true;

    loop {
        let event = tokio::select! {
            biased;
            _ = &mut stop, if !cancelled => {
                stream
                    .submit_control(RunControl::Abort)
                    .map_err(|e| SubagentError::Runner(e.to_string()))?;
                sink.update(false, |r| r.status = SubagentStatus::Stopped);
                cancelled = true;
                continue;
            }
            steer = steering.recv(), if steering_open && first_answer_started => {
                if let Some(message) = steer {
                    stream
                        .submit_control(RunControl::Steer(message))
                        .map_err(|e| SubagentError::Runner(e.to_string()))?;
                } else { steering_open = false; }
                continue;
            }
            event = stream.next() => match event {Some(event) => event,None => break}
        };
        match event {
            AgentEvent::MessageStart { message } => {
                if matches!(message, Message::Assistant(_)) {
                    new_message = true;
                    first_answer_started = true;
                    if !soft_steered && soft_max_turns.is_some_and(|soft| turns + 1 >= soft) {
                        stream
                            .submit_control(RunControl::WrapUp(UserMessage {
                                content: UserContent::Text(WRAP_UP.to_string()),
                                timestamp: now_ms(),
                            }))
                            .map_err(|e| SubagentError::Runner(e.to_string()))?;
                        soft_steered = true;
                    }
                }
            }
            AgentEvent::MessageUpdate {
                assistant_message_event,
                ..
            } => {
                if let AssistantMessageEvent::TextDelta { delta, .. } =
                    assistant_message_event.as_ref()
                {
                    // Append in place. A copy of all the text so far per
                    // delta costs the square of the response length.
                    let replace = std::mem::take(&mut new_message);
                    sink.update(false, |r| {
                        if replace {
                            r.activity.response_text.clear();
                        }
                        r.activity.response_text.push_str(delta);
                    });
                }
            }
            AgentEvent::ToolExecutionStart { tool_name, .. } => {
                sink.update(true, |r| r.activity.active_tools.push(tool_name.clone()));
            }
            AgentEvent::ToolExecutionEnd { tool_name, .. } => {
                sink.update(true, |r| {
                    if let Some(pos) = r.activity.active_tools.iter().position(|t| *t == tool_name)
                    {
                        r.activity.active_tools.remove(pos);
                    }
                    r.activity.tool_uses += 1;
                });
            }
            AgentEvent::MessageEnd { message } => {
                if let Message::Assistant(a) = &message {
                    let (i, o, w) = (a.usage.input, a.usage.output, a.usage.cache_write);
                    sink.update(true, |r| r.activity.usage.add(i, o, w));
                    if a.stop_reason == StopReason::Error {
                        error = a
                            .error_message
                            .clone()
                            .or_else(|| Some("error".to_string()));
                    }
                    // Remember whether the *latest* assistant turn was cut off at
                    // the output-token cap. Only the last one matters: an earlier
                    // truncated turn that still carried a tool call is recovered by
                    // the turns that follow it. The loop also announces each
                    // truncated turn as `AgentEvent::Truncated` for the UI; this
                    // reads the same `stop_reason`, but keeps the last-turn-only
                    // rule the record needs.
                    last_stop = Some(a.stop_reason);
                } else {
                    sink.update(true, |_| {});
                }
            }
            AgentEvent::TurnEnd { .. } => {
                turns += 1;
                sink.update(true, |r| r.activity.turn_count = turns);
            }
            AgentEvent::RunError { error: reason } => error = Some(reason),
            AgentEvent::MaxTurns { .. } => hit_max_turns = true,
            AgentEvent::AgentEnd { messages } => final_messages = messages,
            AgentEvent::AgentStart
            | AgentEvent::TurnStart
            | AgentEvent::RunBlocked { .. }
            | AgentEvent::ToolRecoveryRequired { .. }
            | AgentEvent::ToolExecutionUpdate { .. }
            | AgentEvent::ToolExecutionSkipped { .. }
            | AgentEvent::CompactionStart { .. }
            | AgentEvent::Compaction { .. }
            | AgentEvent::CompactionFailed { .. }
            | AgentEvent::Retry { .. }
            | AgentEvent::Truncated { .. } => {}
            _ => {}
        }
    }

    match completion.read() {
        Completion::CompletedStored | Completion::CompletedVolatile => {}
        Completion::BudgetEnd(_) => hit_max_turns = true,
        Completion::RunFailed(reason) => {
            error.get_or_insert(reason);
        }
        other => {
            error.get_or_insert_with(|| format!("child run ended: {other:?}"));
        }
    }
    let result_text = last_assistant_text(&final_messages);

    // A run whose last turn hit the output-token cap did NOT finish its answer.
    // Left alone it reads as a clean completion: the loop sees a turn with no
    // tool calls and ends, `result` is empty, and the parent is handed a bare
    // "No output." — indistinguishable from an agent that legitimately had
    // nothing to say. The parent then re-launches the same work, which is how a
    // truncated sub-agent turns into a spin. Surface it instead: with no text at
    // all it is a failure; with partial text the answer is kept but flagged.
    let truncated = last_stop == Some(StopReason::Length);
    if truncated && result_text.trim().is_empty() && error.is_none() {
        error = Some(TRUNCATED_EMPTY.trim().to_string());
    }

    let status = if error.is_some() {
        SubagentStatus::Error
    } else if hit_max_turns {
        SubagentStatus::Aborted
    } else if soft_steered {
        SubagentStatus::Steered
    } else {
        SubagentStatus::Completed
    };

    sink.update(true, |r| {
        // A user or parent stop wins over the natural terminal status.
        if r.status != SubagentStatus::Stopped {
            r.status = status;
        }
        r.result = (!result_text.trim().is_empty()).then(|| result_text.clone());
        r.error = error.clone();
        r.truncated = truncated;
        r.completed_at = Some(now_ms());
        r.activity.active_tools.clear();
    });

    Ok(())
}

/// The last non-empty assistant text in the run's messages (the agent's answer).
fn last_assistant_text(messages: &[Message]) -> String {
    for message in messages.iter().rev() {
        if let Message::Assistant(a) = message {
            let text: String = a
                .content
                .iter()
                .filter_map(|c| match c {
                    AssistantContent::Text(t) => Some(t.text.as_str()),
                    _ => None,
                })
                .collect();
            if !text.trim().is_empty() {
                return text;
            }
        }
    }
    String::new()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use futures::executor::block_on;
    use sawyer_agent::AgentToolResult;
    use sawyer_ai::providers::faux::{
        faux_assistant_message, faux_text, faux_tool_call, register_faux_provider,
        FauxResponseStep, RegisterFauxProviderOptions,
    };
    use sawyer_tools::{ToolError, ToolProgressSender};
    use serde_json::{json, Value};
    use std::sync::Arc;

    /// Trivial always-OK tool the faux assistant can call to force more turns.
    struct PingTool;

    #[async_trait]
    impl sawyer_tools::AgentTool for PingTool {
        fn name(&self) -> &str {
            "ping"
        }
        fn description(&self) -> &str {
            "ping"
        }
        fn parameters(&self) -> Value {
            json!({ "type": "object", "properties": {}, "additionalProperties": false })
        }
        async fn execute(
            &self,
            _id: &str,
            _args: Value,
            _signal: Option<AbortSignal>,
            _on_update: Option<ToolProgressSender>,
        ) -> Result<AgentToolResult, ToolError> {
            Ok(AgentToolResult::text("pong"))
        }
    }

    fn new_record(max_turns: Option<usize>) -> SubagentRecord {
        use crate::record::AgentInvocation;
        SubagentRecord::new(
            "id1".into(),
            "general-purpose".into(),
            "Agent".into(),
            "test".into(),
            SubagentStatus::Queued,
            AgentInvocation {
                max_turns,
                ..Default::default()
            },
            0,
        )
    }

    async fn test_run(spec: RunSpec, record: &mut SubagentRecord) {
        let limits = child_limits(spec.soft_max_turns, spec.grace_turns).unwrap();
        let session = sawyer_agent::native_session::create_child(
            None,
            std::path::Path::new("."),
            "id1",
            None,
            None,
            None,
            &limits,
        )
        .await
        .unwrap();
        run_subagent(spec, record, &session).await;
    }

    fn spec(model: Model, prompt: &str, soft: Option<usize>, grace: usize) -> RunSpec {
        RunSpec {
            system_prompt: "you are a sub-agent".into(),
            tools: vec![SelectedTool::Native(Arc::new(PingTool))],
            model,
            reasoning: None,
            temperature: None,
            max_tokens: None,
            soft_max_turns: soft,
            grace_turns: grace,
            prompt: prompt.into(),
            signal: AbortSignal::new(),
            parent_signal: None,
            steering: tokio::sync::mpsc::unbounded_channel().1,
            parent_session_id: None,
        }
    }

    fn ping(id: &str) -> FauxResponseStep {
        faux_assistant_message(
            vec![faux_tool_call("ping", json!({}), id)],
            StopReason::ToolUse,
        )
        .into()
    }
    fn done(text: &str) -> FauxResponseStep {
        faux_assistant_message(vec![faux_text(text)], StopReason::Stop).into()
    }
    /// A turn cut off at the output-token cap. `content` empty models the case
    /// that broke: the whole budget went to hidden reasoning, so the provider
    /// returned `finish_reason: length` with nothing to show for it.
    fn truncated(text: Option<&str>) -> FauxResponseStep {
        let content = text.map(faux_text).into_iter().collect();
        faux_assistant_message(content, StopReason::Length).into()
    }

    #[test]
    fn runs_to_completion_and_captures_result() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        handle.set_responses(vec![done("the answer")]);
        let mut rec = new_record(None);
        block_on(test_run(
            spec(handle.get_model().clone(), "go", None, 5),
            &mut rec,
        ));
        assert_eq!(rec.status, SubagentStatus::Completed);
        assert_eq!(rec.result.as_deref(), Some("the answer"));
        handle.unregister();
    }

    /// The regression this file exists to prevent. A run whose last turn is cut
    /// off at the output-token cap with NOTHING to show must not read as a clean
    /// completion — that is what handed the parent a bare "No output." and made
    /// it re-launch the same work.
    #[test]
    fn truncated_with_no_text_is_an_error_not_a_silent_completion() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        handle.set_responses(vec![truncated(None)]);
        let mut rec = new_record(None);
        block_on(test_run(
            spec(handle.get_model().clone(), "go", None, 5),
            &mut rec,
        ));
        assert_eq!(rec.status, SubagentStatus::Error);
        assert!(rec.truncated);
        assert!(rec.result.is_none());
        let error = rec.error.as_deref().expect("truncation must be reported");
        assert!(
            error.contains("output-token limit"),
            "error should name the cause: {error}"
        );
        handle.unregister();
    }

    /// Partial output is still worth returning — but it must be flagged, not
    /// passed off as a finished answer.
    #[test]
    fn truncated_with_partial_text_keeps_the_text_and_flags_it() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        handle.set_responses(vec![truncated(Some("half an ans"))]);
        let mut rec = new_record(None);
        block_on(test_run(
            spec(handle.get_model().clone(), "go", None, 5),
            &mut rec,
        ));
        assert_eq!(rec.status, SubagentStatus::Completed);
        assert!(rec.truncated);
        assert_eq!(rec.result.as_deref(), Some("half an ans"));
        assert!(rec.error.is_none());
        handle.unregister();
    }

    /// An early truncated turn that still carried a tool call is recovered by the
    /// turns after it, so the finished run is not marked truncated.
    #[test]
    fn truncation_is_judged_on_the_last_turn_only() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        handle.set_responses(vec![ping("t1"), done("the answer")]);
        let mut rec = new_record(None);
        block_on(test_run(
            spec(handle.get_model().clone(), "go", None, 5),
            &mut rec,
        ));
        assert_eq!(rec.status, SubagentStatus::Completed);
        assert!(!rec.truncated);
        assert_eq!(rec.result.as_deref(), Some("the answer"));
        handle.unregister();
    }

    #[test]
    fn counts_tool_uses_and_turns() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        handle.set_responses(vec![ping("t1"), done("done")]);
        let mut rec = new_record(None);
        block_on(test_run(
            spec(handle.get_model().clone(), "go", None, 5),
            &mut rec,
        ));
        assert_eq!(rec.status, SubagentStatus::Completed);
        assert_eq!(rec.activity.tool_uses, 1);
        assert_eq!(rec.activity.turn_count, 2);
        handle.unregister();
    }

    #[test]
    fn soft_limit_then_wrap_up_marks_steered() {
        // soft=2, grace=3 (hard cap 5). Two tool turns hit the soft limit; the
        // wrap-up steer lands and the 3rd response stops → Steered (not Aborted).
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        let check = |expected: usize, tool: Option<&'static str>| {
            FauxResponseStep::Factory(Box::new(move |_, context| {
                let wrap = context.messages.iter().filter(|m| matches!(m,Message::User(m) if matches!(&m.content,UserContent::Text(t) if t==WRAP_UP))).count();
                assert_eq!(wrap, expected, "wrap-up in the child provider request");
                if let Some(id) = tool {
                    faux_assistant_message(
                        vec![faux_tool_call("ping", json!({}), id)],
                        StopReason::ToolUse,
                    )
                } else {
                    faux_assistant_message(vec![faux_text("wrapped up")], StopReason::Stop)
                }
            }))
        };
        handle.set_responses(vec![
            check(0, Some("t1")),
            check(0, Some("t2")),
            check(1, None),
        ]);
        let mut rec = new_record(Some(2));
        block_on(test_run(
            spec(handle.get_model().clone(), "go", Some(2), 3),
            &mut rec,
        ));
        assert_eq!(rec.status, SubagentStatus::Steered);
        assert_eq!(rec.result.as_deref(), Some("wrapped up"));
        handle.unregister();
    }

    #[test]
    fn clean_answer_at_soft_limit_gets_the_wrap_up_in_the_following_request() {
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        handle.set_responses(vec![done("first answer"),FauxResponseStep::Factory(Box::new(|_,ctx|{
            assert!(ctx.messages.iter().any(|m|matches!(m,Message::User(m) if matches!(&m.content,UserContent::Text(t) if t==WRAP_UP))));
            faux_assistant_message(vec![faux_text("final answer")],StopReason::Stop)
        }))]);
        let mut rec = new_record(Some(1));
        block_on(test_run(
            spec(handle.get_model().clone(), "task", Some(1), 2),
            &mut rec,
        ));
        assert_eq!(handle.call_count(), 2);
        assert_eq!(rec.result.as_deref(), Some("final answer"));
        handle.unregister();
    }

    #[test]
    fn exceeding_grace_window_marks_aborted() {
        // soft=1, grace=1 (hard cap 2). The model keeps calling the tool past the
        // grace window → the loop's MaxTurns fires → Aborted.
        let handle = register_faux_provider(RegisterFauxProviderOptions::default());
        handle.set_responses(vec![ping("t1"), ping("t2"), ping("t3"), ping("t4")]);
        let mut rec = new_record(Some(1));
        block_on(test_run(
            spec(handle.get_model().clone(), "go", Some(1), 1),
            &mut rec,
        ));
        assert_eq!(rec.status, SubagentStatus::Aborted);
        handle.unregister();
    }
}
