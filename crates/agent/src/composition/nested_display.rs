//! The nested calls of a run, for display.
//!
//! A tool can make a nested call, for example each tool call of an `exec`
//! script. The controller gives no event for a nested call. A feed reads the
//! states of the nested calls from the kernel, and the run gives one event
//! for each new state.
//!
//! Model: `specs/agent-runtime/code_mode_display.qnt`.
use super::*;
use sawyer_runtime::checkpoint::{NestedRecord, NestedState, ToolRecord};
use sawyer_runtime_interfaces::{ClosedCall, ClosedEnd};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeSet, VecDeque};

/// The text for a person about a call with an unknown result: a call of the
/// model, or a nested call. The call started, and the run has no result for
/// it. Each mode of Sawyer shows this text, so a person does not take such a
/// call for a call that did not run.
pub const UNKNOWN_RESULT: &str = "The result of this call is not known. \
    The call possibly had an effect. Check the state before you repeat it.";

/// The state of a nested call for a reader.
///
/// The states of one call only rise: `Pending`, then `Waiting`, then
/// `Running`, then one final state. A call can skip a state. A call that
/// returns to its authorization keeps its state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NestedStatus {
    /// The run has the call. The tool did not start.
    Pending,
    /// The kernel has a waiting answer of the host for the call. No policy
    /// of Sawyer gives that answer: the policy of ACP mode holds its answer
    /// while the client decides, and the call then stays `Pending`.
    Waiting,
    Running,
    /// The tool ran and gave a result.
    Completed,
    /// The tool ran and gave an error.
    Failed,
    /// The tool did not run. See [`NestedToolCall::cause`].
    Skipped,
    /// The tool started, and its result is not known.
    Unknown,
}

impl NestedStatus {
    /// The place of the state in the order of the states. The rank of the
    /// states of one call only rises. Each final state has the same rank.
    pub fn rank(self) -> u8 {
        match self {
            Self::Pending => 1,
            Self::Waiting => 2,
            Self::Running => 3,
            _ => 4,
        }
    }

    /// The call has no later state.
    pub fn is_final(self) -> bool {
        self.rank() == 4
    }

    /// The state in plain text.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Waiting => "waiting for approval",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Unknown => "result unknown",
        }
    }

    fn of_end(end: NestedEnd) -> (Self, Option<SkipCauseCode>) {
        match end {
            NestedEnd::Completed { error: false } => (Self::Completed, None),
            NestedEnd::Completed { error: true } => (Self::Failed, None),
            NestedEnd::NotRun(_) => (Self::Skipped, None),
            NestedEnd::Skipped(cause) => (Self::Skipped, Some(cause)),
            NestedEnd::Unknown => (Self::Unknown, None),
        }
    }

    fn of_record(record: &NestedRecord) -> (Self, Option<SkipCauseCode>) {
        // The runtime has the rule for the states with an end.
        if let Some(end) = record.end() {
            return Self::of_end(end);
        }
        let live = match &record.state {
            NestedState::WaitingApproval => Self::Waiting,
            NestedState::Running(_) => Self::Running,
            _ => Self::Pending,
        };
        (live, None)
    }
}

/// The maximum number of characters of the arguments of one call in a
/// report: see [`NestedToolCall::report`]. The arguments of a call can hold
/// the full text of a file.
const REPORT_ARGS_CHARS: usize = 200;

/// One state of one nested call.
///
/// The JSON form is an event with the type `nested_tool_call`. The print
/// mode with JSON output and the ACP host event use it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename = "nested_tool_call", rename_all = "camelCase")]
pub struct NestedToolCall {
    /// The call that made this call.
    pub parent_tool_call_id: String,
    /// `<parent id>.<number>`. The numbers start at 1.
    pub tool_call_id: String,
    pub tool_name: String,
    /// The original arguments. `Null` when they do not parse.
    pub args: Value,
    pub status: NestedStatus,
    /// The reason of a call with the state `Skipped`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<SkipCauseCode>,
}

impl NestedToolCall {
    fn new(parent: &Id, call: &Call, state: (NestedStatus, Option<SkipCauseCode>)) -> Self {
        Self {
            parent_tool_call_id: parent.0.clone(),
            tool_call_id: call.id.0.clone(),
            tool_name: call.name.clone(),
            args: arguments(call),
            status: state.0,
            cause: state.1,
        }
    }

    /// The nested calls that the result message of call `parent` keeps.
    pub(crate) fn stored(parent: &str, message: &Message) -> Result<Vec<Self>, String> {
        let parent = Id(parent.to_owned());
        Ok(nested_calls(message)
            .map_err(|error| error.to_string())?
            .iter()
            .map(|kept| Self::new(&parent, &kept.call, NestedStatus::of_end(kept.end)))
            .collect())
    }

    /// One call of the list that a tool gets from the run while the tool
    /// runs: see `NestedCalls::close` of the runtime. `parent` is the id of
    /// the call of that tool.
    pub fn closed(parent: &str, call: ClosedCall) -> Self {
        let end = match call.end {
            ClosedEnd::Completed { error } => NestedEnd::Completed { error },
            ClosedEnd::NotRun { code } => NestedEnd::NotRun(
                serde_json::from_value(Value::String(code))
                    .unwrap_or(sawyer_runtime::protocol::NotRunCode::Mismatch),
            ),
            // The code is the text of a skip cause code of the runtime.
            ClosedEnd::Skipped { code } => NestedEnd::Skipped(
                serde_json::from_value(Value::String(code)).unwrap_or(SkipCauseCode::Legacy),
            ),
            ClosedEnd::Unknown => NestedEnd::Unknown,
        };
        let (status, cause) = NestedStatus::of_end(end);
        Self {
            parent_tool_call_id: parent.to_owned(),
            tool_call_id: call.id,
            tool_name: call.name,
            args: call.arguments,
            status,
            cause,
        }
    }

    /// The report of the nested calls of one call, for the model: one line
    /// for each call, in the order of `calls`. A line has the number of the
    /// call, its tool, its arguments, and its state.
    ///
    /// Example: `2. read {"path":"a.txt"}: skipped (policy_denied)`.
    pub fn report(calls: &[Self]) -> String {
        let lines: Vec<String> = calls.iter().map(Self::report_line).collect();
        lines.join("\n")
    }

    /// The number of the call in a report. The id of a nested call is
    /// `<parent id>.<number>`.
    pub fn number(&self) -> &str {
        self.tool_call_id
            .strip_prefix(self.parent_tool_call_id.as_str())
            .and_then(|rest| rest.strip_prefix('.'))
            .unwrap_or(&self.tool_call_id)
    }

    fn report_line(&self) -> String {
        let number = self.number();
        let mut args = self.args.to_string();
        if let Some((end, _)) = args.char_indices().nth(REPORT_ARGS_CHARS) {
            args.truncate(end);
            args.push_str("...");
        }
        format!("{number}. {} {args}: {}", self.tool_name, self.state_text())
    }

    /// The state in plain text, with the reason of a call that did not run.
    pub fn state_text(&self) -> String {
        match self
            .cause
            .and_then(|cause| serde_json::to_value(cause).ok())
        {
            Some(Value::String(cause)) => format!("{} ({cause})", self.status.label()),
            _ => self.status.label().to_owned(),
        }
    }
}

fn arguments(call: &Call) -> Value {
    call.arguments
        .parsed()
        .map_or(Value::Null, |value| value.into_owned())
}

/// The record of the call that made the nested call of `record`.
fn parent_of<'a>(cp: &'a Checkpoint, record: &NestedRecord) -> Option<&'a ToolRecord> {
    cp.tools
        .iter()
        .find(|tool| tool.execution.as_ref() == Some(&record.parent))
}

/// One call in the kernel, for a test that compares the kernel with a model.
#[cfg(feature = "test-support")]
#[derive(Clone, Debug, PartialEq)]
pub struct KernelCall {
    pub id: String,
    /// The name that the kernel has for the state of the call.
    pub state: &'static str,
    /// For a nested call: the id of the call that made it.
    pub parent: Option<String>,
    /// The original arguments. `Null` when they do not parse.
    pub arguments: Value,
    /// The round of the record. 0 for a call in a result message.
    pub round: u64,
    /// The call did not start, because the tool list of the session
    /// withholds its tool.
    pub withheld: bool,
}

/// The calls of a session in the kernel, for a test that compares the
/// kernel with a model.
#[cfg(feature = "test-support")]
#[derive(Clone, Debug, PartialEq)]
pub struct KernelCalls {
    /// The run ended, and its owner released the session. At that release,
    /// the kernel removes the records of each closed round.
    pub ended: bool,
    /// The policy revision of the session. It names the tool list.
    pub policy_revision: String,
    /// The calls of the model, in the order of the records.
    pub tools: Vec<KernelCall>,
    /// The nested calls, in the order of the records.
    pub nested: Vec<KernelCall>,
    /// The result messages, in their order: the id of the call of each
    /// message, and the nested calls that the kernel listed in it. The
    /// state of a listed call is the name of the state with its end.
    pub results: Vec<(String, Vec<KernelCall>)>,
    /// The value of each result message, in their order, with the id of
    /// its call. The value of a call that did not run has the reason.
    pub values: Vec<(String, Value)>,
}

/// The name that the kernel has for the state of a call with this end: see
/// `NestedRecord::end` of the runtime.
#[cfg(feature = "test-support")]
fn end_name(end: NestedEnd) -> &'static str {
    match end {
        NestedEnd::Completed { .. } => "done",
        NestedEnd::NotRun(_) => "not_run",
        NestedEnd::Skipped(_) => "suppressed",
        NestedEnd::Unknown => "uncertain",
    }
}

#[cfg(feature = "test-support")]
impl Composition {
    /// The calls in the records of the kernel, and the calls in the result
    /// messages of the session.
    pub fn kernel_calls(&self) -> Result<KernelCalls, Error> {
        let cp = self.0.runtime.snapshot_shared()?;
        let tools = cp.tools.iter().map(|tool| KernelCall {
            id: tool.call.id.0.clone(),
            state: tool.state.name(),
            parent: None,
            arguments: arguments(&tool.call),
            round: tool.round,
            withheld: matches!(
                tool.state,
                ToolState::Suppressed(SuppressionCause::ToolWithheld(_))
            ),
        });
        let nested = cp.nested.iter().map(|record| KernelCall {
            id: record.call.id.0.clone(),
            state: record.state.name(),
            parent: parent_of(&cp, record).map(|tool| tool.call.id.0.clone()),
            arguments: arguments(&record.call),
            round: record.round,
            withheld: matches!(
                record.state,
                NestedState::Suppressed(SuppressionCause::ToolWithheld(_))
            ),
        });
        let mut results = Vec::new();
        let mut values = Vec::new();
        for message in cp.messages.records() {
            let result = message.content.iter().find_map(|content| match content {
                Content::ToolResult { call, value, .. } => Some((call.0.clone(), value.clone())),
                _ => None,
            });
            let Some((parent, value)) = result else {
                continue;
            };
            values.push((parent.clone(), value));
            let listed: Vec<KernelCall> = nested_calls(message)?
                .iter()
                .map(|kept| KernelCall {
                    id: kept.call.id.0.clone(),
                    state: end_name(kept.end),
                    parent: Some(parent.clone()),
                    arguments: arguments(&kept.call),
                    round: 0,
                    withheld: kept.end == NestedEnd::Skipped(SkipCauseCode::ToolWithheld),
                })
                .collect();
            results.push((parent, listed));
        }
        Ok(KernelCalls {
            ended: !cp.owner_active && matches!(cp.phase, Phase::Terminal(_)),
            policy_revision: cp.policy_revision.clone(),
            tools: tools.collect(),
            nested: nested.collect(),
            results,
            values,
        })
    }
}

/// One event of a run for display.
// Most events are events of the controller. A box would add an allocation
// for each of them.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum RunEvent {
    /// An event of the controller.
    Agent(AgentEvent),
    /// A new state of a nested call.
    Nested(NestedToolCall),
}

/// The id of the call that `event` starts, or for which it asks a recovery.
fn first_event_of(event: &AgentEvent) -> Option<&str> {
    match event {
        AgentEvent::ToolExecutionStart { tool_call_id, .. }
        | AgentEvent::ToolRecoveryRequired { tool_call_id, .. } => Some(tool_call_id.as_str()),
        _ => None,
    }
}

/// The id of the call that `event` ends. Each call of the model that the
/// run completes has one such event.
fn ended_call(event: &AgentEvent) -> Option<&str> {
    match event {
        AgentEvent::ToolExecutionEnd { tool_call_id, .. }
        | AgentEvent::ToolExecutionSkipped { tool_call_id, .. } => Some(tool_call_id.as_str()),
        _ => None,
    }
}

/// The place of the call of `parent` among the calls of the run with the
/// same id: the number of such calls in an earlier round. The model can use
/// one call id in more than one round of a run.
fn place(cp: &Checkpoint, parent: &ToolRecord) -> usize {
    let earlier = |tool: &&ToolRecord| tool.call.id == parent.call.id && tool.round < parent.round;
    cp.tools.iter().filter(earlier).count()
}

/// The feed of one run. It reads the kernel, and it orders the events of the
/// nested calls between the events of the controller:
/// - An event of a nested call comes after the first event of its parent
///   call. The feed holds it until then.
/// - The end of a call comes after each event of its nested calls.
///
/// An event of the controller has the id of its call, and an id can name one
/// call in each round. The feed counts the ends for each id, so it knows the
/// call that an event names: see [`place`].
#[derive(Default)]
pub(super) struct Feed {
    /// The kernel revision of the last read.
    revision: Option<u64>,
    /// The highest state of each nested call that the feed read.
    rank: BTreeMap<String, u8>,
    /// The calls with a first event and no end.
    opened: BTreeSet<String>,
    /// For each call id: the number of calls with an end.
    ends: BTreeMap<String, usize>,
    /// The calls with a start and no end.
    running: BTreeSet<String>,
    /// The events that wait for the first event of their parent call, each
    /// with the place of that call.
    held: Vec<(usize, NestedToolCall)>,
    /// The events that the run can give now.
    ready: VecDeque<NestedToolCall>,
    /// The end of a call. It waits for the events in `ready`.
    end: Option<AgentEvent>,
    /// The controller gave its last event.
    ended: bool,
    /// The number of records at the start of the list for which the feed
    /// gave the final state. A read starts after them. The kernel adds a
    /// record at the end of the list, and it removes records only when the
    /// run releases the session.
    settled: usize,
    /// The id of the last of those records.
    last_settled: Option<String>,
    /// The number of records that the reads visited.
    #[cfg(test)]
    visited: usize,
}

impl Feed {
    /// The run gave the first event of the call with this id and this
    /// place.
    fn has_first_event(&self, id: &str, place: usize) -> bool {
        let ended = self.ends.get(id).copied().unwrap_or(0);
        ended > place || (ended == place && self.opened.contains(id))
    }

    /// Make one event for each nested call with a higher state, in the
    /// order of the records.
    pub(super) fn read(&mut self, cp: &Checkpoint) {
        // The list is not the list of the last read: the kernel removed
        // records. Read each record again. `rank` prevents a second event.
        let last = self.settled.checked_sub(1).and_then(|at| cp.nested.get(at));
        if last.map(|record| &record.call.id.0) != self.last_settled.as_ref() {
            self.settled = 0;
        }
        let mut settles = true;
        for index in self.settled..cp.nested.len() {
            let Some(record) = cp.nested.get(index) else {
                break;
            };
            #[cfg(test)]
            {
                self.visited += 1;
            }
            let state = NestedStatus::of_record(record);
            let rank = state.0.rank();
            let id = &record.call.id.0;
            if self.rank.get(id).copied().unwrap_or(0) < rank {
                if let Some(parent) = parent_of(cp, record) {
                    self.rank.insert(id.clone(), rank);
                    let event = NestedToolCall::new(&parent.call.id, &record.call, state);
                    let place = place(cp, parent);
                    if self.has_first_event(&event.parent_tool_call_id, place) {
                        self.ready.push_back(event);
                    } else {
                        self.held.push((place, event));
                    }
                }
            }
            // A record with its final state in the feed gets no later event.
            settles = settles && state.0.is_final() && self.rank.get(id) == Some(&rank);
            if settles {
                self.settled = index + 1;
            }
        }
        let last = self.settled.checked_sub(1).and_then(|at| cp.nested.get(at));
        self.last_settled = last.map(|record| record.call.id.0.clone());
    }

    /// Take an event of the controller. Returns the event if the run can
    /// give it now.
    pub(super) fn take(&mut self, event: AgentEvent) -> Option<AgentEvent> {
        if let Some(id) = first_event_of(&event) {
            if self.opened.insert(id.to_owned()) {
                // The event names the call after each call with an end.
                let place = self.ends.get(id).copied().unwrap_or(0);
                let (released, held): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held)
                    .into_iter()
                    .partition(|(at, nested)| nested.parent_tool_call_id == id && *at <= place);
                self.held = held;
                self.ready
                    .extend(released.into_iter().map(|(_, nested)| nested));
            }
        }
        match &event {
            AgentEvent::ToolExecutionStart { tool_call_id, .. } => {
                self.running.insert(tool_call_id.clone());
            }
            AgentEvent::ToolExecutionEnd { tool_call_id, .. } => {
                self.running.remove(tool_call_id);
            }
            _ => {}
        }
        if let Some(id) = ended_call(&event) {
            self.opened.remove(id);
            *self.ends.entry(id.to_owned()).or_default() += 1;
            if !self.ready.is_empty() {
                self.end = Some(event);
                return None;
            }
        }
        Some(event)
    }

    /// The next event that the feed has.
    pub(super) fn next(&mut self) -> Option<RunEvent> {
        if let Some(nested) = self.ready.pop_front() {
            return Some(RunEvent::Nested(nested));
        }
        self.end.take().map(RunEvent::Agent)
    }

    /// A call started and has no end. The run gives a new state of a nested
    /// call only then.
    fn watches(&self) -> bool {
        !self.running.is_empty()
    }
}

impl RunStream {
    /// Read the kernel if it has a new revision.
    fn refresh(&mut self) {
        let runtime = &self.inner.runtime;
        // Read the revision first. A commit after it gives a new read later.
        let revision = runtime.revision();
        if self.feed.revision == Some(revision) {
            return;
        }
        // Keep the revision also when the read fails. The store is fenced
        // then, and the next wait must not end at once.
        self.feed.revision = Some(revision);
        if let Ok(cp) = runtime.snapshot_shared() {
            if !cp.nested.is_empty() {
                self.feed.read(&cp);
            }
        }
    }

    /// The next event for display: an event of the controller, or a new
    /// state of a nested call. The events of the controller are the events
    /// that this stream gives, in the same order.
    pub fn poll_display(&mut self, cx: &mut Context<'_>) -> Poll<Option<RunEvent>> {
        loop {
            if let Some(event) = self.feed.next() {
                return Poll::Ready(Some(event));
            }
            if self.feed.ended {
                return Poll::Ready(None);
            }
            match self.poll_agent(cx) {
                Poll::Ready(Some(event)) => {
                    self.refresh();
                    if let Some(event) = self.feed.take(event) {
                        return Poll::Ready(Some(RunEvent::Agent(event)));
                    }
                }
                Poll::Ready(None) => {
                    // The last states of the nested calls of a run that
                    // stopped before the end of a call.
                    self.feed.ended = true;
                    self.refresh();
                }
                Poll::Pending => {
                    if !self.feed.watches() {
                        return Poll::Pending;
                    }
                    self.refresh();
                    if self.feed.ready.is_empty() && self.wait_for_commit(cx).is_pending() {
                        return Poll::Pending;
                    }
                }
            }
        }
    }

    /// Wake this task at the next commit of the kernel.
    fn wait_for_commit(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        // `refresh` ran before this call, so the feed has a revision.
        let revision = self.feed.revision.unwrap_or_default();
        let runtime = self.inner.runtime.clone();
        let wait = self
            .commit
            .get_or_insert_with(|| Box::pin(async move { runtime.changed(revision).await }));
        let poll = wait.as_mut().poll(cx);
        if poll.is_ready() {
            self.commit = None;
        }
        poll
    }
}

/// A source of the events of a run for display.
pub trait DisplayEvents {
    /// See [`RunStream::poll_display`].
    fn poll_display(&mut self, cx: &mut Context<'_>) -> Poll<Option<RunEvent>>;

    /// The next event. The wait keeps no event when it is dropped.
    fn next_display(&mut self) -> impl std::future::Future<Output = Option<RunEvent>> {
        std::future::poll_fn(move |cx| self.poll_display(cx))
    }
}

impl DisplayEvents for RunStream {
    fn poll_display(&mut self, cx: &mut Context<'_>) -> Poll<Option<RunEvent>> {
        RunStream::poll_display(self, cx)
    }
}

/// The events of a controller with no run. It gives no nested call.
fn poll_agent_only(
    stream: &mut (impl Stream<Item = AgentEvent> + Unpin),
    cx: &mut Context<'_>,
) -> Poll<Option<RunEvent>> {
    Pin::new(stream)
        .poll_next(cx)
        .map(|event| event.map(RunEvent::Agent))
}

impl DisplayEvents for AgentEventStream {
    fn poll_display(&mut self, cx: &mut Context<'_>) -> Poll<Option<RunEvent>> {
        poll_agent_only(self, cx)
    }
}

impl DisplayEvents for futures::channel::mpsc::UnboundedReceiver<AgentEvent> {
    fn poll_display(&mut self, cx: &mut Context<'_>) -> Poll<Option<RunEvent>> {
        poll_agent_only(self, cx)
    }
}

impl Composition {
    /// The name and the arguments of the call of the model with this id, in
    /// the current round. The arguments are `Null` when they do not parse.
    pub fn tool_call(&self, id: &str) -> Option<(String, Value)> {
        let cp = self.0.runtime.snapshot_shared().ok()?;
        let tool = cp.tools.iter().rev().find(|tool| tool.call.id.0 == id)?;
        Some((tool.call.name.clone(), arguments(&tool.call)))
    }
}

#[cfg(test)]
#[path = "nested_display_tests.rs"]
mod tests;
