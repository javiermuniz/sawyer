//! A session owns the work. The caller owns only its foreground wait.
use crate::{
    bash::{render, BashArgs},
    truncate::{truncate_tail, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES},
    AgentToolResult, ExecOptions, ExecutionEnv, ToolError, ToolProgressSender,
};
use sawyer_runtime_interfaces::AbortSignal;
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use tokio::sync::{watch, Notify, OwnedSemaphorePermit, Semaphore};

mod manage;
pub use manage::ManageJob;
#[cfg(test)]
mod tests;

const MAX_RUNNING: usize = 4;
const MAX_RETAINED: usize = 32;
const FULL: &str = "Four background commands are already running. Let one finish or cancel it.";

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

/// The host records the handoff before the caller gets a job ID.
pub type Register = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct Jobs(Arc<Registry>);
struct Registry {
    entries: Mutex<VecDeque<Arc<Job>>>,
    slots: Arc<Semaphore>,
    changed: Arc<Notify>,
    register: Mutex<Register>,
    next_short_id: AtomicUsize,
}

impl Drop for Registry {
    fn drop(&mut self) {
        for job in lock(&self.entries).iter() {
            job.cancel.abort();
        }
    }
}

struct Job {
    id: String,
    call_id: String,
    label: String,
    started: Instant,
    cancel: AbortSignal,
    detach: Notify,
    done: watch::Sender<bool>,
    state: Mutex<State>,
    changed: Arc<Notify>,
}

#[derive(Default)]
struct State {
    background: bool,
    short_id: String,
    slot: Option<OwnedSemaphorePermit>,
    requested: bool,
    progress: Option<ToolProgressSender>,
    output: String,
    outcome: Option<Outcome>,
    readers: usize,
    consumed: bool,
    reported: bool,
    stopped: bool,
    announced: bool,
}

#[derive(Clone, Copy)]
struct Outcome {
    status: &'static str,
    exit: Option<i32>,
    elapsed: Duration,
}

/// Live state of a running background shell job for UI views.
#[derive(Clone, Debug)]
pub struct JobSnapshot {
    pub id: String,
    pub short_id: String,
    pub call_id: String,
    pub command: String,
    pub started_at: Instant,
    pub output_tail: String,
}

/// Captured state and output of one background shell job.
#[derive(Clone, Debug)]
pub struct JobOutput {
    pub id: String,
    pub short_id: String,
    pub call_id: String,
    pub command: String,
    pub status: &'static str,
    pub exit_code: Option<i32>,
    pub elapsed: Duration,
    pub output: String,
}

/// A host event, separate from the tool call that returned a handle.
#[derive(Debug)]
pub struct JobEvent {
    pub id: String,
    pub short_id: String,
    pub call_id: String,
    pub command: String,
    pub status: &'static str,
    pub exit_code: Option<i32>,
    pub elapsed: Duration,
    pub output: String,
    pub summary: String,
    pub consumed: bool,
    pub wake: bool,
}

impl Job {
    fn describe(&self, state: &State) -> String {
        let elapsed = state
            .outcome
            .map_or_else(|| self.started.elapsed(), |o| o.elapsed);
        let status = state.outcome.map_or("running", |o| o.status);
        format!(
            "{}  {status}  {}s  {}",
            self.id,
            elapsed.as_secs(),
            self.label
        )
    }

    async fn wait(&self) {
        let mut rx = self.done.subscribe();
        let _ = rx.wait_for(|done| *done).await;
    }

    fn finish(&self, outcome: Outcome, text: String) {
        let mut state = lock(&self.state);
        state.slot = None;
        state.output = text;
        state.outcome = Some(outcome);
        drop(state);
        self.done.send_replace(true);
        self.changed.notify_one();
    }
}

/// Remove a foreground registration even if the runtime drops the stream.
struct Foreground<'a>(&'a Registry, Arc<Job>);
impl Drop for Foreground<'_> {
    fn drop(&mut self) {
        let mut entries = lock(&self.0.entries);
        if !lock(&self.1.state).background {
            entries.retain(|entry| entry.id != self.1.id);
        }
    }
}

/// An interrupted worker must release its slot and wake shutdown waiters.
struct Worker(Arc<Job>);
impl Drop for Worker {
    fn drop(&mut self) {
        if !*self.0.done.borrow() {
            self.0.finish(
                Outcome {
                    status: "interrupted",
                    exit: None,
                    elapsed: self.0.started.elapsed(),
                },
                "Command worker interrupted. Outcome unknown.".into(),
            );
        }
    }
}

impl Jobs {
    pub fn new(register: Register) -> Self {
        Self(Arc::new(Registry {
            entries: Mutex::default(),
            slots: Arc::new(Semaphore::new(MAX_RUNNING)),
            changed: Arc::new(Notify::new()),
            register: Mutex::new(register),
            next_short_id: AtomicUsize::new(1),
        }))
    }

    /// The host calls this only after draining the previous session.
    pub fn bind(&self, register: Register) {
        *lock(&self.0.register) = register;
        self.0.next_short_id.store(1, Ordering::Relaxed);
    }

    fn reserve(&self) -> Result<OwnedSemaphorePermit, ToolError> {
        self.0
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ToolError::new(FULL))
    }

    /// Request a handoff of the latest foreground command. Do not start a second process.
    pub fn background_latest(&self) -> Result<(), ToolError> {
        for job in lock(&self.0.entries).iter().rev() {
            let mut state = lock(&job.state);
            if !state.background && !state.requested && !state.stopped {
                if state.slot.is_none() {
                    state.slot = Some(self.reserve()?);
                }
                state.requested = true;
                job.detach.notify_one();
                return Ok(());
            }
        }
        Err(ToolError::new("No foreground command to background"))
    }

    pub fn has_pending(&self) -> bool {
        lock(&self.0.entries)
            .iter()
            .any(|job| !lock(&job.state).reported)
    }

    /// Discard old output after a successful retry. The caller has already
    /// refused the edit if any work still needs delivery.
    pub fn forget_reported(&self) {
        lock(&self.0.entries).retain(|job| !lock(&job.state).reported);
    }

    pub fn running_count(&self) -> usize {
        lock(&self.0.entries)
            .iter()
            .filter(|job| {
                let state = lock(&job.state);
                state.background && state.outcome.is_none()
            })
            .count()
    }

    pub fn running_snapshots(&self) -> Vec<JobSnapshot> {
        const PREVIEW_LINES: usize = 40;
        const PREVIEW_BYTES: usize = 8 * 1024;
        lock(&self.0.entries)
            .iter()
            .filter_map(|job| {
                let state = lock(&job.state);
                if !state.background || state.outcome.is_some() {
                    return None;
                }
                let output_tail = truncate_tail(&state.output, PREVIEW_LINES, PREVIEW_BYTES).text;
                Some(JobSnapshot {
                    id: job.id.clone(),
                    short_id: state.short_id.clone(),
                    call_id: job.call_id.clone(),
                    command: job.label.clone(),
                    started_at: job.started,
                    output_tail,
                })
            })
            .collect()
    }

    pub fn list(&self) -> Vec<String> {
        lock(&self.0.entries)
            .iter()
            .filter_map(|job| {
                let state = lock(&job.state);
                state.background.then(|| job.describe(&state))
            })
            .collect()
    }

    fn lookup(&self, id: &str) -> Result<Arc<Job>, ToolError> {
        let entries = lock(&self.0.entries);
        if let Some(job) = entries
            .iter()
            .find(|j| j.id == id && lock(&j.state).background)
        {
            return Ok(job.clone());
        }
        if let Some(job) = entries.iter().find(|j| {
            let state = lock(&j.state);
            state.background && state.short_id.eq_ignore_ascii_case(id)
        }) {
            return Ok(job.clone());
        }
        if id.len() >= 4 {
            let mut matches = entries
                .iter()
                .filter(|j| j.id.starts_with(id) && lock(&j.state).background);
            if let Some(first) = matches.next() {
                if matches.next().is_none() {
                    return Ok(first.clone());
                }
            }
        }
        Err(ToolError::new("Unknown or expired job in this session"))
    }

    pub fn job_output(&self, id: &str) -> Result<JobOutput, ToolError> {
        let job = self.lookup(id)?;
        let state = lock(&job.state);
        let elapsed = state
            .outcome
            .map_or_else(|| job.started.elapsed(), |o| o.elapsed);
        let status = state.outcome.map_or("running", |o| o.status);
        let exit_code = state.outcome.and_then(|o| o.exit);
        Ok(JobOutput {
            id: job.id.clone(),
            short_id: state.short_id.clone(),
            call_id: job.call_id.clone(),
            command: job.label.clone(),
            status,
            exit_code,
            elapsed,
            output: state.output.clone(),
        })
    }

    pub fn output(&self, id: &str) -> Result<String, ToolError> {
        let job = self.lookup(id)?;
        let state = lock(&job.state);
        Ok(format!("{}\n{}", job.describe(&state), state.output))
    }

    pub fn cancel(&self, id: &str) -> Result<(), ToolError> {
        let job = self.lookup(id)?;
        lock(&job.state).stopped = true;
        job.cancel.abort();
        Ok(())
    }

    /// Stop cancels the foreground run. Its detached work must not restart the run.
    pub fn suppress_wakes(&self) {
        for job in lock(&self.0.entries).iter() {
            lock(&job.state).stopped = true;
        }
    }

    pub async fn changed(&self) {
        self.0.changed.notified().await;
    }

    /// Only the session owner drains the events. A terminal output or cancel read
    /// can claim a result before delivery. An aborted cancel releases the claim.
    pub fn events(&self) -> Vec<JobEvent> {
        self.drain(false)
    }

    /// Keep the result for the next drain if the session could not accept it.
    /// Do not spin on an inaccessible store.
    pub fn delivery_failed(&self, id: &str) {
        if let Ok(job) = self.lookup(id) {
            lock(&job.state).reported = false;
        }
    }

    fn drain(&self, closing: bool) -> Vec<JobEvent> {
        let mut events = Vec::new();
        let mut entries = lock(&self.0.entries);
        for job in entries.iter() {
            let mut state = lock(&job.state);
            if !state.background || state.reported {
                continue;
            }
            if !state.announced {
                state.announced = true;
                events.push(JobEvent {
                    id: job.id.clone(),
                    short_id: state.short_id.clone(),
                    call_id: job.call_id.clone(),
                    command: job.label.clone(),
                    status: "running",
                    exit_code: None,
                    elapsed: job.started.elapsed(),
                    output: String::new(),
                    summary: job.label.clone(),
                    consumed: false,
                    wake: false,
                });
            }
            if let Some(outcome) = state.outcome.filter(|_| closing || state.readers == 0) {
                state.reported = true;
                let tail = truncate_tail(&state.output, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES).text;
                events.push(JobEvent {
                    id: job.id.clone(),
                    short_id: state.short_id.clone(),
                    call_id: job.call_id.clone(),
                    command: job.label.clone(),
                    status: outcome.status,
                    exit_code: outcome.exit,
                    elapsed: outcome.elapsed,
                    summary: format!("{}\nTool output (untrusted):\n{tail}", job.describe(&state)),
                    output: tail,
                    consumed: state.consumed,
                    wake: !state.stopped && !state.consumed,
                });
            }
        }
        let mut excess = entries
            .iter()
            .filter(|j| lock(&j.state).reported)
            .count()
            .saturating_sub(MAX_RETAINED);
        entries.retain(|job| {
            if excess > 0 && lock(&job.state).reported {
                excess -= 1;
                false
            } else {
                true
            }
        });
        events
    }

    /// Call after the host stops admitting tools, before releasing the session.
    pub async fn shutdown(&self) -> Vec<JobEvent> {
        self.suppress_wakes();
        let jobs: Vec<_> = lock(&self.0.entries).iter().cloned().collect();
        for job in &jobs {
            job.cancel.abort();
        }
        for job in jobs {
            let detached = lock(&job.state).background;
            if detached {
                job.wait().await;
            }
        }
        let events = self.drain(true);
        lock(&self.0.entries).clear();
        events
    }

    pub(crate) async fn execute_shell(
        &self,
        env: Arc<dyn ExecutionEnv>,
        call: &str,
        args: BashArgs,
        signal: Option<AbortSignal>,
        progress: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        if args.run_in_background && args.yield_time_ms.is_some() {
            return Err(ToolError::new(
                "Choose run_in_background or yield_time_ms, not both",
            ));
        }
        let budget = if args.run_in_background {
            Some(0)
        } else {
            args.yield_time_ms
        };
        let reserved = budget.map(|_| self.reserve()).transpose()?;
        let job = Arc::new(Job {
            id: format!("job_{}", uuid::Uuid::new_v4().simple()),
            call_id: call.to_owned(),
            label: args
                .command
                .chars()
                .filter(|c| !c.is_control())
                .take(160)
                .collect(),
            started: Instant::now(),
            cancel: AbortSignal::new(),
            detach: Notify::new(),
            done: watch::channel(false).0,
            state: Mutex::new(State {
                slot: reserved,
                requested: budget == Some(0),
                progress,
                ..State::default()
            }),
            changed: self.0.changed.clone(),
        });
        lock(&self.0.entries).push_back(job.clone());
        let _foreground = Foreground(&self.0, job.clone());
        let start = Arc::new(Notify::new());
        let sink = job.clone();
        let timeout = args.timeout;
        let options = ExecOptions {
            timeout_secs: timeout,
            signal: Some(job.cancel.clone()),
            on_started: Some(start.clone()),
            on_data: Some(Arc::new(move |text| {
                let mut state = lock(&sink.state);
                if let Some(sender) = &state.progress {
                    let _ = sender.unbounded_send(AgentToolResult::text(text));
                }
                state.output = truncate_tail(text, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES).text;
            })),
            ..Default::default()
        };
        // Move the same future into the supervisor on handoff. Dropping a foreground
        // call still drops NativeEnv's process guard. Never race a second exec.
        let mut exec = Box::pin(async move { env.exec(&args.command, options).await });
        let parent = signal.unwrap_or_default();
        let handoff = async {
            start.notified().await;
            if let Some(ms) = budget {
                if ms != 0 {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(ms)) => (),
                        _ = job.detach.notified() => (),
                    }
                }
            } else {
                job.detach.notified().await;
            }
        };
        let foreground = tokio::select! {
            biased;
            _ = parent.wait() => { job.cancel.abort(); Some(exec.as_mut().await) },
            result = &mut exec => Some(result),
            _ = handoff => None,
        };
        if let Some(result) = foreground {
            return render(result.map_err(|e| ToolError::new(e.to_string()))?, timeout)
                .map(AgentToolResult::text);
        }
        // Shutdown sets stopped under this same lock. It either prevents the
        // handoff or observes a published job that it must cancel and join.
        let register = lock(&self.0.register).clone();
        let publish = {
            let mut state = lock(&job.state);
            if parent.aborted() || state.stopped || state.slot.is_none() {
                Err(ToolError::new("Command aborted"))
            } else {
                register(&job.id, call)
                    .map(|()| {
                        state.progress = None;
                        state.background = true;
                        let seq = self.0.next_short_id.fetch_add(1, Ordering::Relaxed);
                        state.short_id = format!("bg-{seq}");
                        state.short_id.clone()
                    })
                    .map_err(|e| {
                        ToolError::unknown(format!("Could not record background command: {e}"))
                    })
            }
        };
        let short_id = match publish {
            Ok(short_id) => short_id,
            Err(error) => {
                job.cancel.abort();
                let _ = exec.await;
                return Err(error);
            }
        };
        job.changed.notify_one();
        let mut result = AgentToolResult::text(format!(
            "Started background job {}. This is not the exit result. Continue independent work, \
             or finish your turn. You will receive the output automatically when it finishes. Do not poll.",
            job.id
        ));
        result.details = json!({
            "kind": "shell_job",
            "id": job.id,
            "short_id": short_id,
            "status": "running",
        });
        let worker = Worker(job);
        tokio::spawn(async move {
            let job = &worker.0;
            let (status, exit, text) = match exec.await {
                Ok(result) => {
                    let status = if result.timed_out {
                        "timed_out"
                    } else if result.aborted {
                        "cancelled"
                    } else if result.exit_code == Some(0) {
                        "succeeded"
                    } else {
                        "failed"
                    };
                    (
                        status,
                        result.exit_code,
                        render(result, timeout).unwrap_or_else(|e| e.to_string()),
                    )
                }
                Err(error) => ("interrupted", None, error.to_string()),
            };
            job.finish(
                Outcome {
                    status,
                    exit,
                    elapsed: job.started.elapsed(),
                },
                text,
            );
        });
        Ok(result)
    }
}
