//! Provisional U5.3 execution boundary. Owns one runtime and its repository;
//! neither execution ownership nor raw admission escapes to the caller.
mod children;
mod compact;
mod held_choice;
mod history;
pub use history::SessionHistory;
mod probe;
pub use held_choice::{HeldAction, HeldEntry, HeldListing, HeldMessage, HeldRefusal};
mod run;
mod settle;
mod tool_lists;
use probe::TraceSink;
pub use run::{
    Completion, CompletionHandle, DisplayEvents, NestedStatus, NestedToolCall, RunEvent, RunStream,
    UNKNOWN_RESULT,
};
#[cfg(feature = "test-support")]
pub use run::{KernelCall, KernelCalls};
pub use sawyer_runtime::store::FollowUpPacing;

use sawyer_runtime::{
    checkpoint::{Checkpoint, Phase, ToolState},
    protocol::*,
    repository::Repository,
    store::{MemoryStore, Runtime},
};
use sawyer_runtime_host::controller::{AutoCompactionGuard, Configuration, Controller};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Runtime(#[from] sawyer_runtime::protocol::Error),
    #[error(transparent)]
    Configuration(#[from] sawyer_runtime_host::controller::ConfigurationError),
    #[error("session execution policy is incompatible")]
    Policy,
    #[error("session has a chosen stream reset that Sawyer cannot settle")]
    Reset,
    #[error("session has no context configuration")]
    ContextMissing,
    #[error("session context retry policy is incompatible")]
    ContextPolicy,
    #[error("session requires reopen")]
    Reopen,
    #[error("session has held inputs")]
    Held,
    #[error("sending this held input kind requires a later caller")]
    HeldKind,
    #[error("held inputs cannot be dropped while a tool result is unknown")]
    Unknown,
    #[error("A tool result is unknown. Add a new prompt to send the held inputs.")]
    UnknownHeldSend,
    /// A metadata entry was refused before any store commit.
    #[error(transparent)]
    Metadata(#[from] sawyer_runtime_session::metadata::MetadataError),
    #[error("invalid stored session {0}")]
    StoredMetadata(&'static str),
    #[error("invalid composition input: {0}")]
    Input(&'static str),
    #[error("session settlement failed: {0}")]
    Settle(String),
    #[error("{0}")]
    Compaction(String),
    #[error(transparent)]
    ToolList(#[from] sawyer_runtime_host::controller::ToolListError),
}

/// An update can warn and continue only while the session remains usable.
#[derive(Debug, thiserror::Error)]
pub enum MetadataWriteError {
    #[error(transparent)]
    Warning(Error),
    #[error(transparent)]
    Admission(Error),
    #[error(transparent)]
    Save(Error),
}

// Retain the name used by the print and JSON entry points.
pub use MetadataWriteError as NameWriteError;

impl From<MetadataWriteError> for Error {
    fn from(error: MetadataWriteError) -> Self {
        match error {
            MetadataWriteError::Warning(cause)
            | MetadataWriteError::Admission(cause)
            | MetadataWriteError::Save(cause) => cause,
        }
    }
}

/// A choice covers exactly the ids captured at open. Dismissal identities are
/// stable caller inputs, so a lost acknowledgement never remints them.
pub enum HeldChoice {
    None,
    Send,
    Drop(Vec<AdmittedDismissal>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownTool {
    pub id: Id,
    pub name: String,
    pub reason: String,
}
/// The calls with no confirmed result: each call of the model, and then the
/// calls that a tool made (the calls of a code mode script). A nested call
/// has an effect of its own, so the report names it.
pub(crate) fn unknown_tools(cp: &Checkpoint) -> Vec<UnknownTool> {
    cp.unknown_calls()
        .map(|unknown| {
            let call = unknown.dispatch.grant.call;
            UnknownTool {
                id: call.id,
                name: call.name,
                reason: unknown.reason,
            }
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenReport {
    pub pending_child_result_count: usize,
    pub unknown: Vec<UnknownTool>,
}

/// Shared history owns bodies; this view copies only held identities.
pub struct HeldView {
    pub checkpoint: Arc<Checkpoint>,
    pub ids: Vec<Id>,
}

pub enum StartOutcome {
    Started {
        receipt: Receipt,
        stream: RunStream,
        completion: CompletionHandle,
    },
    AcceptedButNotStarted {
        receipt: Receipt,
        completion: Completion,
    },
}

/// A run on inputs which already have receipts. No new control was admitted.
pub enum PendingStart {
    Started(RunStream),
    NotStarted(Completion),
}

struct PreparedRun {
    controller: Controller,
    signal: sawyer_runtime_interfaces::AbortSignal,
    next_ticket: u64,
}

impl PreparedRun {
    fn new(gate: &Gate, mut configuration: Configuration) -> Result<Self, Error> {
        let next_ticket = gate
            .next_ticket
            .checked_add(1)
            .ok_or(Error::Input("stream ticket exhausted"))?;
        let signal = sawyer_runtime_interfaces::AbortSignal::new();
        configuration.tools.signal = signal.clone();
        Ok(Self {
            controller: Controller::with_compaction_guard(
                configuration,
                gate.compaction_guard.clone(),
            )?,
            signal,
            next_ticket,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GatePhase {
    Ready,
    Running(u64),
    NeedsReopen,
    Fenced,
}
struct Gate {
    compaction_guard: Arc<AutoCompactionGuard>,
    phase: GatePhase,
    next_ticket: u64,
    held: BTreeMap<Id, ControlClass>,
}
struct Inner {
    children: std::sync::OnceLock<sawyer_runtime::store::ChildContinuations>,
    runtime: Runtime,
    // Also retained by each stream. The Runtime's bound store independently
    // holds the same repository, so either ownership path pins the lease.
    repository: Option<Repository>,
    gate: Mutex<Gate>,
    limits: Limits,
    trace: probe::TraceSlot,
}
impl Inner {
    // Both callers hold the composition gate across this commit.
    fn admit_local(&self, id: Id, kind: ControlKind, active_only: bool) -> Result<Receipt, Error> {
        if id
            .0
            .starts_with(sawyer_runtime_session::child_record::RECEIPT_PREFIX)
        {
            return Err(Error::Input("reserved child receipt"));
        }
        let durability = self.runtime.durability()?;
        Ok(self.runtime.transaction(|cp| {
            let control = AdmittedControl {
                id,
                lane: cp.lane.clone(),
                scope: cp.scope.clone(),
                principal: crate::provenance::SESSION_INPUT.into(),
                kind,
            };
            if active_only {
                cp.admit_current_steer(control, durability)
            } else {
                cp.admit(control, durability)
            }
        })?)
    }

    fn gate(&self) -> Result<MutexGuard<'_, Gate>, Error> {
        self.gate
            .lock()
            .map_err(|_| Error::Input("poisoned admission gate"))
    }

    fn gate_for_finish(&self) -> (MutexGuard<'_, Gate>, bool) {
        match self.gate.lock() {
            Ok(guard) => (guard, false),
            Err(poisoned) => (poisoned.into_inner(), true),
        }
    }
}

#[derive(Clone)]
pub struct Composition(Arc<Inner>, Option<FollowUpPacing>);

fn compatible(cp: &Checkpoint) -> Result<(), Error> {
    if cp.execution_policy() != &sawyer_runtime_session::execution_policy::sawyer() {
        return Err(Error::Policy);
    }
    if matches!(
        cp.phase,
        Phase::ModelFailed {
            chosen_resolution: Some(StreamResolution::Reset),
            ..
        }
    ) {
        return Err(Error::Reset);
    }
    let context = cp.context.as_ref().ok_or(Error::ContextMissing)?;
    if context.overflow_retries
        != sawyer_runtime_session::execution_policy::CONTEXT_OVERFLOW_RETRIES
    {
        return Err(Error::ContextPolicy);
    }
    Ok(())
}
/// The inputs that wait for a run. A steer bound to its run
/// (`steer_current`) is not one of them: the end of that run closes it, also
/// when the next open settles a run that the process left in work.
fn held(cp: &Checkpoint) -> BTreeMap<Id, ControlClass> {
    let children = sawyer_runtime_session::child_record::pending_reports(cp);
    cp.controls
        .iter()
        .filter(|c| !c.closed && !c.applied && !c.run_bound)
        .filter(|c| !children.contains(&c.id) && !sawyer_runtime::protocol::is_job_observation(c))
        .filter(|c| {
            matches!(
                c.kind,
                ControlKind::Steer(_)
                    | ControlKind::FollowUp(_)
                    | ControlKind::Observation(_)
                    | ControlKind::Retry(_)
            )
        })
        .map(|c| (c.id.clone(), c.kind.class()))
        .collect()
}
fn unknown(cp: &Checkpoint) -> bool {
    cp.tools
        .iter()
        .any(|t| matches!(t.state, ToolState::Running(_) | ToolState::Uncertain { .. }))
}

impl Composition {
    /// Bind runs started through this handle to a long-lived caller's
    /// follow-up preference. Other handles share the same admission gate.
    pub fn with_follow_up_pacing(mut self, pacing: FollowUpPacing) -> Self {
        self.1 = Some(pacing);
        self
    }

    /// Repository selection/import and its native tail certification happen
    /// before this boundary. Compatibility refusal performs no runtime write.
    pub async fn open(
        repository: Repository,
        limits: Limits,
        revision: Arc<str>,
    ) -> Result<(Self, OpenReport), Error> {
        Self::open_with_trace(repository, limits, revision, probe::TraceSlot::noop()).await
    }

    async fn open_with_trace(
        repository: Repository,
        limits: Limits,
        revision: Arc<str>,
        trace: probe::TraceSlot,
    ) -> Result<(Self, OpenReport), Error> {
        check_limits(&limits)?;
        let cp = repository
            .read_checkpoint()?
            .ok_or(Error::Input("missing checkpoint"))?;
        let compatibility = compatible(&cp);
        if compatibility.is_err() {
            trace.on_refused(cp.as_arc());
        }
        compatibility?;
        drop(cp);
        let runtime = repository.runtime()?;
        Self::finish_open(runtime, Some(repository), limits, revision, trace)
    }

    /// Explicitly volatile execution. No file or directory is created.
    pub async fn ephemeral(
        cp: Checkpoint,
        limits: Limits,
        revision: Arc<str>,
    ) -> Result<(Self, OpenReport), Error> {
        Self::ephemeral_with_trace(cp, limits, revision, probe::TraceSlot::noop()).await
    }

    async fn ephemeral_with_trace(
        cp: Checkpoint,
        limits: Limits,
        revision: Arc<str>,
        trace: probe::TraceSlot,
    ) -> Result<(Self, OpenReport), Error> {
        check_limits(&limits)?;
        compatible(&cp)?;
        let runtime = Runtime::open(cp, Box::new(MemoryStore))?;
        Self::finish_open(runtime, None, limits, revision, trace)
    }

    fn finish_open(
        runtime: Runtime,
        repository: Option<Repository>,
        limits: Limits,
        revision: Arc<str>,
        trace: probe::TraceSlot,
    ) -> Result<(Self, OpenReport), Error> {
        trace.on_open(probe::OpenPoint::Recovered, &runtime, None);
        let captured = held(runtime.snapshot_shared()?.as_ref());
        trace.on_open(probe::OpenPoint::Captured, &runtime, Some(&captured));
        settle::settle(&runtime, &revision, &trace)?;
        let durability = runtime.durability()?;
        runtime.transaction(|cp| {
            // Recover non-agent orphaned jobs immediately. Agent jobs may be
            // recovered from persisted child sessions by the host; any agent
            // job not recovered explicitly is settled on `recover_active_jobs`.
            let non_agent: Vec<Id> = cp
                .active_jobs()
                .filter(|job| job.tool_name != "agent")
                .map(|job| job.id.clone())
                .collect();
            for id in non_agent {
                let text = format!(
                    "Background job {} was interrupted. The outcome is unknown. Check before retrying.",
                    id.0
                );
                if let Some(control) =
                    cp.prepare_job_completion(&id, JobState::Interrupted, Some(text))?
                {
                    cp.admit(control, durability.clone())?;
                }
            }
            Ok(())
        })?;
        let cp = runtime.snapshot_shared()?;
        if held(&cp) != captured {
            return Err(Error::Input("settlement changed held inputs"));
        }
        let report = OpenReport {
            pending_child_result_count: sawyer_runtime_session::child_record::pending_reports(&cp)
                .len(),
            unknown: unknown_tools(&cp),
        };
        if cp.owner_active || !matches!(cp.phase, Phase::Terminal(_)) {
            return Err(Error::Input("settlement did not release a terminal lane"));
        }
        trace.on_open(probe::OpenPoint::Returned, &runtime, Some(&captured));
        drop(cp);
        Ok((
            Self(
                Arc::new(Inner {
                    children: Default::default(),
                    runtime,
                    repository,
                    gate: Mutex::new(Gate {
                        compaction_guard: Arc::default(),
                        phase: GatePhase::Ready,
                        next_ticket: 0,
                        held: captured,
                    }),
                    limits,
                    trace,
                }),
                None,
            ),
            report,
        ))
    }

    /// Create a session-scoped [`JobSupervisor`] wired to this composition's
    /// runtime, continuations, and Tokio task spawner.
    pub fn create_job_supervisor(
        &self,
        limits: sawyer_runtime_host::controller::JobLimits,
    ) -> sawyer_runtime_host::controller::JobSupervisor {
        let continuations = self.child_operations().clone();
        let (_, delay) = crate::native_configuration::production_timing();
        let spawner: sawyer_runtime_host::controller::Spawner = std::sync::Arc::new(|fut| {
            tokio::spawn(fut);
        });
        sawyer_runtime_host::controller::JobSupervisor::new(
            self.0.runtime.clone(),
            continuations,
            spawner,
            delay,
            limits,
        )
    }

    /// Rebind an existing [`JobSupervisor`] to this composition after a session switch.
    pub fn bind_job_supervisor(&self, supervisor: &sawyer_runtime_host::controller::JobSupervisor) {
        let continuations = self.child_operations().clone();
        supervisor.bind(self.0.runtime.clone(), continuations);
    }

    /// Recover any remaining active background jobs (such as persisted `agent`
    /// children) using `resolve`, marking unresolved jobs `Interrupted`.
    pub fn recover_active_jobs(
        &self,
        resolve: impl FnMut(&JobRecord) -> Option<(JobState, String)>,
    ) -> Result<usize, Error> {
        let mut gate = self.0.gate()?;
        if !matches!(gate.phase, GatePhase::Ready | GatePhase::Running(_)) {
            return Err(Error::Reopen);
        }
        let durability = self.0.runtime.durability()?;
        let result = self
            .0
            .runtime
            .transaction(|cp| cp.recover_active_jobs(durability, resolve));
        if self.0.runtime.fenced() {
            gate.phase = GatePhase::Fenced;
        }
        Ok(result?)
    }

    /// Read the effective header and settings from one committed checkpoint.
    /// The returned values own only the session metadata needed at startup.
    /// Each gate phase permits this read. The runtime can still refuse access
    /// to a fenced store, in which case the storage error reaches the caller.
    pub fn session_metadata(
        &self,
    ) -> Result<
        (
            sawyer_runtime_session::runtime_import::Header,
            sawyer_runtime_session::runtime_import::Settings,
        ),
        Error,
    > {
        let image = self.0.runtime.snapshot_shared()?;
        decode_metadata(&image)
    }

    /// Append a session-info record while the admission gate is ready.
    /// A metadata refusal leaves the session usable. A failed store commit
    /// fences this handle before another caller can acquire the gate.
    pub fn write_name(&self, name: &str) -> Result<(), Error> {
        self.write_name_classified(name).map_err(Error::from)
    }

    pub(crate) fn write_name_classified(&self, name: &str) -> Result<(), NameWriteError> {
        self.write_metadata(|id, timestamp| {
            sawyer_runtime_session::metadata::MetadataUpdate::SessionInfo {
                id,
                timestamp,
                name: Some(name.to_owned()),
            }
        })
    }

    /// Record a model explicitly selected by an idle caller.
    pub fn write_model_change(
        &self,
        provider: &str,
        model_id: &str,
    ) -> Result<(), MetadataWriteError> {
        self.write_metadata(|id, timestamp| {
            sawyer_runtime_session::metadata::MetadataUpdate::ModelChange {
                id,
                timestamp,
                provider: provider.to_owned(),
                model_id: model_id.to_owned(),
            }
        })
    }

    /// Record the selected thinking level, including the explicit "off" value.
    pub fn write_thinking_level_change(&self, level: &str) -> Result<(), MetadataWriteError> {
        self.write_metadata(|id, timestamp| {
            sawyer_runtime_session::metadata::MetadataUpdate::ThinkingLevelChange {
                id,
                timestamp,
                thinking_level: level.to_owned(),
            }
        })
    }

    fn write_metadata(
        &self,
        build: impl FnOnce(String, String) -> sawyer_runtime_session::metadata::MetadataUpdate,
    ) -> Result<(), MetadataWriteError> {
        use sawyer_runtime_session::{metadata, runtime_profile::SawyerProfile};

        let mut gate = self.0.gate().map_err(MetadataWriteError::Admission)?;
        require_ready(&gate).map_err(MetadataWriteError::Admission)?;
        let update = build(crate::session::short_uuid(), crate::session::iso8601_now());
        let result = self.0.runtime.transaction(|cp| {
            let profile = SawyerProfile::new(cp.scope.clone(), self.0.limits.clone());
            Ok(metadata::apply(cp, update, &profile))
        });
        match result {
            Ok(applied) => {
                applied.map_err(|error| MetadataWriteError::Warning(Error::Metadata(error)))
            }
            Err(error) if self.0.runtime.fenced() => {
                gate.phase = GatePhase::Fenced;
                Err(MetadataWriteError::Save(error.into()))
            }
            Err(error) => Err(MetadataWriteError::Warning(error.into())),
        }
    }

    pub(crate) fn admit_idle_control(
        &self,
        id: Id,
        kind: ControlKind,
    ) -> Result<Option<Receipt>, Error> {
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        if matches!(kind, ControlKind::Cancel) {
            return Ok(None);
        }
        let result = self.0.admit_local(id, kind, false);
        if result.is_err() && self.0.runtime.fenced() {
            gate.phase = GatePhase::Fenced;
        }
        result.map(Some)
    }

    pub fn pending_message_count(&self) -> Result<usize, Error> {
        let gate = self.0.gate()?;
        require_ready(&gate)?;
        let cp = self.0.runtime.snapshot_shared()?;
        Ok(cp
            .controls
            .iter()
            .filter(|c| {
                !c.closed
                    && !c.applied
                    && matches!(c.kind, ControlKind::Steer(_) | ControlKind::FollowUp(_))
            })
            .count())
    }

    pub(crate) fn held_at_start(&self) -> Result<HeldView, Error> {
        let gate = self.0.gate()?;
        require_ready(&gate)?;
        let checkpoint = self.0.runtime.snapshot_shared()?;
        Ok(held_choice::view(&gate, checkpoint))
    }

    pub fn held_inputs(&self) -> Result<HeldView, Error> {
        let gate = self.0.gate()?;
        let checkpoint = self.0.runtime.snapshot_shared()?;
        Ok(held_choice::view(&gate, checkpoint))
    }

    /// No input never starts an eligible old queue or consumes an unknown tool.
    pub fn no_input(&self) -> Result<Completion, Error> {
        let gate = self.0.gate()?;
        require_ready(&gate)?;
        let cp = self.0.runtime.snapshot_shared()?;
        Ok(Completion::NotStarted(if unknown(&cp) {
            SuccessorBlock::UnresolvedTools
        } else {
            cp.successor_blocker()
                .unwrap_or(SuccessorBlock::NoPendingMessage)
        }))
    }

    /// Validation and admission are serialized; the returned stream owns its
    /// runner before its first poll. A durable receipt survives a failed claim.
    /// The composition replaces the configuration's tool signal with a fresh
    /// signal owned by this run; caller signals cannot bypass durable Cancel.
    pub fn start(
        &self,
        input: AdmittedControl,
        choice: HeldChoice,
        configuration: Configuration,
    ) -> Result<StartOutcome, Error> {
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        let cp = self.0.runtime.snapshot_shared()?;
        if input
            .id
            .0
            .starts_with(sawyer_runtime_session::child_record::RECEIPT_PREFIX)
            || input.principal == crate::provenance::CHILD_MANAGER
        {
            return Err(Error::Input("reserved child receipt"));
        }
        if input.lane != cp.lane
            || input.scope != cp.scope
            || !matches!(input.kind, ControlKind::Steer(_))
        {
            return Err(Error::Input(
                "start requires a Steer for this lane and scope",
            ));
        }
        check_choice(&gate, &cp, &choice)?;
        let revision = configuration.tools.lists.revision();
        let prepared = PreparedRun::new(&gate, configuration)?;
        let durability = self.0.runtime.durability()?;
        let dropping = matches!(choice, HeldChoice::Drop(_));
        let follow_ups = if matches!(choice, HeldChoice::Send) {
            gate.held
                .iter()
                .filter(|(_, kind)| **kind == ControlClass::FollowUp)
                .map(|(id, _)| id.clone())
                .collect()
        } else {
            Default::default()
        };
        drop(cp);
        self.0
            .trace
            .on_point(probe::Point::StartValidated, &self.0.runtime, &gate, None);
        let receipt = self.0.runtime.transaction(|cp| {
            if let HeldChoice::Drop(requests) = choice {
                for request in requests {
                    cp.dismiss_control(request, durability.clone())?;
                }
            }
            cp.change_policy_revision(revision.to_string())?;
            cp.admit(input, durability)
        });
        let receipt = match receipt {
            Ok(receipt) => receipt,
            Err(error) => {
                if self.0.runtime.fenced() {
                    gate.phase = GatePhase::Fenced;
                }
                return Err(error.into());
            }
        };
        if dropping {
            gate.held.clear();
        }
        self.0.trace.on_point(
            probe::Point::AdmissionCommitted,
            &self.0.runtime,
            &gate,
            Some(&receipt),
        );
        Ok(
            match self.claim_run(&mut gate, prepared, Some(receipt.sequence), follow_ups) {
                PendingStart::Started(stream) => StartOutcome::Started {
                    receipt,
                    completion: stream.completion(),
                    stream,
                },
                PendingStart::NotStarted(completion) => StartOutcome::AcceptedButNotStarted {
                    receipt,
                    completion,
                },
            },
        )
    }

    /// A read-only hint for an idle event loop. Only the claim under the
    /// admission gate can authorize a run from these pending inputs.
    pub fn pending_run_eligible(&self) -> Result<bool, Error> {
        let gate = self.0.gate()?;
        require_ready(&gate)?;
        Ok(gate.held.is_empty() && self.pending_blocker()?.is_none())
    }

    fn pending_blocker(&self) -> Result<Option<SuccessorBlock>, Error> {
        if let Some(children) = self.0.children.get() {
            Ok(children.successor_blocker()?)
        } else {
            Ok(self.0.runtime.snapshot_shared()?.successor_blocker())
        }
    }

    /// Explicitly resume inputs queued in this process. Inputs captured at
    /// open still require a held-input choice. Claiming never admits them again.
    pub fn start_pending(&self, configuration: Configuration) -> Result<PendingStart, Error> {
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        let cp = self.0.runtime.snapshot_shared()?;
        held_choice::check(&gate, &cp, HeldAction::Refuse)?;
        if let Some(blocker) = self.pending_blocker()? {
            return Ok(PendingStart::NotStarted(Completion::NotStarted(blocker)));
        }
        self.claim_pending(&mut gate, cp, configuration, Default::default())
    }

    /// An unattended start may spend a live supervision receipt. Only an explicit
    /// user action can release inputs held by Stop or captured at open.
    pub fn start_after_child(
        &self,
        configuration: Configuration,
    ) -> Result<Option<PendingStart>, Error> {
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        let cp = self.0.runtime.snapshot_shared()?;
        if !gate.held.is_empty()
            || cp.controls.iter().any(|c| {
                !c.applied
                    && !c.closed
                    && matches!(
                        c.kind,
                        ControlKind::Steer(_) | ControlKind::FollowUp(_) | ControlKind::Retry(_)
                    )
            })
        {
            return Ok(None);
        }
        // The ordinary Sawyer policy cannot continue from observations.
        // A child-only start therefore needs a live receipt for this instance.
        if self.pending_blocker()?.is_some() {
            return Ok(None);
        }
        self.claim_pending(&mut gate, cp, configuration, Default::default())
            .map(Some)
    }

    fn claim_pending(
        &self,
        gate: &mut Gate,
        cp: Arc<Checkpoint>,
        configuration: Configuration,
        follow_ups: std::collections::BTreeSet<Id>,
    ) -> Result<PendingStart, Error> {
        let revision = configuration.tools.lists.revision();
        let change_revision = cp.policy_revision != revision.as_ref();
        drop(cp);
        let prepared = PreparedRun::new(gate, configuration)?;
        if change_revision {
            if let Err(error) = self
                .0
                .runtime
                .transaction(|cp| cp.change_policy_revision(revision.to_string()))
            {
                if self.0.runtime.fenced() {
                    gate.phase = GatePhase::Fenced;
                }
                return Err(error.into());
            }
        }
        Ok(self.claim_run(gate, prepared, None, follow_ups))
    }

    fn claim_run(
        &self,
        gate: &mut Gate,
        prepared: PreparedRun,
        prompt_sequence: Option<u64>,
        follow_ups: std::collections::BTreeSet<Id>,
    ) -> PendingStart {
        // From this point every failure requires reopen. No different caller
        // may consume the acknowledged input after an unsuccessful start.
        gate.phase = GatePhase::NeedsReopen;
        let mut owner = match self.0.runtime.claim() {
            Ok(owner) => owner,
            Err(error) => {
                let completion = failure_status(&self.0, gate, error);
                return PendingStart::NotStarted(completion);
            }
        };
        self.0
            .trace
            .on_point(probe::Point::OwnerClaimed, &self.0.runtime, gate, None);
        if let Some(children) = self.0.children.get() {
            if let Err(error) = owner.use_child_continuations(children) {
                drop(owner);
                return PendingStart::NotStarted(failure_status(&self.0, gate, error));
            }
        }
        let started = if prompt_sequence.is_none() && !follow_ups.is_empty() {
            owner.start_successor_from_held(self.0.limits.clone(), follow_ups)
        } else {
            owner.start_successor_with_follow_ups(self.0.limits.clone(), follow_ups)
        };
        match started {
            Ok(true) => {}
            Ok(false) => {
                let blocker = self.0.runtime.snapshot_shared().and_then(|cp| {
                    cp.successor_blocker().ok_or_else(|| {
                        sawyer_runtime::protocol::Error::Operation(
                            "successor refused without a blocker".into(),
                        )
                    })
                });
                drop(owner);
                let completion = if self.0.runtime.fenced() {
                    gate.phase = GatePhase::Fenced;
                    Completion::StorageFailure
                } else {
                    match blocker {
                        Ok(blocker) => Completion::NotStarted(blocker),
                        Err(error) => Completion::RunFailed(error.to_string()),
                    }
                };
                return PendingStart::NotStarted(completion);
            }
            Err(error) => {
                drop(owner);
                let completion = failure_status(&self.0, gate, error);
                return PendingStart::NotStarted(completion);
            }
        }
        self.0.trace.on_point(
            probe::Point::SuccessorConfigured,
            &self.0.runtime,
            gate,
            None,
        );
        if let Some(pacing) = &self.1 {
            owner.set_follow_up_pacing(pacing.clone());
        }
        let ticket = gate.next_ticket;
        gate.next_ticket = prepared.next_ticket;
        gate.phase = GatePhase::Running(ticket);
        let diagnostics = prepared.controller.diagnostics();
        PendingStart::Started(RunStream::new(
            self.0.clone(),
            ticket,
            prompt_sequence,
            prepared.controller.run_owned(owner),
            prepared.signal,
            diagnostics,
        ))
    }
}
fn decode_metadata(
    cp: &Checkpoint,
) -> Result<
    (
        sawyer_runtime_session::runtime_import::Header,
        sawyer_runtime_session::runtime_import::Settings,
    ),
    Error,
> {
    use sawyer_runtime_session::{
        runtime_archive::SETTINGS,
        runtime_import::{Header, Settings, HEADER},
    };
    use serde::Deserialize;
    let header = Header::deserialize(
        cp.host
            .inline(HEADER)
            .map_err(|_| Error::StoredMetadata("header"))?,
    )
    .map_err(|_| Error::StoredMetadata("header"))?;
    let settings = Settings::deserialize(
        cp.host
            .inline(SETTINGS)
            .map_err(|_| Error::StoredMetadata("settings"))?,
    )
    .map_err(|_| Error::StoredMetadata("settings"))?;
    Ok((header, settings))
}

fn check_limits(limits: &Limits) -> Result<(), Error> {
    if limits.parallel == 0 {
        return Err(Error::Input("parallel limit must be nonzero"));
    }
    Ok(())
}
fn require_ready(gate: &Gate) -> Result<(), Error> {
    match gate.phase {
        GatePhase::Ready => Ok(()),
        GatePhase::Running(_) => Err(sawyer_runtime::protocol::Error::Busy.into()),
        GatePhase::NeedsReopen | GatePhase::Fenced => Err(Error::Reopen),
    }
}
fn failure_status(
    inner: &Inner,
    gate: &mut Gate,
    error: sawyer_runtime::protocol::Error,
) -> Completion {
    if inner.runtime.fenced() {
        gate.phase = GatePhase::Fenced;
        Completion::StorageFailure
    } else {
        Completion::RunFailed(error.to_string())
    }
}
fn check_choice(gate: &Gate, cp: &Checkpoint, choice: &HeldChoice) -> Result<(), Error> {
    let action = match choice {
        HeldChoice::None => HeldAction::Refuse,
        HeldChoice::Send => HeldAction::Send,
        HeldChoice::Drop(_) => HeldAction::Drop,
    };
    held_choice::check(gate, cp, action)?;
    if let HeldChoice::Drop(requests) = choice {
        let ids: std::collections::BTreeSet<_> = requests.iter().map(|r| &r.control).collect();
        if ids.len() != requests.len() || !ids.iter().copied().eq(gate.held.keys()) {
            return Err(Error::Input(
                "dismissals must cover the captured held set exactly",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "prefix_tests.rs"]
mod platform_prefix_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod failure_tests;

#[cfg(test)]
#[path = "native_name_access_tests.rs"]
mod platform_name_access_tests;
