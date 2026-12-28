//! Branch binding trace: real Session JSONL parsing/appending/recovery, Gate,
//! Runtime admission/dismissal, and a byte filesystem with a durable prefix.
//! Lane* actions are explicitly imported environment summaries, installed as
//! checkpoint fixtures. They are not advertised as single execution transitions;
//! tests/dismissal.rs separately composes real cancel/approval/reconciliation.
use super::*;
use crate::SessionEntry;
use crate::{
    env::*,
    runtime_binding::{Gate, Identity, LaneSummary, Phase as BindingPhase},
};
use futures::executor::block_on;
use quint_connect::{quint_run, switch, Driver, Result, State, Step};
use sawyer_runtime::{
    checkpoint::*,
    protocol::*,
    store::{Runtime, Store},
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct File {
    bytes: Vec<u8>,
    stable: usize,
}
#[derive(Default)]
struct Fs {
    files: BTreeMap<PathBuf, File>,
    fault: u8,
}
#[derive(Default)]
struct Env {
    fs: Mutex<Fs>,
    leases: MemorySessionLeases,
}
#[async_trait::async_trait]
impl LegacySessionEnv for Env {
    async fn lease_session(
        &self,
        path: &Path,
    ) -> std::result::Result<Box<dyn SessionLease>, EnvError> {
        self.leases.acquire(path)
    }
    async fn sync_session(&self, path: &Path, _: &Path) -> std::result::Result<(), EnvError> {
        let mut fs = self.fs.lock().unwrap();
        let fault = std::mem::take(&mut fs.fault);
        let file = fs.files.get_mut(path).unwrap();
        if fault != 1 {
            file.stable = file.bytes.len();
        }
        if fault == 0 {
            Ok(())
        } else {
            Err(EnvError::other("unknown sync"))
        }
    }
}

#[async_trait::async_trait]
impl ExecutionEnv for Env {
    fn cwd(&self) -> &Path {
        Path::new(".")
    }
    async fn read_text_file(&self, path: &Path) -> std::result::Result<String, EnvError> {
        String::from_utf8(self.read_file(path).await?).map_err(|e| EnvError::other(e.to_string()))
    }
    async fn read_file(&self, path: &Path) -> std::result::Result<Vec<u8>, EnvError> {
        self.fs
            .lock()
            .unwrap()
            .files
            .get(path)
            .map(|f| f.bytes.clone())
            .ok_or_else(|| EnvError::not_found("file"))
    }
    async fn write_file(&self, path: &Path, bytes: &[u8]) -> std::result::Result<(), EnvError> {
        self.fs.lock().unwrap().files.insert(
            path.into(),
            File {
                bytes: bytes.into(),
                stable: 0,
            },
        );
        Ok(())
    }
    async fn append_file(&self, path: &Path, bytes: &[u8]) -> std::result::Result<(), EnvError> {
        let mut fs = self.fs.lock().unwrap();
        let fault = std::mem::take(&mut fs.fault);
        let file = fs.files.get_mut(path).unwrap();
        match fault {
            1 => {}
            3 => file.bytes.extend_from_slice(&bytes[..bytes.len() / 2]),
            _ => file.bytes.extend_from_slice(bytes),
        }
        if fault == 0 {
            Ok(())
        } else {
            Err(EnvError::other("unknown append"))
        }
    }
    async fn exists(&self, path: &Path) -> std::result::Result<bool, EnvError> {
        Ok(self.fs.lock().unwrap().files.contains_key(path))
    }
    async fn file_info(&self, _: &Path) -> std::result::Result<FileInfo, EnvError> {
        unreachable!()
    }
    async fn list_dir(&self, _: &Path) -> std::result::Result<Vec<FileInfo>, EnvError> {
        unreachable!()
    }
    async fn create_dir_all(&self, _: &Path) -> std::result::Result<(), EnvError> {
        unreachable!()
    }
    async fn remove(&self, _: &Path, _: bool) -> std::result::Result<(), EnvError> {
        unreachable!()
    }
    async fn exec(&self, _: &str, _: ExecOptions) -> std::result::Result<ExecResult, EnvError> {
        unreachable!()
    }
}
#[derive(Default)]
struct Disk {
    bytes: Vec<u8>,
    fault: u8,
}
struct Image(Arc<Mutex<Disk>>);
impl Store for Image {
    fn durability(&self) -> Durability {
        Durability::RestartSafe
    }
    fn commit(&mut self, state: &Checkpoint) -> std::result::Result<(), Error> {
        let mut d = self.0.lock().unwrap();
        let fault = std::mem::take(&mut d.fault);
        if fault != 1 {
            d.bytes = serde_json::to_vec(state).unwrap();
        }
        if fault == 0 {
            Ok(())
        } else {
            Err(Error::Storage("unknown commit".into()))
        }
    }
}
fn identity(lane: usize) -> Identity {
    Identity::new("session", (lane == 1).then_some("branch"))
}
fn marker() -> SessionEntry {
    SessionEntry::Leaf {
        id: "branch".into(),
        parent_id: None,
        timestamp: "t".into(),
        target_id: None,
    }
}
fn observed(bytes: &[u8]) -> Vec<usize> {
    bytes
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
        .filter_map(|v| match v["type"].as_str() {
            Some("session") => Some(0),
            Some("leaf") => Some(1),
            _ => None,
        })
        .collect()
}
fn control(lane: usize) -> AdmittedControl {
    AdmittedControl {
        id: Id("instruction".into()),
        lane: identity(lane).lane,
        scope: "scope".into(),
        principal: "operator".into(),
        kind: ControlKind::FollowUp(
            sawyer_runtime::protocol::Message {
                id: Id("text".into()),
                role: Role::User,
                content: vec![Content::Text("continue".into())],
                metadata: Default::default(),
            }
            .into(),
        ),
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct Admission {
    lane: usize,
    target: usize,
    synced: bool,
}
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Kernel {
    visible: Vec<usize>,
    stable: usize,
    backup: Vec<usize>,
    backup_stable: usize,
    tail: bool,
    alive: bool,
    mode: String,
    bound: usize,
    pending: BTreeSet<usize>,
    closed: BTreeSet<usize>,
    owners: BTreeSet<usize>,
    uncertain: BTreeSet<usize>,
    applied: BTreeSet<usize>,
    dismissed: BTreeSet<usize>,
    orphans: BTreeSet<usize>,
}
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ghost {
    ack: BTreeSet<usize>,
    admissions: BTreeSet<Admission>,
    closed_replies: BTreeSet<usize>,
}
#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Projection {
    #[serde(rename = "branch_binding_fixed::branch_binding_protocol::k")]
    k: Kernel,
    #[serde(rename = "branch_binding_fixed::branch_binding_protocol::g")]
    g: Ghost,
}
struct BindingDriver {
    env: Arc<Env>,
    session: Option<Session>,
    path: PathBuf,
    backup: Option<PathBuf>,
    gate: Gate,
    disks: [Arc<Mutex<Disk>>; 2],
    lanes: [Option<Runtime>; 2],
    ghost: Ghost,
    copies: u64,
}
impl Default for BindingDriver {
    fn default() -> Self {
        let env = Arc::new(Env::default());
        let path = PathBuf::from("session.jsonl");
        let mut session = block_on(Session::create(
            env.clone(),
            path.clone(),
            "cwd",
            "session",
            None,
        ))
        .unwrap();
        block_on(session.sync_binding(Path::new("."))).unwrap();
        let disks = std::array::from_fn(|_| Arc::new(Mutex::new(Disk::default())));
        let lanes = std::array::from_fn(|i| {
            let mut s =
                Checkpoint::new(identity(i).lane, "scope".into(), vec![], Limits::default());
            s.phase = Phase::Terminal(Terminal::Completed);
            Some(Runtime::open(s, Box::new(Image(disks[i].clone()))).unwrap())
        });
        let mut gate = Gate::reopen(identity(0), &[], false);
        gate.synced().unwrap();
        Self {
            env,
            session: Some(session),
            path,
            backup: None,
            gate,
            disks,
            lanes,
            ghost: Ghost::default(),
            copies: 0,
        }
    }
}
impl BindingDriver {
    fn bound(&self) -> usize {
        usize::from(self.gate.identity().marker.is_some())
    }
    fn state(&self, i: usize) -> Checkpoint {
        {
            let state: Checkpoint =
                serde_json::from_slice(&self.disks[i].lock().unwrap().bytes).unwrap();
            state.validate().unwrap();
            state
        }
    }
    fn inventory(&self) -> Vec<LaneSummary> {
        (0..2)
            .map(|i| LaneSummary::from_checkpoint(&self.state(i)))
            .collect()
    }
    fn runtime(&self, i: usize) -> &Runtime {
        self.lanes[i].as_ref().unwrap()
    }
    fn fixture(&self, i: usize, f: impl FnOnce(&mut Checkpoint)) {
        self.runtime(i)
            .transaction(|s| {
                f(s);
                Ok(())
            })
            .unwrap();
    }
    fn admit(&mut self, target: usize) -> Result {
        self.gate.admit(&identity(target).lane)?;
        let lane = self.bound();
        let receipt = self.runtime(lane).admit(control(target))?;
        anyhow::ensure!(receipt.id == Id("instruction".into()));
        self.ghost.ack.insert(lane);
        let fs = self.env.fs.lock().unwrap();
        let f = &fs.files[&self.path];
        self.ghost.admissions.insert(Admission {
            lane,
            target,
            synced: observed(&f.bytes[..f.stable]).last() == Some(&lane),
        });
        Ok(())
    }
    fn append(&mut self, outcome: u8) -> Result {
        self.env.fs.lock().unwrap().fault = match outcome {
            1 => 0,
            0 => 1,
            x => x,
        };
        let answer = block_on(self.session.as_mut().unwrap().append_entry(marker()));
        if answer.is_ok() {
            let s = self.session.as_ref().unwrap();
            self.gate
                .appended(Identity::from_entries(&s.metadata.id, &s.entries))?;
        } else {
            self.gate.fence();
        }
        Ok(())
    }
    fn sync(&mut self, outcome: u8) -> Result {
        self.env.fs.lock().unwrap().fault = match outcome {
            1 => 0,
            0 => 1,
            x => x,
        };
        if block_on(self.session.as_mut().unwrap().sync_binding(Path::new("."))).is_ok() {
            self.gate.synced()?;
        } else {
            self.gate.fence();
        }
        Ok(())
    }
    fn crash(&mut self) {
        self.session = None;
        self.lanes = [None, None];
        for file in self.env.fs.lock().unwrap().files.values_mut() {
            file.bytes.truncate(file.stable);
        }
    }
    fn reopen(&mut self) -> Result {
        self.session = None;
        self.lanes = [None, None];
        if self.env.fs.lock().unwrap().files[&self.path]
            .bytes
            .is_empty()
        {
            self.path = self.backup.take().unwrap();
        }
        let s = block_on(Session::open(self.env.clone(), self.path.clone()))?;
        for i in 0..2 {
            self.lanes[i] = Some(Runtime::open(
                self.state(i),
                Box::new(Image(self.disks[i].clone())),
            )?);
        }
        self.gate = Gate::reopen(
            Identity::from_entries(&s.metadata.id, &s.entries),
            &self.inventory(),
            s.requires_recovery_copy(),
        );
        self.session = Some(s);
        Ok(())
    }
    fn dismiss(&mut self, lane: usize, outcome: u8) -> Result {
        self.disks[lane].lock().unwrap().fault = match outcome {
            1 => 0,
            0 => 1,
            x => x,
        };
        let answer = self.runtime(lane).dismiss_control(AdmittedDismissal {
            id: Id("dismiss".into()),
            lane: identity(lane).lane,
            scope: "scope".into(),
            principal: "operator".into(),
            control: Id("instruction".into()),
            reason: "explicit branch recovery".into(),
        });
        self.disks[lane].lock().unwrap().fault = 0; // duplicate may make no commit
        match answer {
            Ok(receipt) => {
                anyhow::ensure!(receipt.receipt.closed);
                self.ghost.closed_replies.insert(lane);
            }
            Err(Error::Storage(_)) => self.gate.fence(),
            Err(e) => return Err(e.into()),
        };
        Ok(())
    }
    fn uncertain(&self) {
        let lane = self.bound();
        self.fixture(lane, |s| {
            if s.tools.is_empty() {
                let op = OperationId {
                    lane: s.lane.clone(),
                    owner: 1,
                    run: s.run,
                    sequence: 1,
                };
                let call = Call {
                    id: Id("tool".into()),
                    name: "write".into(),
                    arguments: Arguments::Complete(serde_json::json!({})),
                    metadata: Default::default(),
                };
                let dispatch = Dispatch {
                    operation: op.clone(),
                    grant: Grant {
                        host: Default::default(),
                        authorization: op.clone(),
                        run: s.run,
                        round: 1,
                        epoch: s.epoch,
                        scope: s.scope.clone(),
                        policy_revision: s.policy_revision.clone(),
                        call: call.clone(),
                        effect: EffectClass::NonIdempotent,
                        parallel: false,
                    },
                };
                s.tools.push(ToolRecord {
                    round: 1,
                    epoch: s.epoch,
                    call,
                    state: ToolState::Uncertain {
                        dispatch,
                        reason: "environment outcome".into(),
                    },
                    authorization: Some(op.clone()),
                    execution: Some(op),
                    paired: false,
                    held: None,
                });
            } else {
                let t = &mut s.tools[0];
                let dispatch = match &t.state {
                    ToolState::Uncertain { dispatch, .. } => dispatch.clone(),
                    _ => {
                        // Reuse the imported operation; no tool is dispatched by this fixture.
                        Dispatch {
                            operation: t.execution.clone().unwrap(),
                            grant: Grant {
                                host: Default::default(),
                                authorization: t.authorization.clone().unwrap(),
                                run: s.run,
                                round: 1,
                                epoch: s.epoch,
                                scope: s.scope.clone(),
                                policy_revision: s.policy_revision.clone(),
                                call: t.call.clone(),
                                effect: EffectClass::NonIdempotent,
                                parallel: false,
                            },
                        }
                    }
                };
                t.state = ToolState::Uncertain {
                    dispatch,
                    reason: "environment outcome".into(),
                };
            }
        });
    }
    fn reconcile(&self, lane: usize) -> Result {
        let s = self.state(lane);
        let ToolState::Uncertain { dispatch, .. } = &s.tools[0].state else {
            anyhow::bail!("uncertain")
        };
        self.runtime(lane).transaction(|s| {
            s.reconcile(
                dispatch,
                ToolOutcome::Completed {
                    value: serde_json::json!("known"),
                    error: false,
                    terminate: false,
                },
            )
        })?;
        Ok(())
    }
}
impl State<BindingDriver> for Projection {
    fn from_driver(d: &BindingDriver) -> Result<Self> {
        let fs = d.env.fs.lock().unwrap();
        let file = &fs.files[&d.path];
        let backup = d.backup.as_ref().map(|p| &fs.files[p]);
        let mut k = Kernel {
            visible: observed(&file.bytes),
            stable: observed(&file.bytes[..file.stable]).len(),
            backup: backup.map(|f| observed(&f.bytes)).unwrap_or_default(),
            backup_stable: backup
                .map(|f| observed(&f.bytes[..f.stable]).len())
                .unwrap_or_default(),
            tail: !file.bytes.is_empty() && !file.bytes.ends_with(b"\n"),
            alive: d.session.is_some(),
            mode: String::new(),
            bound: d.bound(),
            pending: BTreeSet::new(),
            closed: BTreeSet::new(),
            owners: BTreeSet::new(),
            uncertain: BTreeSet::new(),
            applied: BTreeSet::new(),
            dismissed: BTreeSet::new(),
            orphans: BTreeSet::new(),
        };
        k.mode = if !k.alive {
            "closed"
        } else {
            match d.gate.phase() {
                BindingPhase::Ready => "ready",
                BindingPhase::Branch => "branch",
                BindingPhase::Sync => "sync",
                BindingPhase::Fenced => "fenced",
                BindingPhase::Recovery => "recovery",
                BindingPhase::Conflict(_) => "conflict",
            }
        }
        .into();
        for i in 0..2 {
            let s = d.state(i);
            let summary = LaneSummary::from_checkpoint(&s);
            if summary.pending {
                k.pending.insert(i);
            }
            if summary.terminal {
                k.closed.insert(i);
            }
            if k.alive && summary.owner {
                k.owners.insert(i);
            }
            if summary.unresolved {
                k.uncertain.insert(i);
            }
            if s.controls.iter().any(|c| c.applied) {
                k.applied.insert(i);
            }
            if s.events
                .iter()
                .any(|e| matches!(e.kind, EventKind::ControlDismissed(_)))
            {
                k.dismissed.insert(i);
            }
            if d.gate.conflicts().contains(&identity(i).lane) {
                k.orphans.insert(i);
            }
        }
        Ok(Self {
            k,
            g: Ghost {
                ack: d.ghost.ack.clone(),
                admissions: d.ghost.admissions.clone(),
                closed_replies: d.ghost.closed_replies.clone(),
            },
        })
    }
}
impl Driver for BindingDriver {
    type State = Projection;
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            init=>*self=Self::default(),
            initFresh=>{*self=Self::default();self.env.fs.lock().unwrap().files.get_mut(&self.path).unwrap().stable=0;self.gate=Gate::reopen(identity(0),&[],false);},
            Admit(target:usize)=>self.admit(target)?,
            LaneOpen=>{let lane=self.bound();self.fixture(lane,|s|{s.owner_active=true;s.phase=Phase::Ready;});},
            LaneApply=>{let lane=self.bound();self.fixture(lane,|s|{for i in 0..s.controls.len(){s.controls[i].applied=true;}});},
            LaneClose=>{let lane=self.bound();self.fixture(lane,|s|{s.owner_active=false;s.phase=Phase::Terminal(Terminal::Completed);});},
            LaneUncertain=>self.uncertain(),
            Reconcile=>self.reconcile(self.bound())?,
            ResumeOwner=>{let lane=self.bound();self.fixture(lane,|s|s.owner_active=true);},
            BeginBranch=>self.gate.begin_branch(&LaneSummary::from_checkpoint(&self.state(self.bound())))?,
            Append(outcome:u8)=>self.append(outcome)?,
            Sync(outcome:u8)=>self.sync(outcome)?,
            Crash=>self.crash(),
            Reopen=>self.reopen()?,
            ForeignAppend=>{let mut fs=self.env.fs.lock().unwrap();let f=fs.files.get_mut(&self.path).unwrap();f.bytes.extend_from_slice(&serde_json::to_vec(&marker())?);f.bytes.push(b'\n');f.stable=f.bytes.len();},
            CancelOld(lane:usize)=>self.fixture(lane,|s|s.phase=Phase::Terminal(Terminal::Cancelled)),
            ReconcileOld(lane:usize)=>self.reconcile(lane)?,
            DismissOld(lane:usize,outcome:u8)=>self.dismiss(lane,outcome)?,
            RefreshInventory=>{let inventory=self.inventory();self.gate.refresh_inventory(&inventory,self.session.as_ref().unwrap().requires_recovery_copy())?;},
            TornRuntimeAppend=>{self.env.fs.lock().unwrap().files.get_mut(&self.path).unwrap().bytes.extend_from_slice(b"{\"type\":");self.gate.fence();},
            RecoverCopy=>{self.copies+=1;let path=PathBuf::from(format!("copy-{}.jsonl",self.copies));block_on(self.session.as_mut().unwrap().recover_to(&path))?;self.backup=Some(self.path.clone());self.path=path;self.gate.copied_recovery()?;}
        })
    }
}
#[quint_run(
    spec = "../../specs/agent-runtime/branch_binding.qnt",
    main = "branch_binding_fixed",
    max_samples = 256,
    max_steps = 40
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_branch_binding() -> impl Driver {
    BindingDriver::default()
}

#[quint_run(
    spec = "../../specs/agent-runtime/branch_binding.qnt",
    main = "branch_binding_fixed",
    init = "initFresh",
    max_samples = 256,
    max_steps = 40
)]
#[ignore = "needs the quint CLI; run by ci.yml"]
fn quint_branch_binding_fresh() -> impl Driver {
    BindingDriver::default()
}

fn answer(content: Vec<Content>) -> ModelResult {
    ModelResult {
        message: sawyer_runtime::protocol::Message {
            id: Id("answer".into()),
            role: Role::Assistant,
            content,
            metadata: Default::default(),
        },
        truncated: false,
        usage: serde_json::json!({}),
    }
}

#[test]
fn completed_real_lane_can_branch_sync_and_admit_on_its_successor_binding() {
    let mut d = BindingDriver::default();
    d.admit(0).unwrap();
    let mut owner = d.runtime(0).claim().unwrap();
    assert!(owner.start_successor().unwrap());
    let Effect::Model { operation, .. } = owner.advance().unwrap() else {
        panic!("model")
    };
    d.runtime(0)
        .transaction(|s| {
            s.model_result(&operation, answer(vec![Content::Text("completed".into())]))
        })
        .unwrap();
    assert_eq!(
        owner.advance().unwrap(),
        Effect::Finished(Terminal::Completed)
    );
    drop(owner);
    let old = d.state(0);
    assert!(old.controls[0].applied);
    d.gate
        .begin_branch(&LaneSummary::from_checkpoint(&old))
        .unwrap();
    d.append(1).unwrap();
    assert!(d.gate.admit(&identity(1).lane).is_err());
    d.sync(1).unwrap();
    d.admit(1).unwrap();
    let new = d.state(1);
    assert_eq!(new.controls.len(), 1);
    assert!(!new.controls[0].applied);
    assert_eq!(d.state(0), old);
    d.crash();
    d.reopen().unwrap();
    assert_eq!(d.gate.phase(), &BindingPhase::Sync);
    assert!(d.state(1).controls.iter().any(|c| !c.closed && !c.applied));
}

#[test]
fn real_old_lane_cancel_reconcile_dismiss_and_new_binding_admit_preserve_effects() {
    let mut d = BindingDriver::default();
    d.lanes[0] = None;
    d.lanes[0] = Some(
        Runtime::open(
            Checkpoint::new(identity(0).lane, "scope".into(), vec![], Limits::default()),
            Box::new(Image(d.disks[0].clone())),
        )
        .unwrap(),
    );
    let owner = d.runtime(0).claim().unwrap();
    let Effect::Model { operation, .. } = owner.advance().unwrap() else {
        panic!("model")
    };
    let call = Call {
        id: Id("write".into()),
        name: "write".into(),
        arguments: Arguments::Complete(serde_json::json!({})),
        metadata: Default::default(),
    };
    d.runtime(0)
        .transaction(|s| s.model_result(&operation, answer(vec![Content::ToolCall(call)])))
        .unwrap();
    let Effect::Authorize {
        operation,
        policy_revision,
        run,
        round,
        epoch,
        scope,
        call,
    } = owner.advance().unwrap()
    else {
        panic!("authorize")
    };
    d.runtime(0)
        .transaction(|s| {
            s.authorize(Grant {
                host: Default::default(),
                authorization: operation,
                policy_revision,
                run,
                round,
                epoch,
                scope,
                call,
                effect: EffectClass::NonIdempotent,
                parallel: false,
            })
        })
        .unwrap();
    let Effect::Execute(dispatch) = owner.advance().unwrap() else {
        panic!("dispatch")
    };
    // This deterministic outside world survives the owner and lane handles.
    let world = BTreeMap::from([(dispatch.operation.clone(), "completed effect")]);
    d.admit(0).unwrap();
    drop(owner);
    d.crash();
    // Simulate an older host using the real Session writer, without the new gate.
    let mut legacy = block_on(Session::open(d.env.clone(), d.path.clone())).unwrap();
    block_on(legacy.append_entry(marker())).unwrap();
    block_on(legacy.sync_binding(Path::new("."))).unwrap();
    drop(legacy);
    d.reopen().unwrap();
    assert!(matches!(d.gate.phase(), BindingPhase::Conflict(_)));
    assert!(d.gate.admit(&identity(1).lane).is_err());
    let before = d.state(0);
    let mut cancel = control(0);
    cancel.id = Id("cancel".into());
    cancel.kind = ControlKind::Cancel;
    d.runtime(0).admit(cancel).unwrap();
    let owner = d.runtime(0).claim().unwrap();
    assert_eq!(
        owner.advance().unwrap(),
        Effect::Finished(Terminal::Cancelled)
    );
    drop(owner);
    let after = d.state(0);
    assert!(after.events[before.events.len()..]
        .iter()
        .all(|event| !matches!(
            event.kind,
            EventKind::ModelIntent { .. }
                | EventKind::ToolIntent { .. }
                | EventKind::AuthorizationIntent { .. }
        )));
    assert!(matches!(after.tools[0].state, ToolState::Uncertain { .. }));
    d.runtime(0)
        .transaction(|s| {
            s.reconcile(
                &dispatch,
                ToolOutcome::Completed {
                    value: serde_json::json!(world[&dispatch.operation]),
                    error: false,
                    terminate: false,
                },
            )
        })
        .unwrap();
    d.dismiss(0, 1).unwrap();
    d.gate.refresh_inventory(&d.inventory(), false).unwrap();
    assert_eq!(d.gate.phase(), &BindingPhase::Sync);
    d.sync(1).unwrap();
    d.admit(1).unwrap();
    let settled = d.state(0);
    assert_eq!(settled.dispatched, 1);
    assert_eq!(world.len(), 1);
    assert!(settled.controls[0].closed);
    assert!(!settled.controls[0].applied);
    assert_eq!(settled.controls[0].kind, control(0).kind);
    assert_eq!(d.state(1).controls.len(), 1);
    assert_eq!(settled.run, before.run);
}
