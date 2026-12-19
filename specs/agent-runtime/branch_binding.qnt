// Host binding protocol. Each lane's atomic admission/effect/close contract is
// supplied by lane.qnt/effects.qnt; this model checks reachability across the
// session marker, sync, branch gate and restart. A session-wide writer lease
// and stable session identity across recovery copies are assumptions.
module branch_binding_protocol {
  const ADMIT_UNSYNCED: bool
  const BRANCH_WITH_PENDING: bool
  const RELEASE_GATE_EARLY: bool
  const IGNORE_TARGET: bool
  const DROP_SOURCE: bool
  const IGNORE_INVENTORY: bool
  const EARLY_DISMISS_ACK: bool
  type State = {visible:List[int],stable:int,backup:List[int],backupStable:int,tail:bool,alive:bool,mode:str,bound:int,
    pending:Set[int],closed:Set[int],owners:Set[int],uncertain:Set[int],applied:Set[int],dismissed:Set[int],orphans:Set[int]}
  type Admission = {lane:int,target:int,synced:bool}
  type Ghost = {ack:Set[int],admissions:Set[Admission],closedReplies:Set[int]}
  var k:State
  var g:Ghost
  pure def derived(log:List[int]):int = log.nth(log.length()-1)
  pure def recoverable(s:State):List[int] = if(s.visible.length()>0) s.visible else s.backup
  pure def otherWork(s:State,lane:int):Set[int] = s.pending.union(s.uncertain).union(Set(0,1).exclude(s.closed)).exclude(Set(lane))
  pure def stableBinding(s:State):bool = s.stable>0 and derived(s.visible.slice(0,s.stable))==s.bound
  pure val EMPTY:State = {visible:[0],stable:1,backup:[],backupStable:0,tail:false,alive:true,mode:"ready",bound:0,
    pending:Set(),closed:Set(0,1),owners:Set(),uncertain:Set(),applied:Set(),dismissed:Set(),orphans:Set()}
  action init = all {k'=EMPTY,g'={ack:Set(),admissions:Set(),closedReplies:Set()}}
  action initFresh = all {k'=EMPTY.with("stable",0).with("mode","sync"),g'={ack:Set(),admissions:Set(),closedReplies:Set()}}
  // The target is part of the control identity. A retry aimed at the previous
  // lane is rejected, not silently retargeted to the new branch.
  action Admit(target:int):bool = all {
    k.alive,not(k.tail),k.mode=="ready" or (ADMIT_UNSYNCED and k.mode=="sync"),
    target==k.bound or IGNORE_TARGET,
    k'=k.with("pending",if(k.applied.contains(k.bound) or k.dismissed.contains(k.bound)) k.pending else k.pending.union(Set(k.bound))),
    g'=g.with("ack",g.ack.union(Set(k.bound))).with("admissions",g.admissions.union(Set({lane:k.bound,target:target,synced:stableBinding(k)})))
  }
  // Lane environment actions summarize the already-verified lane contract.
  // A trace must drive the binding gate from real checkpoint summaries; these
  // are not a replacement model of model/tool execution.
  action LaneOpen = all {k.alive,k.mode=="ready",k.pending.contains(k.bound),
    (k.owners.size()==0),k'=k.with("owners",Set(k.bound)).with("closed",k.closed.exclude(Set(k.bound))),g'=g}
  action LaneApply = all {k.alive,k.owners.contains(k.bound),k.pending.contains(k.bound),
    k'=k.with("pending",k.pending.exclude(Set(k.bound))).with("applied",k.applied.union(Set(k.bound))),g'=g}
  action LaneClose = all {k.alive,k.owners.contains(k.bound),not(k.pending.contains(k.bound)),
    k'=k.with("owners",Set()).with("closed",k.closed.union(Set(k.bound))),g'=g}
  action LaneUncertain = all {k.alive,k.owners.contains(k.bound),
    k'=k.with("uncertain",k.uncertain.union(Set(k.bound))),g'=g}
  action Reconcile = all {k.alive,k.uncertain.contains(k.bound),k'=k.with("uncertain",k.uncertain.exclude(Set(k.bound))),g'=g}
  action ResumeOwner = all {k.alive,k.mode=="ready",not(k.closed.contains(k.bound)),(k.owners.size()==0),
    k'=k.with("owners",Set(k.bound)),g'=g}
  action BeginBranch = all {k.alive,k.mode=="ready",k.bound==0,k.visible.length()==1,
    k.closed.contains(0),(k.owners.size()==0),(k.uncertain.size()==0),
    not(k.pending.contains(0)) or BRANCH_WITH_PENDING,
    k'=k.with("mode",if(RELEASE_GATE_EARLY) "unguarded-branch" else "branch"),g'=g}
  // The broken early-release implementation lets admission slip into the old
  // lane after its quiescence check, while the branch append is still pending.
  action AdmitDuringBranch = all {k.alive,k.mode=="unguarded-branch",
    k'=k.with("pending",k.pending.union(Set(0))),
    g'=g.with("ack",g.ack.union(Set(0))).with("admissions",g.admissions.union(Set({lane:0,target:0,synced:true})))}
  // 0: fails before bytes, 1: complete answer, 2: complete bytes/lost answer,
  // 3: torn append. None implies a stable branch marker before Sync.
  action Append(outcome:int):bool = all {k.alive,Set("branch","unguarded-branch").contains(k.mode),
    k'=k.with("visible",if(Set(1,2).contains(outcome)) k.visible.append(1) else k.visible)
      .with("bound",if(outcome==1) 1 else k.bound)
      .with("tail",outcome==3).with("mode",if(outcome==1) "sync" else "fenced"),g'=g}
  // File and containing-directory sync is the pre-admission durability barrier.
  // 0: fails before durability, 1: succeeds, 2: durable but answer lost.
  action Sync(outcome:int):bool = all {Set(0,1,2).contains(outcome),k.alive,k.mode=="sync",not(k.tail),
    k'=k.with("stable",if(outcome!=0) k.visible.length() else k.stable)
      .with("mode",if(outcome==1) "ready" else "fenced"),g'=g}
  action Crash = all {k.alive,
    k'=k.with("visible",k.visible.slice(0,k.stable)).with("tail",false).with("alive",false)
      .with("backup",k.backup.slice(0,k.backupStable)).with("owners",Set()).with("mode","closed"),g'=g}
  // A failed create with no durable header is not a resumable session. Since
  // no receipt was allowed, refusing it loses no acknowledged control.
  // An older binary can write after this process exits without knowing our
  // branch gate. Inventory all checkpoints under stable session identity.
  action ForeignAppend = all {not(k.alive),k.visible==[0],
    k'=k.with("visible",[0,1]).with("stable",2),g'=g}
  action Reopen = {
    val log=recoverable(k)
    val stable=if(k.visible.length()>0) k.stable else k.backupStable
    val orphans=otherWork(k,derived(log))
    all {not(k.alive) or k.mode=="fenced",log.length()>0,
      k'=k.with("alive",true).with("visible",log).with("stable",stable).with("bound",derived(log)).with("owners",Set())
        // Once the original becomes the current file, do not retain a second
        // abstract copy of that same name: later appends change the original.
        .with("backup",if(k.visible.length()==0) [] else k.backup)
        .with("backupStable",if(k.visible.length()==0) 0 else k.backupStable)
        .with("orphans",if(IGNORE_INVENTORY) Set() else orphans)
        .with("mode",if(not(IGNORE_INVENTORY) and orphans.size()>0) "conflict"
          else if(k.tail) "recovery" else "sync"),g'=g}
  }
  // Explicit operator recovery only. Cancel closes the old lane through its
  // own kernel; it never starts a model/tool and retains uncertain outcomes.
  action CancelOld(lane:int):bool = all {k.alive,k.mode=="conflict",k.orphans.contains(lane),
    not(k.closed.contains(lane)),not(k.owners.contains(lane)),
    k'=k.with("closed",k.closed.union(Set(lane))),g'=g}
  action ReconcileOld(lane:int):bool = all {k.alive,k.mode=="conflict",k.orphans.contains(lane),
    k.uncertain.contains(lane),k'=k.with("uncertain",k.uncertain.exclude(Set(lane))),g'=g}
  // One audited dismissal identity per lane in this model. Pure Rust properties
  // additionally check payload/provenance preservation and conflicting repeats.
  // 0 fails before write; 1 commits and replies; 2 commits with an unknown answer.
  action DismissOld(lane:int,outcome:int):bool = {
    val repeated=k.dismissed.contains(lane)
    val saved=repeated or outcome!=0
    all {Set(0,1,2).contains(outcome),k.alive,k.mode!="fenced",lane!=k.bound,
      repeated or (k.mode=="conflict" and k.pending.contains(lane)),
      k.closed.contains(lane),not(k.owners.contains(lane)),not(k.uncertain.contains(lane)),not(k.applied.contains(lane)),
      k'=k.with("pending",if(saved) k.pending.exclude(Set(lane)) else k.pending)
        .with("dismissed",if(saved) k.dismissed.union(Set(lane)) else k.dismissed)
        .with("mode",if(not(repeated) and outcome!=1) "fenced" else k.mode),
      g'=g.with("closedReplies",if(repeated or outcome==1 or EARLY_DISMISS_ACK) g.closedReplies.union(Set(lane)) else g.closedReplies)}
  }
  action RefreshInventory = {
    val orphans=otherWork(k,k.bound)
    all {k.alive,k.mode=="conflict",
      k'=k.with("orphans",orphans).with("mode",if(orphans.size()>0) "conflict" else if(k.tail) "recovery" else "sync"),g'=g}
  }
  // Copy only the valid prefix to a fresh filename, keeping session identity.
  // Its own header/marker needs sync before any new admission.
  action TornRuntimeAppend = all {k.alive,k.mode=="ready",not(k.tail),
    k'=k.with("tail",true).with("mode","fenced"),g'=g}
  action RecoverCopy = all {k.alive,k.mode=="recovery",k.tail,
    k'=k.with("backup",if(DROP_SOURCE) [] else k.visible).with("backupStable",if(DROP_SOURCE) 0 else k.stable).with("tail",false).with("stable",0).with("mode","sync"),g'=g}
  action step = {
    nondet target = Set(0,1).oneOf()
    nondet lane = Set(0,1).oneOf()
    nondet outcome = Set(0,1,2,3).oneOf()
    any {Admit(target),LaneOpen,LaneApply,LaneClose,LaneUncertain,Reconcile,ResumeOwner,
      BeginBranch,AdmitDuringBranch,Append(outcome),Sync(outcome),Crash,Reopen,RecoverCopy,
      TornRuntimeAppend,ForeignAppend,CancelOld(lane),ReconcileOld(lane),
      DismissOld(lane,outcome),RefreshInventory}
  }
  val AcknowledgedReachable = g.ack.forall(lane=>
    k.dismissed.contains(lane) or (k.applied.contains(lane) and k.closed.contains(lane)) or
    (recoverable(k).length()>0 and
      (derived(recoverable(k))==lane or not(k.alive) or (Set("conflict","fenced").contains(k.mode) and k.orphans.contains(lane)))
      and (k.pending.contains(lane) or k.applied.contains(lane))))
  val OneActiveLane = Set(0,1).exclude(k.closed).union(k.owners).union(k.uncertain).size()<=1
  val NoHiddenWork = not(k.alive) or otherWork(k,k.bound).size()==0 or
    (Set("conflict","fenced").contains(k.mode) and otherWork(k,k.bound).subseteq(k.orphans))
  val DurableAdmission = g.admissions.forall(a=>a.synced)
  val NoRetarget = g.admissions.forall(a=>a.lane==a.target)
  val ClosedReceiptDurable = g.closedReplies.subseteq(k.dismissed)
  val DismissalNeverApplied = k.dismissed.intersect(k.applied).size()==0
  val Safe = AcknowledgedReachable and OneActiveLane and DurableAdmission and NoRetarget and NoHiddenWork and ClosedReceiptDurable and DismissalNeverApplied
  run syncedBranchTest = init.then(BeginBranch).then(Append(1)).then(Sync(1)).then(Admit(1)).then(Crash).then(Reopen).expect(Safe)
  run createSyncTest = initFresh.then(Sync(1)).then(Admit(0)).then(Crash).then(Reopen).expect(Safe)
  run completeUnknownTest = init.then(BeginBranch).then(Append(2)).then(Reopen).then(Sync(1)).then(Admit(1)).then(Crash).then(Reopen).expect(Safe)
  run lostSyncAnswerTest = init.then(BeginBranch).then(Append(1)).then(Sync(2)).then(Reopen).then(Sync(1)).then(Admit(1)).then(Crash).then(Reopen).expect(Safe)
  run tornCopyTest = init.then(BeginBranch).then(Append(3)).then(Reopen).then(RecoverCopy).then(Sync(1)).then(Admit(0)).then(Crash).then(Reopen).expect(Safe)
  run recoveryCopyCrashTest = init.then(Admit(0)).then(TornRuntimeAppend).then(Reopen).then(RecoverCopy).then(Crash).then(Reopen).expect(Safe)
  run foreignPendingTest = init.then(Admit(0)).then(Crash).then(ForeignAppend).then(Reopen).expect(Safe and k.mode=="conflict" and k.orphans==Set(0))
  run foreignUncertainTest = init.then(Admit(0)).then(LaneOpen).then(LaneApply).then(LaneUncertain).then(LaneClose).then(Crash).then(ForeignAppend).then(Reopen).expect(Safe and k.mode=="conflict")
  run foreignQuiescentTest = init.then(Admit(0)).then(LaneOpen).then(LaneApply).then(LaneClose).then(Crash).then(ForeignAppend).then(Reopen).then(Sync(1)).then(Admit(1)).expect(Safe and k.mode=="ready")
  run explicitDismissalTest = init.then(Admit(0)).then(Crash).then(ForeignAppend).then(Reopen).then(DismissOld(0,1)).then(RefreshInventory).then(Sync(1)).then(Admit(1)).expect(Safe and k.dismissed==Set(0))
  run unknownDismissalTest = init.then(Admit(0)).then(Crash).then(ForeignAppend).then(Reopen).then(DismissOld(0,2)).then(Crash).then(Reopen).then(Sync(1)).then(DismissOld(0,1)).expect(Safe and g.closedReplies==Set(0))
  run failedDismissalTest = init.then(Admit(0)).then(Crash).then(ForeignAppend).then(Reopen).then(DismissOld(0,0)).then(Crash).then(Reopen).expect(Safe and k.mode=="conflict" and k.pending==Set(0))
  run cancelPriorRunTest = init.then(Admit(0)).then(LaneOpen).then(LaneUncertain).then(Crash).then(ForeignAppend).then(Reopen).then(CancelOld(0)).then(ReconcileOld(0)).then(DismissOld(0,1)).then(RefreshInventory).then(Sync(1)).then(Admit(1)).expect(Safe and k.owners.size()==0)
  run reopenWithoutSyncTest = init.then(BeginBranch).then(Append(2)).then(Reopen).expect(k.mode=="sync")
  run fallbackThenForeignAppendTest = init.then(TornRuntimeAppend).then(Reopen).then(RecoverCopy).then(Crash).then(Reopen).then(Sync(1)).then(Crash).then(ForeignAppend).expect(Safe and k.backup==[])
  run priorAppliedTest = init.then(Admit(0)).then(LaneOpen).then(LaneApply).then(LaneClose).then(BeginBranch).then(Append(1)).then(Sync(1)).then(Admit(1)).expect(Safe)
}
module branch_binding_fixed { import branch_binding_protocol(ADMIT_UNSYNCED=false,BRANCH_WITH_PENDING=false,RELEASE_GATE_EARLY=false,IGNORE_TARGET=false,DROP_SOURCE=false,IGNORE_INVENTORY=false,EARLY_DISMISS_ACK=false).* }
module branch_binding_unsynced {
  import branch_binding_protocol(ADMIT_UNSYNCED=true,BRANCH_WITH_PENDING=false,RELEASE_GATE_EARLY=false,IGNORE_TARGET=false,DROP_SOURCE=false,IGNORE_INVENTORY=false,EARLY_DISMISS_ACK=false).*
  run lostBranchTest = init.then(BeginBranch).then(Append(1)).then(Admit(1)).then(Crash).then(Reopen).expect(not(DurableAdmission))
  run unsyncedReopenTest = init.then(BeginBranch).then(Append(2)).then(Reopen).then(Admit(1)).expect(not(DurableAdmission))
  run lostCreateTest = initFresh.then(Admit(0)).then(Crash).expect(not(AcknowledgedReachable))
}
module branch_binding_pending {
  import branch_binding_protocol(ADMIT_UNSYNCED=false,BRANCH_WITH_PENDING=true,RELEASE_GATE_EARLY=false,IGNORE_TARGET=false,DROP_SOURCE=false,IGNORE_INVENTORY=false,EARLY_DISMISS_ACK=false).*
  run pendingTest = init.then(Admit(0)).then(BeginBranch).then(Append(1)).then(Sync(1)).expect(not(AcknowledgedReachable))
}
module branch_binding_unguarded {
  import branch_binding_protocol(ADMIT_UNSYNCED=false,BRANCH_WITH_PENDING=false,RELEASE_GATE_EARLY=true,IGNORE_TARGET=false,DROP_SOURCE=false,IGNORE_INVENTORY=false,EARLY_DISMISS_ACK=false).*
  run gateTest = init.then(BeginBranch).then(AdmitDuringBranch).then(Append(1)).then(Sync(1)).expect(not(AcknowledgedReachable))
}
module branch_binding_retarget {
  import branch_binding_protocol(ADMIT_UNSYNCED=false,BRANCH_WITH_PENDING=false,RELEASE_GATE_EARLY=false,IGNORE_TARGET=true,DROP_SOURCE=false,IGNORE_INVENTORY=false,EARLY_DISMISS_ACK=false).*
  run staleTargetTest = init.then(BeginBranch).then(Append(1)).then(Sync(1)).then(Admit(0)).expect(not(NoRetarget))
}

module branch_binding_drop_source {
  import branch_binding_protocol(ADMIT_UNSYNCED=false,BRANCH_WITH_PENDING=false,RELEASE_GATE_EARLY=false,IGNORE_TARGET=false,DROP_SOURCE=true,IGNORE_INVENTORY=false,EARLY_DISMISS_ACK=false).*
  run lostRecoverySourceTest = init.then(Admit(0)).then(TornRuntimeAppend).then(Reopen).then(RecoverCopy).then(Crash).expect(not(AcknowledgedReachable))
}

module branch_binding_ignore_inventory {
  import branch_binding_protocol(ADMIT_UNSYNCED=false,BRANCH_WITH_PENDING=false,RELEASE_GATE_EARLY=false,IGNORE_TARGET=false,DROP_SOURCE=false,IGNORE_INVENTORY=true,EARLY_DISMISS_ACK=false).*
  run hiddenPendingTest = init.then(Admit(0)).then(Crash).then(ForeignAppend).then(Reopen).expect(not(AcknowledgedReachable))
  run hiddenUncertainTest = init.then(Admit(0)).then(LaneOpen).then(LaneApply).then(LaneUncertain).then(LaneClose).then(Crash).then(ForeignAppend).then(Reopen).expect(not(NoHiddenWork))
}

module branch_binding_early_dismissal {
  import branch_binding_protocol(ADMIT_UNSYNCED=false,BRANCH_WITH_PENDING=false,RELEASE_GATE_EARLY=false,IGNORE_TARGET=false,DROP_SOURCE=false,IGNORE_INVENTORY=false,EARLY_DISMISS_ACK=true).*
  run earlyDismissalTest = init.then(Admit(0)).then(Crash).then(ForeignAppend).then(Reopen).then(DismissOld(0,0)).expect(not(ClosedReceiptDurable))
}
