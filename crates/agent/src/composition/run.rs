use super::probe::{FinishPoint, Point, TraceSink};
use super::*;
use futures::{future::BoxFuture, Stream};
use sawyer_runtime_host::{AgentEvent, AgentEventStream};
use sawyer_runtime_interfaces::AbortSignal;
use std::{
    pin::Pin,
    task::{Context, Poll},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Completion {
    NotFinished,
    CompletedStored,
    CompletedVolatile,
    BudgetEnd(Option<BudgetReason>),
    RunFailed(String),
    StorageFailure,
    UnknownToolOutcome,
    NotStarted(SuccessorBlock),
    DroppedEarly,
}
#[derive(Clone)]
pub struct CompletionHandle(Arc<Mutex<Completion>>);
impl CompletionHandle {
    pub fn read(&self) -> Completion {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

struct PendingStop {
    event: Option<AgentEvent>,
    task: BoxFuture<'static, Result<(), Error>>,
}

struct ActiveRun {
    stream: AgentEventStream,
    failure: Option<String>,
    stop_failed: bool,
    saw_unknown: bool,
    pending_stop: Option<PendingStop>,
}

enum RunState {
    Active(Box<ActiveRun>),
    Finalized,
}

/// Concrete stream guard that owns the unpolled runner.
/// Dropping the public Composition never detaches its stream or identity lease.
pub struct RunStream {
    /// The nested calls of this run, for display.
    feed: Box<nested_display::Feed>,
    /// The wait for the next commit of the kernel.
    commit: Option<BoxFuture<'static, ()>>,
    inner: Arc<Inner>,
    ticket: u64,
    prompt_sequence: Option<u64>,
    signal: AbortSignal,
    completion: CompletionHandle,
    diagnostics: sawyer_runtime_host::controller::RunDiagnostics,
    state: RunState,
}
impl RunStream {
    pub(super) fn new(
        inner: Arc<Inner>,
        ticket: u64,
        prompt_sequence: Option<u64>,
        stream: AgentEventStream,
        signal: AbortSignal,
        diagnostics: sawyer_runtime_host::controller::RunDiagnostics,
    ) -> Self {
        Self {
            feed: Default::default(),
            commit: None,
            inner,
            ticket,
            prompt_sequence,
            signal,
            diagnostics,
            completion: CompletionHandle(Arc::new(Mutex::new(Completion::NotFinished))),
            state: RunState::Active(Box::new(ActiveRun {
                stream,
                failure: None,
                stop_failed: false,
                saw_unknown: false,
                pending_stop: None,
            })),
        }
    }

    pub fn completion(&self) -> CompletionHandle {
        self.completion.clone()
    }

    /// Queued user messages visible to the running RPC caller. The prompt
    /// that started this run is already acknowledged as a prompt, even
    /// before the kernel applies it. Late steers for the successor still count.
    pub fn pending_message_count(&self) -> Result<usize, Error> {
        let gate = self.inner.gate()?;
        if gate.phase != GatePhase::Running(self.ticket) {
            return Err(Error::Input("stale stream ticket"));
        }
        let cp = self.inner.runtime.snapshot_shared()?;
        Ok(cp
            .controls
            .iter()
            .filter(|c| {
                Some(c.sequence) != self.prompt_sequence
                    && !c.applied
                    && !c.closed
                    && matches!(c.kind, ControlKind::Steer(_) | ControlKind::FollowUp(_))
            })
            .count())
    }

    /// Counters only: retaining this view does not retain the session lease.
    pub fn diagnostics(&self) -> sawyer_runtime_host::controller::RunDiagnostics {
        self.diagnostics.clone()
    }

    fn finish(&mut self, exhausted: bool) {
        let RunState::Active(active) = std::mem::replace(&mut self.state, RunState::Finalized)
        else {
            return;
        };
        if !exhausted {
            self.inner
                .trace
                .on_drop(&self.inner, &self.completion, true);
        }
        let ActiveRun {
            stream,
            failure,
            stop_failed,
            saw_unknown,
            pending_stop,
        } = *active;
        // Drop external operations and the Owner before checking the store or
        // exposing a terminal status. A read during release stays NotFinished.
        drop(pending_stop);
        drop(stream);
        let observed = self.inner.runtime.snapshot_shared();
        let fenced = self.inner.runtime.fenced();
        let (mut gate, gate_poisoned) = self.inner.gate_for_finish();
        // Owner::drop has no result channel. A non-fenced transaction refusal
        // can leave the durable owner bit set; exhaustion is not its receipt.
        let status = if stop_failed
            || gate_poisoned
            || fenced
            || !observed.as_ref().is_ok_and(|cp| !cp.owner_active)
        {
            Completion::StorageFailure
        } else if !exhausted {
            Completion::DroppedEarly
        } else if saw_unknown {
            Completion::UnknownToolOutcome
        } else if let Some(error) = &failure {
            Completion::RunFailed(error.clone())
        } else if let Ok(cp) = &observed {
            match &cp.phase {
                Phase::Terminal(Terminal::Completed) => match self.inner.runtime.durability() {
                    Ok(Durability::RestartSafe) => Completion::CompletedStored,
                    Ok(Durability::Volatile) => Completion::CompletedVolatile,
                    Err(_) => Completion::StorageFailure,
                },
                Phase::Terminal(Terminal::Budget) => {
                    Completion::BudgetEnd(cp.budget_reason.clone())
                }
                Phase::Terminal(Terminal::Failed(error)) => Completion::RunFailed(error.clone()),
                Phase::Terminal(Terminal::Cancelled) => {
                    Completion::RunFailed("run cancelled".into())
                }
                _ => Completion::RunFailed("run ended without a terminal checkpoint".into()),
            }
        } else {
            Completion::StorageFailure
        };
        let terminal = observed
            .as_ref()
            .is_ok_and(|cp| matches!(cp.phase, Phase::Terminal(_)) && !cp.owner_active);
        self.inner.trace.on_finish(
            FinishPoint::Released,
            &self.inner.runtime,
            &gate,
            &self.completion,
            Some(&status),
            false,
        );
        // Status publication and matching-ticket clear are ordered while this
        // gate lock is held.
        *self.completion.0.lock().unwrap_or_else(|e| e.into_inner()) = status.clone();
        self.inner.trace.on_finish(
            FinishPoint::Published,
            &self.inner.runtime,
            &gate,
            &self.completion,
            Some(&status),
            false,
        );
        if gate.phase == GatePhase::Running(self.ticket) {
            if let Ok(cp) = &observed {
                gate.held.retain(|id, _| {
                    cp.controls
                        .iter()
                        .any(|c| c.id == *id && !c.applied && !c.closed)
                });
            }
            gate.phase = if matches!(status, Completion::StorageFailure) {
                GatePhase::Fenced
            } else if exhausted && terminal {
                GatePhase::Ready
            } else {
                GatePhase::NeedsReopen
            };
        }
        self.inner.trace.on_finish(
            FinishPoint::Cleared,
            &self.inner.runtime,
            &gate,
            &self.completion,
            Some(&status),
            false,
        );
    }

    pub(crate) fn admit_control(
        &mut self,
        id: Id,
        kind: ControlKind,
        active_only: bool,
    ) -> Result<Receipt, Error> {
        let gate = self.inner.gate()?;
        if gate.phase != GatePhase::Running(self.ticket) {
            return Err(Error::Input("stale stream ticket"));
        }
        let cancel = matches!(kind, ControlKind::Cancel);
        let receipt = self.inner.admit_local(id, kind, active_only)?;
        drop(gate);
        if cancel && !receipt.closed {
            self.signal.abort();
        }
        Ok(receipt)
    }

    fn spawn_stop_unknown(&self) -> BoxFuture<'static, Result<(), Error>> {
        let inner = self.inner.clone();
        let ticket = self.ticket;
        let signal = self.signal.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            Box::pin(async move {
                match handle
                    .spawn_blocking(move || stop_unknown(&inner, ticket, &signal))
                    .await
                {
                    Ok(result) => result,
                    Err(_) => Err(Error::Settle("stop task failed to join".into())),
                }
            })
        } else {
            Box::pin(async move { stop_unknown(&inner, ticket, &signal) })
        }
    }
}

fn stop_unknown(inner: &Inner, ticket: u64, signal: &AbortSignal) -> Result<(), Error> {
    let gate = inner.gate()?;
    if gate.phase != GatePhase::Running(ticket) {
        return Err(Error::Input("stale stream ticket"));
    }
    settle::cancel(&inner.runtime, None)?;
    inner
        .trace
        .on_point(Point::InternalCancelCommitted, &inner.runtime, &gate, None);
    // The signal can wake another task synchronously. Drop the gate before
    // aborting; this ticket still owns the stream.
    drop(gate);
    signal.abort();
    inner.trace.on_point_inner(Point::SignalSent, inner);
    Ok(())
}

impl RunStream {
    /// The next event of the controller.
    fn poll_agent(&mut self, cx: &mut Context<'_>) -> Poll<Option<AgentEvent>> {
        let this = self;
        loop {
            let RunState::Active(active) = &mut this.state else {
                return Poll::Ready(None);
            };
            if let Some(pending) = &mut active.pending_stop {
                match pending.task.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(result) => {
                        let event = pending.event.take();
                        active.pending_stop = None;
                        if let Err(error) = result {
                            // A gate or admission refusal need not fence the store.
                            // Preserve that failed stop independently of release.
                            active.stop_failed = true;
                            active.failure.get_or_insert_with(|| error.to_string());
                            this.finish(false);
                        }
                        return Poll::Ready(event);
                    }
                }
            }
            match Pin::new(&mut active.stream).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    this.finish(true);
                    return Poll::Ready(None);
                }
                Poll::Ready(Some(event)) => {
                    if let AgentEvent::RunError { error } = &event {
                        active.failure.get_or_insert_with(|| error.clone());
                    }
                    if let AgentEvent::RunBlocked { reason } = &event {
                        active.failure.get_or_insert_with(|| reason.clone());
                    }
                    if matches!(event, AgentEvent::ToolRecoveryRequired { .. })
                        && !active.saw_unknown
                    {
                        this.inner
                            .trace
                            .on_point_inner(Point::UnknownObserved, &this.inner);
                        active.saw_unknown = true;
                        let task = this.spawn_stop_unknown();
                        let RunState::Active(active) = &mut this.state else {
                            return Poll::Ready(Some(event));
                        };
                        active.pending_stop = Some(PendingStop {
                            event: Some(event),
                            task,
                        });
                        continue;
                    }
                    return Poll::Ready(Some(event));
                }
            }
        }
    }
}

/// The events of the controller. A reader that also shows the nested calls
/// uses [`RunStream::next_display`].
impl Stream for RunStream {
    type Item = AgentEvent;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            match this.poll_display(cx) {
                Poll::Ready(Some(RunEvent::Agent(event))) => return Poll::Ready(Some(event)),
                Poll::Ready(Some(RunEvent::Nested(_))) => {}
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}
impl Drop for RunStream {
    fn drop(&mut self) {
        self.finish(false);
    }
}

#[path = "nested_display.rs"]
mod nested_display;
pub use nested_display::{DisplayEvents, NestedStatus, NestedToolCall, RunEvent, UNKNOWN_RESULT};
#[cfg(feature = "test-support")]
pub use nested_display::{KernelCall, KernelCalls};

#[cfg(test)]
#[path = "control_tests.rs"]
mod control_tests;
