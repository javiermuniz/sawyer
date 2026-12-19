//! Read-only composition trace seam. Production uses the zero-sized [`NoopTrace`].
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Point {
    StartValidated,
    AdmissionCommitted,
    OwnerClaimed,
    SuccessorConfigured,
    UnknownObserved,
    InternalCancelCommitted,
    SignalSent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FinishPoint {
    #[cfg(test)]
    Dropping,
    Released,
    Published,
    Cleared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OpenPoint {
    #[cfg(test)]
    Refused,
    Recovered,
    Captured,
    CancelCommitted,
    Claimed,
    Drained,
    Released,
    Returned,
}

/// Trace sink observed at composition lifecycle boundaries.
/// Production code uses the zero-sized [`NoopTrace`].
pub(super) trait TraceSink: Send + Sync + 'static {
    fn on_open(
        &self,
        _point: OpenPoint,
        _runtime: &Runtime,
        _captured: Option<&BTreeMap<Id, ControlClass>>,
    ) {
    }
    fn on_refused(&self, _checkpoint: &Arc<Checkpoint>) {}
    fn on_point(
        &self,
        _point: Point,
        _runtime: &Runtime,
        _gate: &Gate,
        _receipt: Option<&Receipt>,
    ) {
    }
    fn on_point_inner(&self, _point: Point, _inner: &Inner) {}
    fn on_finish(
        &self,
        _point: FinishPoint,
        _runtime: &Runtime,
        _gate: &Gate,
        _completion: &CompletionHandle,
        _candidate: Option<&Completion>,
        _runner_alive: bool,
    ) {
    }
    fn on_drop(&self, _inner: &Inner, _completion: &CompletionHandle, _runner_alive: bool) {}
}

/// Zero-sized production trace sink with no runtime cost.
#[derive(Clone, Copy, Default)]
pub(super) struct NoopTrace;

impl TraceSink for NoopTrace {}

/// Optional trace sink owned by [`Inner`]. Production uses [`TraceSlot::noop`].
#[derive(Clone, Default)]
pub(super) struct TraceSlot(Option<Arc<dyn TraceSink>>);

impl TraceSlot {
    pub(super) const fn noop() -> Self {
        let _ = NoopTrace;
        Self(None)
    }

    #[cfg(test)]
    pub(super) fn from_sink(sink: Arc<dyn TraceSink>) -> Self {
        Self(Some(sink))
    }
}

impl TraceSink for TraceSlot {
    fn on_open(
        &self,
        point: OpenPoint,
        runtime: &Runtime,
        captured: Option<&BTreeMap<Id, ControlClass>>,
    ) {
        if let Some(sink) = &self.0 {
            sink.on_open(point, runtime, captured);
        }
    }

    fn on_refused(&self, checkpoint: &Arc<Checkpoint>) {
        if let Some(sink) = &self.0 {
            sink.on_refused(checkpoint);
        }
    }

    fn on_point(&self, point: Point, runtime: &Runtime, gate: &Gate, receipt: Option<&Receipt>) {
        if let Some(sink) = &self.0 {
            sink.on_point(point, runtime, gate, receipt);
        }
    }

    fn on_point_inner(&self, point: Point, inner: &Inner) {
        if let Some(sink) = &self.0 {
            sink.on_point_inner(point, inner);
        }
    }

    fn on_finish(
        &self,
        point: FinishPoint,
        runtime: &Runtime,
        gate: &Gate,
        completion: &CompletionHandle,
        candidate: Option<&Completion>,
        runner_alive: bool,
    ) {
        if let Some(sink) = &self.0 {
            sink.on_finish(point, runtime, gate, completion, candidate, runner_alive);
        }
    }

    fn on_drop(&self, inner: &Inner, completion: &CompletionHandle, runner_alive: bool) {
        if let Some(sink) = &self.0 {
            sink.on_drop(inner, completion, runner_alive);
        }
    }
}

#[cfg(test)]
pub(super) struct Observation {
    pub point: Point,
    pub checkpoint: Arc<Checkpoint>,
    pub phase: GatePhase,
    pub next_ticket: u64,
    pub held: BTreeMap<Id, ControlClass>,
    pub receipt: Option<Receipt>,
}

#[cfg(test)]
pub(super) struct FinishObservation {
    pub point: FinishPoint,
    pub checkpoint: Option<Arc<Checkpoint>>,
    pub phase: GatePhase,
    pub next_ticket: u64,
    pub held: BTreeMap<Id, ControlClass>,
    pub completion: Completion,
    pub candidate: Option<Completion>,
    pub runner_alive: bool,
}

#[cfg(test)]
pub(super) struct OpenObservation {
    pub point: OpenPoint,
    pub checkpoint: Arc<Checkpoint>,
    pub captured: Option<BTreeMap<Id, ControlClass>>,
}

#[cfg(test)]
type PointObserver = Arc<Mutex<Box<dyn FnMut(Observation) + Send>>>;
#[cfg(test)]
type FinishObserver = Arc<Mutex<Box<dyn FnMut(FinishObservation) + Send>>>;
#[cfg(test)]
type OpenObserver = Arc<Mutex<Box<dyn FnMut(OpenObservation) + Send>>>;

/// Instance-local test decorator for composition trace assertions.
#[cfg(test)]
#[derive(Default)]
pub(super) struct TestTrace {
    point: Mutex<Option<PointObserver>>,
    finish: Mutex<Option<FinishObserver>>,
    open: Mutex<Option<OpenObserver>>,
}

#[cfg(test)]
impl TestTrace {
    pub(super) fn with_observer<T>(
        &self,
        observer: impl FnMut(Observation) + Send + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        struct Reset<'a>(&'a Mutex<Option<PointObserver>>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        {
            let mut slot = self.point.lock().unwrap_or_else(|e| e.into_inner());
            assert!(slot.is_none(), "nested composition observer");
            *slot = Some(Arc::new(Mutex::new(Box::new(observer))));
        }
        let _reset = Reset(&self.point);
        run()
    }

    pub(super) fn with_finish_observer<T>(
        &self,
        observer: impl FnMut(FinishObservation) + Send + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        struct Reset<'a>(&'a Mutex<Option<FinishObserver>>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        {
            let mut slot = self.finish.lock().unwrap_or_else(|e| e.into_inner());
            assert!(slot.is_none(), "nested finish observer");
            *slot = Some(Arc::new(Mutex::new(Box::new(observer))));
        }
        let _reset = Reset(&self.finish);
        run()
    }

    pub(super) fn with_open_observer<T>(
        &self,
        observer: impl FnMut(OpenObservation) + Send + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        struct Reset<'a>(&'a Mutex<Option<OpenObserver>>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        {
            let mut slot = self.open.lock().unwrap_or_else(|e| e.into_inner());
            assert!(slot.is_none(), "nested open observer");
            *slot = Some(Arc::new(Mutex::new(Box::new(observer))));
        }
        let _reset = Reset(&self.open);
        run()
    }
}

#[cfg(test)]
impl TraceSink for TestTrace {
    fn on_open(
        &self,
        point: OpenPoint,
        runtime: &Runtime,
        captured: Option<&BTreeMap<Id, ControlClass>>,
    ) {
        let observer = self.open.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(observer) = observer {
            (observer.lock().unwrap_or_else(|e| e.into_inner()))(OpenObservation {
                point,
                checkpoint: runtime.snapshot_shared().expect("observed open snapshot"),
                captured: captured.cloned(),
            });
        }
    }

    fn on_refused(&self, checkpoint: &Arc<Checkpoint>) {
        let observer = self.open.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(observer) = observer {
            (observer.lock().unwrap_or_else(|e| e.into_inner()))(OpenObservation {
                point: OpenPoint::Refused,
                checkpoint: checkpoint.clone(),
                captured: None,
            });
        }
    }

    fn on_point(&self, point: Point, runtime: &Runtime, gate: &Gate, receipt: Option<&Receipt>) {
        let observer = self.point.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(observer) = observer {
            (observer.lock().unwrap_or_else(|e| e.into_inner()))(Observation {
                point,
                checkpoint: runtime.snapshot_shared().expect("trace snapshot"),
                phase: gate.phase,
                next_ticket: gate.next_ticket,
                held: gate.held.clone(),
                receipt: receipt.cloned(),
            });
        }
    }

    fn on_point_inner(&self, point: Point, inner: &Inner) {
        let observer = self.point.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(observer) = observer {
            let (gate, _) = inner.gate_for_finish();
            (observer.lock().unwrap_or_else(|e| e.into_inner()))(Observation {
                point,
                checkpoint: inner.runtime.snapshot_shared().expect("trace snapshot"),
                phase: gate.phase,
                next_ticket: gate.next_ticket,
                held: gate.held.clone(),
                receipt: None,
            });
        }
    }

    fn on_finish(
        &self,
        point: FinishPoint,
        runtime: &Runtime,
        gate: &Gate,
        completion: &CompletionHandle,
        candidate: Option<&Completion>,
        runner_alive: bool,
    ) {
        let observer = self
            .finish
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(observer) = observer {
            (observer.lock().unwrap_or_else(|e| e.into_inner()))(FinishObservation {
                point,
                checkpoint: runtime.snapshot_shared().ok(),
                phase: gate.phase,
                next_ticket: gate.next_ticket,
                held: gate.held.clone(),
                completion: completion.read(),
                candidate: candidate.cloned(),
                runner_alive,
            });
        }
    }

    fn on_drop(&self, inner: &Inner, completion: &CompletionHandle, runner_alive: bool) {
        let observer = self
            .finish
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(observer) = observer {
            let (gate, _) = inner.gate_for_finish();
            (observer.lock().unwrap_or_else(|e| e.into_inner()))(FinishObservation {
                point: FinishPoint::Dropping,
                checkpoint: inner.runtime.snapshot_shared().ok(),
                phase: gate.phase,
                next_ticket: gate.next_ticket,
                held: gate.held.clone(),
                completion: completion.read(),
                candidate: None,
                runner_alive,
            });
        }
    }
}
