// U5.3 composition boundary. Kernel transitions are named atomic ports, not a
// second scheduler. Bounded domain/check protocol: U5_SESSION_COMPOSITION_MODEL_PLAN.
module session_composition_protocol {
  const FAULT: str
  type State = {
    stage: str, alive: bool, terminal: bool, settled: bool, outcome: str, afterClose: Set[int],
    compatible: bool, reset: bool, revision: bool, localLimits: bool,
    pending: Set[int], applied: Set[int], closed: Set[int], committed: Set[int],
    order: List[int], other: Set[int], held: Set[int], released: Set[int],
    choice: str, request: int, latest: int, selected: int,
    owners: Set[int], streams: Set[int], active: int, nextTicket: int, lastTicket: int,
    lease: bool, surface: bool, crashed: bool, reopened: bool, needsReopen: bool,
    unknown: bool, sibling: bool, cooperative: bool, cancelled: Set[int], signalled: Set[int],
    report: Set[int], reportReturned: bool, status: str, published: bool, releaseFailed: bool
  }
  type Evidence = {
    admission: {seen: bool, held: Set[int], added: Set[int], choice: str, settled: bool, neededReopen: bool},
    receipt: {seen: bool, id: int, committed: Set[int], original: int},
    dismissal: {seen: bool, captured: Set[int], removed: Set[int], failed: bool},
    hold: {seen: bool, before: Set[int], after: Set[int], committed: Set[int]},
    effect: {seen: bool, stage: str, external: bool, local: bool, config: int, expected: int,
      held: Set[int], released: Set[int], consumed: List[int], repeat: bool},
    bind: {seen: bool, localRevision: bool},
    report: {seen: bool, unknown: Set[int], shown: Set[int]},
    signal: {seen: bool, target: int, active: int, cancelled: Set[int]},
    status: {seen: bool, value: str, owners: Set[int], fenced: bool, outcome: str},
    access: {seen: bool, fenced: bool},
    name: {readyOnly:bool, preserved:bool, fenced:bool}
  }
  type NameObservation = {seen: bool, stage: str, owners: Set[int], attempted: bool, result: str,
      after: str, unchanged: bool, onlyFence: bool}
  var k: State
  var g: Evidence
  val emptyEvidence: Evidence = {
    admission: {seen:false,held:Set(),added:Set(),choice:"none",settled:true,neededReopen:false},
    receipt: {seen:false,id:-1,committed:Set(),original:-1},
    dismissal: {seen:false,captured:Set(),removed:Set(),failed:false},
    hold: {seen:false,before:Set(),after:Set(),committed:Set()},
    effect: {seen:false,stage:"none",external:false,local:true,config:0,expected:0,
      held:Set(),released:Set(),consumed:[],repeat:false},
    bind: {seen:false,localRevision:true}, report:{seen:false,unknown:Set(),shown:Set()},
    signal: {seen:false,target:-1,active:-1,cancelled:Set()},
    status: {seen:false,value:"pending",owners:Set(),fenced:false,outcome:"none"},
    access: {seen:false,fenced:false},
    name: {readyOnly:true,preserved:true,fenced:true}
  }
  val clean: State = {
    stage:"opening",alive:true,terminal:true,settled:false,outcome:"completed",afterClose:Set(),
    compatible:true,reset:false,revision:false,localLimits:false,
    pending:Set(),applied:Set(),closed:Set(),committed:Set(),order:[],other:Set(),held:Set(),released:Set(),
    choice:"none",request:-1,latest:0,selected:0,
    owners:Set(),streams:Set(),active:-1,nextTicket:0,lastTicket:-1,
    lease:true,surface:true,crashed:false,reopened:false,needsReopen:false,
    unknown:false,sibling:false,cooperative:true,cancelled:Set(),signalled:Set(),
    report:Set(),reportReturned:false,status:"pending",published:false,releaseFailed:false
  }
  def queued(s:State, mixed:bool):State = s.with("pending",Set(0,1)).with("committed",Set(0,1))
    .with("order",[0,1]).with("other",if(mixed) Set(1) else Set())
  action install(s:State):bool = all {k'=s,g'=emptyEvidence}
  action initOpenClean = install(clean)
  action initOpenHeld = install(queued(clean,false))
  action initOpenMixed = install(queued(clean,true))
  action initInterrupted = install(queued(clean,false).with("terminal",false).with("unknown",true))
  action initForeignPolicy = install(clean.with("compatible",false))
  action initChosenReset = install(clean.with("terminal",false).with("reset",true))
  // Natural starts: clean/queued compatible images, interrupted running image,
  // foreign policy, and a chosen Reset. No composition prefix precedes these six;
  // their kernel reachability is also an obligation of the real driver.
  // The remaining four seeds are whole-State checked composition prefixes.
  val ready = queued(clean,false).with("stage","ready").with("settled",true)
    .with("held",Set(0,1)).with("reportReturned",true)
  val readyUnknown = ready.with("unknown",true).with("revision",true).with("report",Set(0))
    .with("outcome","cancelled")
  action initReadyUnknown = install(readyUnknown)
  val admitted = ready.with("stage","admitted").with("request",2).with("choice","send")
    .with("revision",true).with("released",Set(0,1)).with("pending",Set(0,1,2))
    .with("committed",Set(0,1,2)).with("order",[0,1,2]).with("afterClose",Set(2))
  action initAdmissionCommitted = install(admitted)
  val unpolled = admitted.with("stage","running").with("owners",Set(0)).with("streams",Set(0))
    .with("active",0).with("nextTicket",1).with("terminal",false).with("localLimits",true)
  action initStreamUnpolled = install(unpolled)
  val finished = unpolled.with("stage","finished").with("terminal",true)
    .with("pending",Set()).with("applied",Set(0,1,2)).with("held",Set()).with("afterClose",Set())
  action initFinishedObserved = install(finished)
  // Reachable after the existing stream seed crashes and is settled at reopen.
  // The second old tool is unsettled history until successful successor start.
  val readyAfterSibling = unpolled.with("stage","ready").with("terminal",true)
    .with("outcome","cancelled").with("afterClose",Set()).with("pending",Set())
    .with("applied",Set(0,1,2)).with("held",Set()).with("released",Set())
    .with("owners",Set()).with("streams",Set()).with("active",-1)
    .with("crashed",true).with("reopened",true).with("unknown",true)
    .with("sibling",true).with("cooperative",false).with("report",Set(0)).with("reportReturned",true)
  action initReadyAfterSibling = install(readyAfterSibling)
  action init = any {initOpenClean,initOpenHeld,initOpenMixed,initInterrupted,initForeignPolicy,
    initChosenReset,initReadyUnknown,initAdmissionCommitted,initStreamUnpolled,initFinishedObserved,initReadyAfterSibling}

  action Open = all {k.alive,k.stage=="opening",
    val accepted=(k.compatible and not(k.reset)) or FAULT=="SKIP_COMPATIBILITY"
    all {k'=k.with("stage",if(accepted) "recovered" else "refused")
      .with("owners",Set()).with("streams",Set()).with("active",-1),g'=g}}
  action CaptureHeld = all {k.stage=="recovered",
    k'=k.with("held",k.pending).with("released",Set())
      .with("stage",if(k.terminal or FAULT=="SKIP_SETTLE") "reporting" else "settling")
      .with("settled",k.terminal),g'=g}
  action CommitSettleCancel(ok:bool):bool = all {k.stage=="settling",
    k'=if(ok) k.with("revision",if(FAULT=="SKIP_REVISION_INSTALL") k.revision else true)
      .with("stage","settle_claim")
      else k.with("stage",if(FAULT=="SETTLE_FAILURE_READY") "ready" else "fenced")
        .with("releaseFailed",true),g'=g}
  action ClaimSettle = all {k.stage=="settle_claim",k.owners==Set(),
    k'=k.with("owners",Set(-2)).with("stage",if(k.revision) "settle_drain" else "open_failed"),
    g'=g.with("bind",{seen:true,localRevision:k.revision})}
  action DrainSettle = all {k.stage=="settle_drain",
    k'=k.with("terminal",true).with("outcome","cancelled").with("afterClose",Set()).with("settled",true).with("stage","settle_release"),
    g'=g.with("effect",{seen:true,stage:"settle",external:FAULT=="REAL_SETTLE_CAPABILITY",
      local:k.localLimits,config:k.selected,expected:k.selected,held:k.held,
      released:k.released,consumed:[],repeat:false})}
  action ReleaseSettle = all {k.stage=="settle_release",
    k'=k.with("owners",Set()).with("stage","reporting"),g'=g}
  action ReturnOpen = all {k.stage=="reporting",
    val unknown=if(k.unknown) Set(0) else Set()
    val shown=if(FAULT=="OMIT_OPEN_REPORT") Set() else unknown
    all {k'=k.with("report",shown).with("reportReturned",true).with("stage","ready"),
    g'=g.with("report",{seen:true,unknown:unknown,shown:shown})}}
  // The Composition exists after ReturnOpen. Its synchronous transaction and
  // admission mutex are one step. Metadata itself has no protocol reader.
  pure def nameReadyOnly(observed:NameObservation):bool = not(observed.seen) or not(observed.attempted) or
    (observed.stage=="ready" and observed.owners==Set())
  pure def namePreserved(observed:NameObservation):bool = not(observed.seen) or
    (if(observed.result=="storage") observed.onlyFence else observed.unchanged)
  pure def nameFenced(observed:NameObservation):bool = not(observed.seen) or observed.result!="storage" or observed.after=="fenced"
  action WriteNameObserved(result:str, allowedAttempts:Set[bool]):bool = all {k.alive,k.surface,k.reportReturned,
    Set("ok","refuse","storage").contains(result),
    val attempted=k.stage=="ready" or FAULT=="NAME_OUTSIDE_READY"
    val outcome=if(attempted) result else "gate"
    val updated=if(outcome=="storage" and FAULT!="NAME_FAILURE_READY") k.with("stage","fenced")
      else if(outcome=="refuse" and FAULT=="NAME_REFUSAL_MUTATES") k.with("latest",1-k.latest)
      else k
    val observed: NameObservation = {seen:true,stage:k.stage,owners:k.owners,
      attempted:attempted,result:outcome,after:updated.stage,unchanged:updated==k,
      onlyFence:updated.with("stage",k.stage)==k}
    all {allowedAttempts.contains(observed.attempted), k'=updated,
      g'=g.with("name",{readyOnly:nameReadyOnly(observed),
        preserved:namePreserved(observed),fenced:nameFenced(observed)})}
  }
  action WriteName(result:str):bool = WriteNameObserved(result,Set(true,false))
  action SelectConfiguration(c:int):bool = all {Set(0,1).contains(c),k.alive,k.surface,
    k'=k.with("latest",c),g'=g}
  // The start admits a Steer. In the mixed fixture other denotes the held
  // FollowUp. Imported mail and Retry are refused by Sawyer preflight.
  action BeginStart(caller:int,choice:str):bool = all {
    Set(0,1).contains(caller),Set("none","send","drop").contains(choice),k.nextTicket<2,
    k.stage=="ready" or (FAULT=="START_WITHOUT_REOPEN" and k.stage=="needs_reopen")
      or (FAULT=="IGNORE_FENCE" and k.stage=="fenced"),
    val defaultRefusal=k.held!=Set() and choice=="none" and FAULT!="NONE_ADMITS"
    val dropRefusal=choice=="drop" and k.unknown
    val refusal=defaultRefusal or dropRefusal
    all {k'=k.with("stage",if(refusal) "ready" else "preparing").with("request",caller+2)
      .with("choice",choice).with("selected",k.latest).with("published",if(refusal) k.published else false),
    g'=g.with("access",{seen:not(refusal),fenced:k.stage=="fenced"})
  }}
  // outcome: ack, before-write refusal, committed but acknowledgement lost.
  // One commit contains all dismissals, revision installation and new admission.
  action CommitAdmission(outcome:str):bool = all {k.stage=="preparing",Set("ack","refuse","lost").contains(outcome),
    val target=if(k.choice=="drop")
      (if(FAULT=="DROP_LATE_INPUT") k.pending.union(Set(k.request)) else k.held) else Set()
    val partial=FAULT=="PARTIAL_DROP" and target.size()>1 and outcome=="refuse"
    val removed=if(partial) Set(0) else if(outcome!="refuse") target else Set()
    val added=if(outcome!="refuse" and not(k.committed.contains(k.request))) Set(k.request) else Set()
    val pending=k.pending.union(added).exclude(removed)
    val remainingHeld=if(outcome=="ack") k.held.exclude(removed) else k.held
    val order=if(added!=Set() and not(k.committed.contains(k.request))) k.order.append(k.request) else k.order
    all {k'=k.with("pending",pending).with("closed",k.closed.union(removed))
      .with("committed",k.committed.union(added)).with("order",order).with("afterClose",k.afterClose.union(added))
      .with("held",remainingHeld).with("released",if(outcome=="ack" and k.choice=="send") k.held else Set())
      .with("revision",if(outcome!="refuse" and FAULT!="SKIP_REVISION_INSTALL") true else k.revision)
      .with("stage",if(outcome=="ack") "admitted" else "fenced"),
    g'=g.with("admission",{seen:true,held:k.held,added:added,choice:k.choice,settled:k.settled,neededReopen:k.needsReopen})
      .with("dismissal",{seen:k.choice=="drop",captured:k.held,removed:removed,failed:outcome=="refuse"})
      .with("hold",{seen:true,before:k.held,after:remainingHeld,committed:if(outcome=="ack") removed else Set()})
  }}
  action DeliverReceipt = all {k.stage=="admitted" or (FAULT=="EARLY_RECEIPT" and k.stage=="preparing"),
    k'=k.with("stage","claim_start"),
    g'=g.with("receipt",{seen:true,id:k.request,committed:k.committed,original:k.request})}
  action LoseReceipt = all {k.stage=="admitted",k'=k.with("stage","needs_reopen").with("needsReopen",true),g'=g}
  action RepeatReceipt = all {k.reopened,k.committed.contains(2),k.stage=="ready",
    k'=k,g'=g.with("receipt",{seen:true,id:if(FAULT=="REMINT_LOST_RECEIPT") 3 else 2,
      committed:k.committed,original:2})}
  action ClaimStart(ok:bool):bool = all {k.stage=="claim_start",k.owners==Set(),
    val after=if(ok and FAULT=="CLAIM_RELEASES_HELD") Set() else k.held
    all {k'=k.with("owners",if(ok) Set(k.nextTicket) else Set()).with("active",if(ok) k.nextTicket else -1)
      .with("stage",if(ok) "configure" else "needs_reopen").with("needsReopen",not(ok))
      .with("nextTicket",if(ok) k.nextTicket+1 else k.nextTicket)
      .with("held",after),
    g'=g.with("hold",{seen:true,before:k.held,after:after,committed:Set()})}}
  action ConfigureSuccessor = all {k.stage=="configure",
    val blocker=if(k.unknown and k.afterClose.intersect(k.pending)==Set()) "unresolved"
      else if(k.outcome=="budget" and k.afterClose.intersect(k.pending)==Set()) "budget"
      else if(k.pending==Set()) "no_pending" else "none"
    all {k'=k.with("localLimits",if(blocker=="none") FAULT!="USE_STORED_LIMITS" else k.localLimits)
      .with("terminal",blocker!="none").with("unknown",if(blocker=="none") false else k.unknown)
      .with("sibling",if(blocker=="none" and FAULT!="INHERIT_SIBLING") false else k.sibling)
      .with("stage",if(blocker=="none") "publish" else "not_started")
      .with("status",if(blocker=="none") "pending" else blocker).with("needsReopen",blocker!="none"),g'=g}}
  action PublishStream = all {k.stage=="publish",
    k'=k.with("streams",Set(k.active))
      .with("stage",if(k.revision) "running" else "bind_failed"),
    g'=g.with("bind",{seen:true,localRevision:k.revision})}
  action Poll = all {k.stage=="running",k.pending!=Set(),
    val mixed=k.pending.intersect(k.other)
    val early=if(FAULT=="DEFER_RELEASED_FOLLOW") Set() else mixed.intersect(k.released)
    val consume=k.pending.exclude(mixed).union(early)
    val actual=k.order.foldl([], (ids,id)=>if(consume.contains(id)) ids.append(id) else ids)
    all {k'=k.with("pending",k.pending.exclude(consume)).with("applied",k.applied.union(consume))
      .with("held",k.held.exclude(consume)),
    g'=g.with("effect",{seen:true,stage:"run",external:true,local:k.localLimits,
      config:if(FAULT=="LATE_CONFIGURATION") k.latest else k.selected,expected:k.selected,
      held:k.held,released:k.released,consumed:actual,repeat:false})
      .with("hold",{seen:true,before:k.held,after:k.held.exclude(consume),committed:consume})}}
  action SecondCaller = all {k.stage=="running",
    k'=if(FAULT=="SECOND_OWNER") k.with("owners",k.owners.union(Set(1-k.active))) else k,g'=g}
  // Environment: a new tool result follows Poll and its assistant request.
  action InternalUnknown(sibling:bool,cooperative:bool):bool = all {k.stage=="running",k.pending==Set(),not(k.unknown),
    k'=k.with("unknown",true).with("sibling",sibling).with("cooperative",cooperative),g'=g}
  action CommitInternalCancel(ok:bool):bool = all {k.stage=="running",k.unknown,
    k'=if(ok) k.with("cancelled",k.cancelled.union(Set(k.active)))
      else k.with("stage","release_drop").with("releaseFailed",true).with("needsReopen",true),g'=g}
  // Fault: an erroneous host sends its cooperative signal despite failed Cancel.
  action SignalAfterFailedCancel = all {FAULT=="SIGNAL_AFTER_FAILED_CANCEL",
    k.stage=="release_drop",k.releaseFailed,k.active>=0,
    k'=k.with("signalled",k.signalled.union(Set(k.active))),
    g'=g.with("signal",{seen:true,target:k.active,active:k.active,cancelled:k.cancelled})}
  action Signal(ticket:int):bool = all {Set(0,1).contains(ticket),k.active>=0,k.stage=="running",
    (ticket==k.active or FAULT=="SIGNAL_WRONG_TICKET"),
    (k.cancelled.contains(ticket) or (FAULT=="SIGNAL_WITHOUT_CANCEL" and k.unknown)),
    val actual=if(FAULT=="SIGNAL_WRONG_TICKET") k.active else ticket
    all {k'=k.with("signalled",k.signalled.union(Set(actual))),
    g'=g.with("signal",{seen:true,target:ticket,active:k.active,cancelled:k.cancelled})}}
  // Owner::complete_and_advance commits the result and advance together. sibling
  // denotes an unsettled durable record, not an external future paused at yield.
  action SettleSibling = all {k.stage=="running",k.sibling,
    val settledSibling=k.with("sibling",false)
    all {k'=if(k.cancelled.contains(k.active)) settledSibling.with("stage","finished")
      .with("terminal",true).with("outcome","cancelled").with("afterClose",Set())
      else settledSibling,g'=g}}
  action Cooperate = all {k.cooperative,k.signalled.contains(k.active),SettleSibling}
  // A tool can ignore the signal and still complete later, also before a signal.
  action LateSiblingResult = all {not(k.cooperative),SettleSibling}
  action FinishWith(outcome:str):bool = all {k.stage=="running",k.pending==Set(),not(k.sibling),
    Set("completed","failed","budget").contains(outcome),
    not(k.unknown) or k.cancelled.contains(k.active),
    k'=k.with("stage","finished").with("terminal",true).with("afterClose",Set())
      .with("outcome",if(k.unknown) "cancelled" else outcome),g'=g}
  action Finish = FinishWith("completed")
  action EarlySuccess = all {k.stage=="finished",FAULT=="EARLY_SUCCESS",
    k'=k.with("status","completed").with("published",true),g'=g.with("status",{seen:true,value:"completed",owners:k.owners,fenced:false,outcome:k.outcome})}
  action DropStream = all {Set("running","bind_failed","finished").contains(k.stage),
    k'=k.with("stage","release_drop").with("needsReopen",true).with("status","dropped"),g'=g}
  action DropSurface = all {k.surface,k.owners!=Set(),
    k'=k.with("surface",false).with("lease",if(FAULT=="DROP_SURFACE_RELEASES_LEASE") false else k.lease),g'=g}
  action DropLastHandle = all {k.alive,not(k.surface),k.owners==Set(),k.streams==Set(),
    k'=k.with("lease",false).with("alive",false).with("stage","closed"),g'=g}
  action EarlyClear = all {k.stage=="release_drop",FAULT=="EARLY_CLEAR",
    k'=k.with("active",-1).with("stage","ready"),g'=g}
  action ReleaseOwner(ok:bool):bool = all {Set("finished","release_drop","bind_failed","open_failed","not_started").contains(k.stage),
    val status=if(k.stage=="release_drop") "dropped" else if(k.stage=="not_started") "not_started"
      else if(k.unknown) "unknown" else if(k.stage=="finished" and k.outcome=="completed") "completed" else "failed"
    all {k'=k.with("owners",Set()).with("streams",Set()).with("stage","status")
      .with("status",status).with("releaseFailed",k.releaseFailed or not(ok))
      .with("needsReopen",k.needsReopen or not(k.terminal)),g'=g}}
  action PublishCompletion = all {k.stage=="status",
    val status=if(k.releaseFailed and FAULT!="IGNORE_RELEASE_FAILURE") "storage" else k.status
    all {k'=k.with("status",status).with("published",true).with("stage","clear"),
    g'=g.with("status",{seen:true,value:status,owners:k.owners,fenced:k.releaseFailed,outcome:k.outcome})}}
  action ClearMatchingTicket = all {k.stage=="clear",
    k'=k.with("lastTicket",k.active).with("active",-1)
      .with("stage",if(k.releaseFailed) "fenced" else if(k.needsReopen) "needs_reopen" else "ready"),g'=g}
  action ClearOldTicket = all {k.lastTicket>=0,k.active>=0,k.lastTicket!=k.active,
    k'=if(FAULT=="STALE_CLEAR") k.with("active",-1) else k,g'=g}
  action NoInput = all {k.stage=="ready",k.unknown,
    k'=k.with("status","not_started").with("published",true),g'=g.with("status",{seen:true,value:"not_started",owners:k.owners,fenced:false,outcome:k.outcome})}
  action BusyStart = all {Set("running","needs_reopen","fenced").contains(k.stage),k'=k,g'=g}
  action WaitSibling = all {k.stage=="running",k.sibling,not(k.cooperative),k'=k,g'=g}
  // Release computes a candidate privately. Only PublishCompletion exposes it,
  // after the fence check; dropping Owner alone is not a publication boundary.
  action ReadCompletion = all {
    k'=k,g'=g.with("status",{seen:k.published,value:k.status,owners:k.owners,
      fenced:k.releaseFailed,outcome:k.outcome})}
  action RepeatUnknown = all {FAULT=="REEXECUTE_UNKNOWN",k.stage=="ready",k.unknown,
    k'=k,g'=g.with("effect",{seen:true,stage:"run",external:true,local:true,config:0,expected:0,
      held:Set(),released:Set(),consumed:[],repeat:true})}
  action Crash = all {k.alive,not(k.crashed),
    k'=k.with("alive",false).with("crashed",true).with("stage","closed").with("lease",false)
      .with("owners",Set()).with("streams",Set()).with("active",-1).with("held",Set())
      .with("released",Set()).with("reportReturned",false).with("report",Set()),g'=g}
  action Reopen = all {Set("closed","needs_reopen","fenced").contains(k.stage),not(k.reopened),k.owners==Set(),
    k'=k.with("alive",true).with("reopened",true).with("lease",true).with("surface",true)
      .with("stage","opening").with("settled",false).with("needsReopen",false)
      .with("held",Set()).with("released",Set()).with("report",Set()).with("reportReturned",false)
      .with("status","pending").with("published",false).with("releaseFailed",false),g'=g}

  val OneOwnerAndTicket = k.owners.size()<=1 and k.owners.forall(t=>t == -2 or t==k.active)
  val SettleBeforeAdmission = (not(g.admission.seen) or g.admission.added==Set() or g.admission.settled)
    and (not(g.effect.seen) or g.effect.stage!="settle" or not(g.effect.external))
  val ReceiptBeforeClaim = not(g.receipt.seen) or
    (g.receipt.committed.contains(g.receipt.id) and g.receipt.id==g.receipt.original)
  val CapturedHeldOnly = (not(g.admission.seen) or g.admission.added==Set() or
    (g.admission.held==Set() or g.admission.choice!="none"))
    and (not(g.dismissal.seen) or
      (g.dismissal.removed.subseteq(g.dismissal.captured) and
       (not(g.dismissal.failed) or g.dismissal.removed==Set()) and
       (g.dismissal.failed or g.dismissal.removed==g.dismissal.captured)))
  val NoImplicitRelease = (not(g.hold.seen) or g.hold.before.exclude(g.hold.after).subseteq(g.hold.committed))
    and (not(g.effect.seen) or g.effect.held.intersect(g.effect.consumed.foldl(Set(), (ids,id)=>ids.union(Set(id)))).subseteq(g.effect.released))
  val ReleasedAtFirstIntent = not(g.effect.seen) or g.effect.stage!="run" or
    g.effect.held.intersect(g.effect.released).subseteq(g.effect.consumed.foldl(Set(), (ids,id)=>ids.union(Set(id))))
  val LocalLimitsBeforeEffect = not(g.effect.seen) or g.effect.stage!="run" or g.effect.local
  val LocalRevisionBeforeBind = not(g.bind.seen) or g.bind.localRevision
  val CompatibleExecutionOnly = (k.compatible and not(k.reset)) or
    Set("opening","refused","closed").contains(k.stage)
  val CapturedConfiguration = not(g.effect.seen) or g.effect.config==g.effect.expected
  val FenceStops = not(g.access.seen) or not(g.access.fenced)
  val ReopenBeforeDistinctStart = not(g.admission.seen) or g.admission.added==Set() or not(g.admission.neededReopen)
  val UnknownDoesNotRepeat = (not(g.effect.seen) or not(g.effect.repeat)) and
    (not(g.report.seen) or g.report.unknown==g.report.shown)
  val CancelBeforeMatchingSignal = not(g.signal.seen) or
    (g.signal.target==g.signal.active and g.signal.cancelled.contains(g.signal.target))
  val LeaseOutlivesStream = (k.owners==Set() and k.streams==Set()) or k.lease
  val CompletionAfterRelease = not(g.status.seen) or
    (g.status.owners==Set() and (not(g.status.fenced) or g.status.value=="storage")
      and (g.status.value!="completed" or g.status.outcome=="completed"))
  val FreshSuccessorHasNoSibling = k.stage!="publish" or not(k.sibling)
  val NameReadyOnly = g.name.readyOnly
  val NameProjectionPreserved = g.name.preserved
  val NameFailureFences = g.name.fenced
  val Safe = ReleasedAtFirstIntent and OneOwnerAndTicket and SettleBeforeAdmission and ReceiptBeforeClaim and CapturedHeldOnly
    and NoImplicitRelease and LocalLimitsBeforeEffect and LocalRevisionBeforeBind and CompatibleExecutionOnly
    and CapturedConfiguration and FenceStops and ReopenBeforeDistinctStart and UnknownDoesNotRepeat
    and CancelBeforeMatchingSignal and LeaseOutlivesStream and CompletionAfterRelease and FreshSuccessorHasNoSibling
    and NameReadyOnly and NameProjectionPreserved and NameFailureFences

  // Distribute each nonempty finite choice over only its consuming branch.
  // The state relation is unchanged; unused Cartesian choices disappear.
  action ChooseName = {nondet result=Set("ok","refuse","storage").oneOf() WriteName(result)}
  action ChooseSettleCommit = {nondet ok=Set(false,true).oneOf() CommitSettleCancel(ok)}
  action ChooseInternalCancel = {nondet ok=Set(false,true).oneOf() CommitInternalCancel(ok)}
  action ChooseConfiguration = {nondet caller=Set(0,1).oneOf() SelectConfiguration(caller)}
  action ChooseStart = {nondet caller=Set(0,1).oneOf()
    nondet choice=Set("none","send","drop").oneOf() BeginStart(caller,choice)}
  action ChooseAdmission = {nondet outcome=Set("ack","refuse","lost").oneOf() CommitAdmission(outcome)}
  action ChooseClaim = {nondet ok=Set(false,true).oneOf() ClaimStart(ok)}
  action ChooseUnknown = {nondet sibling=Set(false,true).oneOf()
    nondet cooperative=Set(false,true).oneOf() InternalUnknown(sibling,cooperative)}
  action ChooseSignal = {nondet caller=Set(0,1).oneOf() Signal(caller)}
  action ChooseRelease = {nondet ok=Set(false,true).oneOf() ReleaseOwner(ok)}
  action step = any {Open,CaptureHeld,ChooseSettleCommit,ClaimSettle,DrainSettle,ReleaseSettle,ReturnOpen,
    ChooseName,ChooseConfiguration,ChooseStart,ChooseAdmission,DeliverReceipt,LoseReceipt,
    RepeatReceipt,ChooseClaim,ConfigureSuccessor,PublishStream,Poll,SecondCaller,
    ChooseUnknown,ChooseInternalCancel,ChooseSignal,SignalAfterFailedCancel,Cooperate,LateSiblingResult,Finish,FinishWith("failed"),FinishWith("budget"),
    EarlySuccess,DropStream,DropSurface,DropLastHandle,EarlyClear,ChooseRelease,PublishCompletion,ClearMatchingTicket,
    ClearOldTicket,NoInput,RepeatUnknown,BusyStart,WaitSibling,ReadCompletion,Crash,Reopen}
  run nameSuccessThenStartTest = initOpenClean.then(Open).then(CaptureHeld).then(ReturnOpen)
    .then(WriteNameObserved("ok",Set(true))).expect(Safe and k.stage=="ready")
    .then(BeginStart(0,"none")).then(CommitAdmission("ack")).expect(Safe and k.stage=="admitted")
  run nameRefusalThenStartTest = initOpenClean.then(Open).then(CaptureHeld).then(ReturnOpen)
    .then(WriteNameObserved("refuse",Set(true))).expect(Safe and k.stage=="ready")
    .then(BeginStart(0,"none")).then(CommitAdmission("ack")).expect(Safe and k.stage=="admitted")
  run nameStorageStopsStartTest = initOpenClean.then(Open).then(CaptureHeld).then(ReturnOpen)
    .then(WriteNameObserved("storage",Set(true))).expect(Safe and k.stage=="fenced")
    .then(BusyStart).then(WriteNameObserved("ok",Set(false))).expect(Safe and k.stage=="fenced")
  run nameRunningRefusedTest = initStreamUnpolled.then(WriteNameObserved("ok",Set(false)))
    .expect(Safe and k==unpolled)
  run nameNeedsReopenRefusedTest = initAdmissionCommitted.then(DeliverReceipt).then(ClaimStart(false))
    .then(WriteNameObserved("ok",Set(false))).expect(Safe and k.stage=="needs_reopen")
  // Natural image checks cover the entire State. Their external kernel setup
  // remains a driver obligation; these six do not claim a composition prefix.
  run setupOpenCleanTest = initOpenClean.expect(k==clean)
  run setupOpenHeldTest = initOpenHeld.expect(k==queued(clean,false))
  run setupOpenMixedTest = initOpenMixed.expect(k==queued(clean,true))
  run setupInterruptedTest = initInterrupted
    .expect(k==queued(clean,false).with("terminal",false).with("unknown",true))
  run setupForeignPolicyTest = initForeignPolicy.expect(k==clean.with("compatible",false))
  run setupChosenResetTest = initChosenReset.expect(k==clean.with("terminal",false).with("reset",true))
  run setupReadyUnknownTest = initInterrupted.then(Open).then(CaptureHeld).then(CommitSettleCancel(true))
    .then(ClaimSettle).then(DrainSettle).then(ReleaseSettle).then(ReturnOpen)
    .expect(Safe and k==readyUnknown)
  run setupAdmissionCommittedTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen)
    .then(BeginStart(0,"send")).then(CommitAdmission("ack"))
    .expect(Safe and k==admitted)
  run setupStreamUnpolledTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen)
    .then(BeginStart(0,"send")).then(CommitAdmission("ack")).then(DeliverReceipt)
    .then(ClaimStart(true)).then(ConfigureSuccessor).then(PublishStream)
    .expect(Safe and k==unpolled)
  run setupFinishedObservedTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen)
    .then(BeginStart(0,"send")).then(CommitAdmission("ack")).then(DeliverReceipt)
    .then(ClaimStart(true)).then(ConfigureSuccessor).then(PublishStream).then(Poll).then(Finish)
    .expect(Safe and k==finished)
  run failedSettleCommitRefusesReadyTest = initInterrupted.then(Open).then(CaptureHeld)
    .then(CommitSettleCancel(false)).then(BusyStart)
    .expect(Safe and k.stage=="fenced" and k.owners==Set() and not(k.settled)
      and not(k.reportReturned) and not(g.admission.seen))
  run failedInternalCancelNoSignalTest = initStreamUnpolled.then(Poll).then(InternalUnknown(true,true))
    .then(CommitInternalCancel(false)).then(ReadCompletion)
    .expect(Safe and k.stage=="release_drop" and k.signalled==Set()
      and not(k.published) and k.owners==Set(0))
  run failedInternalCancelPublishesStorageTest = initStreamUnpolled.then(Poll).then(InternalUnknown(true,true))
    .then(CommitInternalCancel(false)).then(ReleaseOwner(true)).then(PublishCompletion)
    .then(ClearMatchingTicket).then(ReadCompletion)
    .expect(Safe and k.status=="storage" and k.stage=="fenced" and k.owners==Set()
      and k.signalled==Set() and g.status.value=="storage")
  run reopenedRunDoesNotInheritSiblingTest = initStreamUnpolled.then(Poll)
    .then(InternalUnknown(true,false)).then(Crash).then(Reopen).then(Open).then(CaptureHeld)
    .then(CommitSettleCancel(true)).then(ClaimSettle).then(DrainSettle).then(ReleaseSettle)
    .then(ReturnOpen).then(BeginStart(1,"none")).then(CommitAdmission("ack")).then(DeliverReceipt)
    .then(ClaimStart(true)).then(ConfigureSuccessor).then(PublishStream).then(Poll).then(Finish)
    .expect(Safe and not(k.sibling) and k.stage=="finished")
  run droppedRunDoesNotInheritSiblingTest = initStreamUnpolled.then(Poll)
    .then(InternalUnknown(true,false)).then(DropStream).then(ReleaseOwner(true))
    .then(PublishCompletion).then(ClearMatchingTicket).then(Reopen).then(Open).then(CaptureHeld)
    .then(CommitSettleCancel(true)).then(ClaimSettle).then(DrainSettle).then(ReleaseSettle)
    .then(ReturnOpen).then(BeginStart(1,"none")).then(CommitAdmission("ack")).then(DeliverReceipt)
    .then(ClaimStart(true)).then(ConfigureSuccessor).then(PublishStream).then(Poll).then(Finish)
    .expect(Safe and not(k.sibling) and k.stage=="finished")
  run setupReadyAfterSiblingTest = initStreamUnpolled.then(Poll)
    .then(InternalUnknown(true,false)).then(Crash).then(Reopen).then(Open).then(CaptureHeld)
    .then(CommitSettleCancel(true)).then(ClaimSettle).then(DrainSettle).then(ReleaseSettle)
    .then(ReturnOpen).expect(Safe and k==readyAfterSibling)
  run openHeldTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen)
    .expect(Safe and k.held==Set(0,1))
  run sendHeldTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen)
    .then(BeginStart(0,"send")).then(CommitAdmission("ack")).then(DeliverReceipt)
    .then(ClaimStart(true)).then(ConfigureSuccessor).then(PublishStream).then(Poll)
    .expect(Safe and g.effect.consumed==[0,1,2] and k.pending==Set())
  run mixedReleaseTest = initOpenMixed.then(Open).then(CaptureHeld).then(ReturnOpen)
    .then(BeginStart(0,"send")).then(CommitAdmission("ack")).then(DeliverReceipt)
    .then(ClaimStart(true)).then(ConfigureSuccessor).then(PublishStream).then(Poll)
    .expect(Safe and g.effect.consumed==[0,1,2] and k.pending==Set())
  run defaultRefusalTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen)
    .then(BeginStart(0,"none")).expect(Safe and k.stage=="ready" and k.committed==Set(0,1))
  run dropHeldTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen)
    .then(BeginStart(0,"drop")).then(CommitAdmission("ack"))
    .expect(Safe and k.closed==Set(0,1) and k.pending==Set(2))
  run settleInterruptedTest = initInterrupted.then(Open).then(CaptureHeld).then(CommitSettleCancel(true))
    .then(ClaimSettle).then(DrainSettle).then(ReleaseSettle).then(ReturnOpen)
    .expect(Safe and k.stage=="ready" and k.unknown and k.report==Set(0) and k.pending==Set(0,1))
  run completedTest = initStreamUnpolled.then(Poll).then(Finish).then(ReleaseOwner(true))
    .then(PublishCompletion).then(ClearMatchingTicket).expect(Safe and k.status=="completed" and k.owners==Set())
  run releaseFailureTest = initFinishedObserved.then(ReleaseOwner(false)).then(PublishCompletion)
    .then(ClearMatchingTicket).expect(Safe and k.status=="storage" and k.stage=="fenced")
  run releaseFailureUnpublishedTest = initFinishedObserved.then(ReleaseOwner(false)).then(ReadCompletion)
    .expect(Safe and not(g.status.seen) and not(k.published))
  run releaseSuccessUnpublishedTest = initFinishedObserved.then(ReleaseOwner(true)).then(ReadCompletion)
    .expect(Safe and not(g.status.seen) and not(k.published))
  run releaseFailurePublishedTest = initFinishedObserved.then(ReleaseOwner(false)).then(PublishCompletion)
    .then(ReadCompletion).expect(Safe and g.status.seen and g.status.value=="storage")
  run releaseSuccessPublishedTest = initFinishedObserved.then(ReleaseOwner(true)).then(PublishCompletion)
    .then(ReadCompletion).expect(Safe and g.status.seen and g.status.value=="completed")
  run unpolledDropTest = initStreamUnpolled.then(DropStream).then(ReleaseOwner(true))
    .then(PublishCompletion).then(ClearMatchingTicket).expect(Safe and k.stage=="needs_reopen" and k.status=="dropped")
  run unknownDropRefusedTest = initReadyUnknown.then(BeginStart(0,"drop"))
    .expect(Safe and k.stage=="ready" and k.pending==Set(0,1) and k.committed==Set(0,1))
  run duplicateReceiptAfterReopenTest = initAdmissionCommitted.then(LoseReceipt).then(Reopen)
    .then(Open).then(CaptureHeld).then(ReturnOpen).then(RepeatReceipt)
    .expect(Safe and g.receipt.id==2 and k.held==Set(0,1,2))
  run failedClaimRequiresReopenTest = initAdmissionCommitted.then(DeliverReceipt).then(ClaimStart(false))
    .then(BusyStart).expect(Safe and k.stage=="needs_reopen" and k.committed==Set(0,1,2))
  run unpolledStatusNotFinishedTest = initStreamUnpolled.then(ReadCompletion)
    .expect(Safe and not(g.status.seen) and k.owners==Set(0))
  run catalogCapturedTest = initStreamUnpolled.then(SelectConfiguration(1)).then(Poll)
    .expect(Safe and g.effect.config==0 and k.latest==1)
  run surfaceDropPinsLeaseTest = initStreamUnpolled.then(DropSurface)
    .expect(Safe and k.lease and k.owners==Set(0))
  run siblingHonorsSignalTest = initStreamUnpolled.then(Poll).then(InternalUnknown(true,true))
    .then(CommitInternalCancel(true)).then(Signal(0)).then(Cooperate)
    .expect(k.terminal and k.stage=="finished" and k.outcome=="cancelled" and k.afterClose==Set())
    .then(ReleaseOwner(true))
    .then(PublishCompletion).then(ClearMatchingTicket).expect(Safe and k.status=="unknown")
  run siblingLateResultTest = initStreamUnpolled.then(Poll).then(InternalUnknown(true,false))
    .then(CommitInternalCancel(true)).then(Signal(0)).then(WaitSibling).then(LateSiblingResult)
    .expect(Safe and not(k.sibling) and k.terminal and k.stage=="finished"
      and k.outcome=="cancelled" and k.afterClose==Set())
  run siblingLateResultBeforeSignalTest = initStreamUnpolled.then(Poll).then(InternalUnknown(true,false))
    .then(CommitInternalCancel(true)).then(LateSiblingResult)
    .expect(Safe and k.signalled==Set() and k.terminal and k.stage=="finished"
      and k.outcome=="cancelled" and k.afterClose==Set())
  run siblingResultBeforeCancelTest = initStreamUnpolled.then(Poll).then(InternalUnknown(true,false))
    .then(LateSiblingResult)
    .expect(Safe and not(k.sibling) and not(k.terminal) and k.stage=="running"
      and k.outcome=="completed" and k.afterClose==Set(2))
  run siblingIgnoresSignalTest = initStreamUnpolled.then(Poll).then(InternalUnknown(true,false))
    .then(CommitInternalCancel(true)).then(Signal(0)).then(WaitSibling)
    .expect(Safe and k.stage=="running" and k.sibling and k.owners==Set(0))
  run foreignPolicyRefusedTest = initForeignPolicy.then(Open).expect(Safe and k.stage=="refused")
  run chosenResetRefusedTest = initChosenReset.then(Open).expect(Safe and k.stage=="refused")
  run noInputUnknownTest = initReadyUnknown.then(NoInput)
    .expect(Safe and k.status=="not_started" and k.owners==Set() and not(g.effect.seen))
  run failedRunStatusTest = initStreamUnpolled.then(Poll).then(FinishWith("failed"))
    .then(ReleaseOwner(true)).then(PublishCompletion).expect(Safe and k.status=="failed")
  run budgetRunStatusTest = initStreamUnpolled.then(Poll).then(FinishWith("budget"))
    .then(ReleaseOwner(true)).then(PublishCompletion).expect(Safe and k.status=="failed")
  run repeatedAppliedInputDoesNotRunTest = initFinishedObserved.then(ReleaseOwner(true))
    .then(PublishCompletion).then(ClearMatchingTicket).then(BeginStart(0,"none"))
    .then(CommitAdmission("ack")).then(DeliverReceipt).then(ClaimStart(true)).then(ConfigureSuccessor)
    .then(ReleaseOwner(true)).then(PublishCompletion)
    .expect(Safe and k.status=="not_started" and k.owners==Set())

}
module session_composition_fixed { import session_composition_protocol(FAULT="none").* }

module session_composition_second_owner {
  import session_composition_protocol(FAULT="SECOND_OWNER").*
  run counterexampleTest = initStreamUnpolled.then(SecondCaller)
    .expect(not(OneOwnerAndTicket))
}

module session_composition_early_clear {
  import session_composition_protocol(FAULT="EARLY_CLEAR").*
  run counterexampleTest = initStreamUnpolled.then(DropStream).then(EarlyClear)
    .expect(not(OneOwnerAndTicket))
}

module session_composition_stale_clear {
  import session_composition_protocol(FAULT="STALE_CLEAR").*
  run counterexampleTest = initFinishedObserved.then(ReleaseOwner(true)).then(PublishCompletion).then(ClearMatchingTicket).then(BeginStart(1,"none")).then(CommitAdmission("ack")).then(DeliverReceipt).then(ClaimStart(true)).then(ConfigureSuccessor).then(PublishStream).then(ClearOldTicket)
    .expect(not(OneOwnerAndTicket))
}

module session_composition_skip_settle {
  import session_composition_protocol(FAULT="SKIP_SETTLE").*
  run counterexampleTest = initInterrupted.then(Open).then(CaptureHeld).then(ReturnOpen).then(BeginStart(0,"send")).then(CommitAdmission("ack"))
    .expect(not(SettleBeforeAdmission))
}

module session_composition_real_settle_capability {
  import session_composition_protocol(FAULT="REAL_SETTLE_CAPABILITY").*
  run counterexampleTest = initInterrupted.then(Open).then(CaptureHeld).then(CommitSettleCancel(true)).then(ClaimSettle).then(DrainSettle)
    .expect(not(SettleBeforeAdmission))
}

module session_composition_early_receipt {
  import session_composition_protocol(FAULT="EARLY_RECEIPT").*
  run counterexampleTest = initOpenClean.then(Open).then(CaptureHeld).then(ReturnOpen).then(BeginStart(0,"none")).then(DeliverReceipt)
    .expect(not(ReceiptBeforeClaim))
}

module session_composition_remint_lost_receipt {
  import session_composition_protocol(FAULT="REMINT_LOST_RECEIPT").*
  run counterexampleTest = initAdmissionCommitted.then(LoseReceipt).then(Reopen).then(Open).then(CaptureHeld).then(ReturnOpen).then(RepeatReceipt)
    .expect(not(ReceiptBeforeClaim))
}

module session_composition_drop_late_input {
  import session_composition_protocol(FAULT="DROP_LATE_INPUT").*
  run counterexampleTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen).then(BeginStart(0,"drop")).then(CommitAdmission("ack"))
    .expect(not(CapturedHeldOnly))
}

module session_composition_defer_released_follow {
  import session_composition_protocol(FAULT="DEFER_RELEASED_FOLLOW").*
  run counterexampleTest = initOpenMixed.then(Open).then(CaptureHeld).then(ReturnOpen).then(BeginStart(0,"send")).then(CommitAdmission("ack")).then(DeliverReceipt).then(ClaimStart(true)).then(ConfigureSuccessor).then(PublishStream).then(Poll)
    .expect(not(ReleasedAtFirstIntent))
}

module session_composition_partial_drop {
  import session_composition_protocol(FAULT="PARTIAL_DROP").*
  run counterexampleTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen).then(BeginStart(0,"drop")).then(CommitAdmission("refuse"))
    .expect(not(CapturedHeldOnly))
}

module session_composition_claim_releases_held {
  import session_composition_protocol(FAULT="CLAIM_RELEASES_HELD").*
  run counterexampleTest = initAdmissionCommitted.then(DeliverReceipt).then(ClaimStart(true))
    .expect(not(NoImplicitRelease))
}

module session_composition_use_stored_limits {
  import session_composition_protocol(FAULT="USE_STORED_LIMITS").*
  run counterexampleTest = initAdmissionCommitted.then(DeliverReceipt).then(ClaimStart(true)).then(ConfigureSuccessor).then(PublishStream).then(Poll)
    .expect(not(LocalLimitsBeforeEffect))
}

module session_composition_skip_compatibility {
  import session_composition_protocol(FAULT="SKIP_COMPATIBILITY").*
  run counterexampleTest = initForeignPolicy.then(Open)
    .expect(not(CompatibleExecutionOnly))
}

module session_composition_late_configuration {
  import session_composition_protocol(FAULT="LATE_CONFIGURATION").*
  run counterexampleTest = initStreamUnpolled.then(SelectConfiguration(1)).then(Poll)
    .expect(not(CapturedConfiguration))
}

module session_composition_ignore_fence {
  import session_composition_protocol(FAULT="IGNORE_FENCE").*
  run counterexampleTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen).then(BeginStart(0,"send")).then(CommitAdmission("lost")).then(BeginStart(1,"send"))
    .expect(not(FenceStops))
}

module session_composition_reexecute_unknown {
  import session_composition_protocol(FAULT="REEXECUTE_UNKNOWN").*
  run counterexampleTest = initReadyUnknown.then(RepeatUnknown)
    .expect(not(UnknownDoesNotRepeat))
}

module session_composition_omit_open_report {
  import session_composition_protocol(FAULT="OMIT_OPEN_REPORT").*
  run counterexampleTest = initInterrupted.then(Open).then(CaptureHeld).then(CommitSettleCancel(true)).then(ClaimSettle).then(DrainSettle).then(ReleaseSettle).then(ReturnOpen)
    .expect(not(UnknownDoesNotRepeat))
}

module session_composition_drop_surface_releases_lease {
  import session_composition_protocol(FAULT="DROP_SURFACE_RELEASES_LEASE").*
  run counterexampleTest = initStreamUnpolled.then(DropSurface)
    .expect(not(LeaseOutlivesStream))
}

module session_composition_early_success {
  import session_composition_protocol(FAULT="EARLY_SUCCESS").*
  run counterexampleTest = initFinishedObserved.then(EarlySuccess)
    .expect(not(CompletionAfterRelease))
}

module session_composition_ignore_release_failure {
  import session_composition_protocol(FAULT="IGNORE_RELEASE_FAILURE").*
  run counterexampleTest = initFinishedObserved.then(ReleaseOwner(false)).then(PublishCompletion)
    .expect(not(CompletionAfterRelease))
}

module session_composition_none_admits {
  import session_composition_protocol(FAULT="NONE_ADMITS").*
  run counterexampleTest = initOpenHeld.then(Open).then(CaptureHeld).then(ReturnOpen).then(BeginStart(0,"none")).then(CommitAdmission("ack"))
    .expect(not(CapturedHeldOnly))
}

module session_composition_skip_revision_install {
  import session_composition_protocol(FAULT="SKIP_REVISION_INSTALL").*
  run counterexampleTest = initInterrupted.then(Open).then(CaptureHeld).then(CommitSettleCancel(true)).then(ClaimSettle)
    .expect(not(LocalRevisionBeforeBind))
}

module session_composition_start_without_reopen {
  import session_composition_protocol(FAULT="START_WITHOUT_REOPEN").*
  run counterexampleTest = initAdmissionCommitted.then(DeliverReceipt).then(ClaimStart(false)).then(BeginStart(1,"send")).then(CommitAdmission("ack"))
    .expect(not(ReopenBeforeDistinctStart))
}

module session_composition_signal_without_cancel {
  import session_composition_protocol(FAULT="SIGNAL_WITHOUT_CANCEL").*
  run counterexampleTest = initStreamUnpolled.then(Poll).then(InternalUnknown(false,true)).then(Signal(0))
    .expect(not(CancelBeforeMatchingSignal))
}

module session_composition_signal_wrong_ticket {
  import session_composition_protocol(FAULT="SIGNAL_WRONG_TICKET").*
  run counterexampleTest = initStreamUnpolled.then(Poll).then(InternalUnknown(false,true)).then(CommitInternalCancel(true)).then(Finish).then(ReleaseOwner(true)).then(PublishCompletion).then(ClearMatchingTicket).then(BeginStart(1,"none")).then(CommitAdmission("ack")).then(DeliverReceipt).then(ClaimStart(true)).then(ConfigureSuccessor).then(PublishStream).then(Signal(0))
    .expect(not(CancelBeforeMatchingSignal))
}

module session_composition_settle_failure_ready {
  import session_composition_protocol(FAULT="SETTLE_FAILURE_READY").*
  run counterexampleTest = initInterrupted.then(Open).then(CaptureHeld).then(CommitSettleCancel(false))
    .then(BeginStart(0,"send")).then(CommitAdmission("ack"))
    .expect(not(SettleBeforeAdmission))
}
module session_composition_signal_after_failed_cancel {
  import session_composition_protocol(FAULT="SIGNAL_AFTER_FAILED_CANCEL").*
  run counterexampleTest = initStreamUnpolled.then(Poll).then(InternalUnknown(false,true))
    .then(CommitInternalCancel(false)).then(SignalAfterFailedCancel)
    .expect(not(CancelBeforeMatchingSignal))
}

module session_composition_inherit_sibling {
  import session_composition_protocol(FAULT="INHERIT_SIBLING").*
  run counterexampleTest = initReadyAfterSibling.then(BeginStart(1,"none"))
    .then(CommitAdmission("ack")).then(DeliverReceipt).then(ClaimStart(true)).then(ConfigureSuccessor)
    .expect(not(FreshSuccessorHasNoSibling))
}

module session_composition_name_outside_ready {
  import session_composition_protocol(FAULT="NAME_OUTSIDE_READY").*
  run counterexampleTest = initStreamUnpolled.then(WriteName("ok")).expect(not(NameReadyOnly))
}

module session_composition_name_failure_ready {
  import session_composition_protocol(FAULT="NAME_FAILURE_READY").*
  run counterexampleTest = initReadyUnknown.then(WriteName("storage")).expect(not(NameFailureFences))
}

module session_composition_name_refusal_mutates {
  import session_composition_protocol(FAULT="NAME_REFUSAL_MUTATES").*
  run counterexampleTest = initReadyUnknown.then(WriteName("refuse")).expect(not(NameProjectionPreserved))
}
