// Two children may finish and deliver separately or in overlapping batches.
// The current parent is 0 or 1. Fork/open changes the active parent; only the
// registered parent can receive a child. A crash loses local wake authority,
// preserving links and history. A manual prompt can fund an ordinary run.
module child_delivery_protocol {
  const fault: str
  val children = Set(0, 1)
  var parent: int
  var registered: int -> int
  var terminal: Set[int]
  var consumed: Set[int] // terminal answers already read inline by the parent
  var linked: Set[int]
  var pending: Set[int]
  var applied: Set[int]
  var held: bool
  var savedUser: Set[int]
  var live: Set[int]
  var running: bool
  var witness: { owned: bool, unique: bool, kept: bool, wake: bool, appliedOnce: bool }

  val clean = {owned:true, unique:true, kept:true, wake:true, appliedOnce:true}
  action init = all {
    parent' = 0, registered' = children.mapBy(_ => -1),
    terminal' = Set(), consumed' = Set(), linked' = Set(), pending' = Set(), applied' = Set(),
    savedUser'=Set(), live'=Set(), held' = false, running' = false, witness' = clean,
  }
  action Register(id) = all {
    registered.get(id) == -1,
    registered' = registered.set(id,parent), parent'=parent, terminal'=terminal, consumed'=consumed,
    linked'=linked, pending'=pending, applied'=applied, savedUser'=savedUser, live'=live, held'=held, running'=running, witness'=clean,
  }
  action FinishChild(id) = all {
    registered.get(id) >= 0, terminal'=terminal.union(Set(id)), consumed'=consumed,
    registered'=registered, parent'=parent, linked'=linked, pending'=pending,
    applied'=applied, savedUser'=savedUser, live'=live, held'=held, running'=running, witness'=clean,
  }
  // A paired get_subagent_result records only what its snapshot returned.
  // A status poll can complete before the child, including across a reopen.
  action ReadInline(id) = all {
    registered.get(id)==parent, not(linked.contains(id)),
    registered'=registered, parent'=parent, terminal'=terminal,
    consumed'=if(terminal.contains(id) or fault=="consume_poll") consumed.union(Set(id)) else consumed,
    linked'=linked, pending'=pending, applied'=applied, savedUser'=savedUser,
    live'=live, held'=held, running'=running, witness'=clean,
  }
  action RecordResults(batch, callback) = {
    val eligible = batch.intersect(terminal).exclude(consumed).filter(i => registered.get(i)==parent)
    val accepted = (if(fault=="wrong_parent") batch.intersect(terminal) else eligible)
      .exclude(if(fault=="duplicate") Set() else linked)
    val installed = if(fault=="lost_result") Set() else accepted
    val nextLive = if(callback or fault=="recovered_wake") live.union(installed) else live
    all {
      registered'=registered, parent'=parent, terminal'=terminal, consumed'=consumed,
      linked'=linked.union(accepted), pending'=pending.union(installed), applied'=applied,
      savedUser'=savedUser, live'=nextLive, held'=held, running'=running,
      witness'=clean.with("owned",accepted.subseteq(eligible))
        .with("wake",callback or nextLive==live)
        .with("unique",accepted.intersect(linked)==Set())
        .with("kept",eligible.exclude(linked).subseteq(installed)),
    }
  }
  action Deliver(batch) = RecordResults(batch,true)
  action RecoverResults(batch) = all { not(running), RecordResults(batch,false) }
  // 'newDelivery' distinguishes a live callback from replay of a delivery
  // receipt after reopening. An ordinary external mail has no receipt here.
  action Wake(id, newDelivery) = {
    val own = registered.get(id)==parent
    val available = own and pending.contains(id) and live.contains(id)
    val start = not(running) and (not(held) or fault=="wake_held") and
      ((newDelivery and (available or (fault=="old_receipt" and applied.contains(id) and own)))
       or (not(newDelivery) and fault=="mail_wake"))
    all {
      registered'=registered, parent'=parent, terminal'=terminal, consumed'=consumed, linked'=linked,
      pending'=pending, applied'=applied, savedUser'=savedUser, live'=live, held'=held, running'=(running or start),
      witness'=clean.with("wake",not(start) or (available and not(held) and newDelivery)),
    }
  }
  action Reserve = {
    val selected = pending.filter(i => registered.get(i)==parent)
    all {
      running, not(held), registered'=registered, parent'=parent, terminal'=terminal, consumed'=consumed, linked'=linked,
      pending'=if(fault=="double_apply") pending else pending.exclude(selected),
      applied'=applied.union(selected), savedUser'=savedUser, live'=live, held'=held, running'=running,
      witness'=clean.with("appliedOnce",selected.intersect(applied)==Set()),
    }
  }
  action Stop = all {
    registered'=registered, parent'=parent, terminal'=terminal, consumed'=consumed, linked'=linked,
    pending'=pending, applied'=applied, savedUser'=savedUser.union(Set(parent)), live'=Set(), held'=true, running'=false, witness'=clean,
  }
  action Prompt = all {
    registered'=registered, parent'=parent, terminal'=terminal, consumed'=consumed, linked'=linked,
    pending'=pending, applied'=applied, savedUser'=savedUser.exclude(Set(parent)), live'=live, held'=false, running'=true, witness'=clean,
  }
  action Open(p) = all {
    registered'=registered, parent'=p, terminal'=terminal, consumed'=consumed, linked'=linked,
    pending'=pending, applied'=applied, savedUser'=savedUser, live'=Set(), held'=savedUser.contains(p),
    running'=false, witness'=clean,
  }
  action step = any {
    nondet id=children.oneOf(); Register(id),
    nondet id=children.oneOf(); FinishChild(id),
    nondet id=children.oneOf(); ReadInline(id),
    nondet batch=Set(Set(0), Set(1), children).oneOf(); Deliver(batch),
    nondet batch=Set(Set(0), Set(1), children).oneOf(); RecoverResults(batch),
    nondet id=children.oneOf(); nondet authenticated=Bool.oneOf(); Wake(id,authenticated),
    nondet p=Set(0,1).oneOf(); Open(p),
    Reserve, Stop, Prompt,
  }
  val OnlyTerminalReadsConsume = consumed.subseteq(terminal)
  val Safe = OnlyTerminalReadsConsume and witness.owned and witness.unique and witness.kept and witness.wake and witness.appliedOnce
}
module child_delivery {
  import child_delivery_protocol(fault="none").*
  run statusPollTest = init.then(Register(0)).then(ReadInline(0)).expect(consumed==Set() and Safe)
    .then(FinishChild(0)).then(Open(0)).then(RecoverResults(children))
    .expect(pending==Set(0) and Safe)
  run terminalReadTest = init.then(Register(0)).then(FinishChild(0)).then(ReadInline(0))
    .then(ReadInline(0)).then(Open(0)).then(RecoverResults(children))
    .expect(consumed==Set(0) and pending==Set() and Safe)
  run overlapTest = init.then(Register(0)).then(Register(1)).then(FinishChild(0))
    .then(Deliver(Set(0))).then(FinishChild(1)).then(Deliver(children))
    .expect(pending==children and Safe).then(Wake(0,true)).then(Reserve)
    .expect(applied==children and pending==Set() and Safe)
  run reopenTest = init.then(Register(0)).then(FinishChild(0)).then(Deliver(Set(0)))
    .then(Open(0)).then(Wake(0,true)).expect(not(running) and Safe)
    .then(Prompt).then(Reserve).expect(applied==Set(0))
  run terminalBeforeDeliveryTest = init.then(Register(0)).then(FinishChild(0)).then(Open(0))
    .then(RecoverResults(children)).expect(pending==Set(0) and live==Set() and Safe)
    .then(RecoverResults(children)).then(Open(0)).then(RecoverResults(children))
    .then(Wake(0,true)).expect(not(running) and Safe).then(Prompt).then(Reserve)
    .expect(applied==Set(0) and pending==Set() and Safe)
  run staleParentTest = init.then(Register(0)).then(Open(1)).then(FinishChild(0)).then(Deliver(Set(0)))
    .expect(linked==Set() and Safe).then(Open(0)).then(Deliver(Set(0))).expect(linked==Set(0))
}

module child_delivery_consume_poll {
  import child_delivery_protocol(fault="consume_poll").*
  run counterexampleTest = init.then(Register(0)).then(ReadInline(0)).expect(not(Safe))
}

module child_delivery_recovered_wake {
  import child_delivery_protocol(fault="recovered_wake").*
  run counterexampleTest = init.then(Register(0)).then(FinishChild(0)).then(Open(0))
    .then(RecoverResults(children)).expect(live==Set(0) and not(Safe))
}

module child_delivery_wrong_parent {
  import child_delivery_protocol(fault="wrong_parent").*
  run counterexampleTest = init.then(Register(0)).then(Open(1)).then(FinishChild(0)).then(Deliver(Set(0))).expect(not(Safe))
}

module child_delivery_duplicate {
  import child_delivery_protocol(fault="duplicate").*
  run counterexampleTest = init.then(Register(0)).then(FinishChild(0)).then(Deliver(Set(0))).then(Deliver(Set(0))).expect(not(Safe))
}

module child_delivery_lost_result {
  import child_delivery_protocol(fault="lost_result").*
  run counterexampleTest = init.then(Register(0)).then(FinishChild(0)).then(Deliver(Set(0))).expect(not(Safe))
}

module child_delivery_wake_held {
  import child_delivery_protocol(fault="wake_held").*
  run counterexampleTest = init.then(Register(0)).then(FinishChild(0)).then(Stop).then(Deliver(Set(0))).then(Wake(0,true)).expect(not(Safe))
}

module child_delivery_old_receipt {
  import child_delivery_protocol(fault="old_receipt").*
  run counterexampleTest = init.then(Register(0)).then(FinishChild(0)).then(Deliver(Set(0))).then(Wake(0,true)).then(Reserve).then(Open(0)).then(Wake(0,true)).expect(not(Safe))
}

module child_delivery_mail_wake {
  import child_delivery_protocol(fault="mail_wake").*
  run counterexampleTest = init.then(Wake(0,false)).expect(not(Safe))
}

module child_delivery_double_apply {
  import child_delivery_protocol(fault="double_apply").*
  run counterexampleTest = init.then(Register(0)).then(FinishChild(0)).then(Deliver(Set(0))).then(Prompt).then(Reserve).then(Reserve).expect(not(Safe))
}

// Concrete writes, owner claim and model reservation of a single parent.
// Two children can be observed in the same grouped receipt.
module child_delivery_trace {
  import child_delivery_protocol(fault="none").*
  var taken: {tag:str, value:{argument:str}}
  pure def tag(name) = {tag:name, value:{argument:""}}
  action Begin = all { init, taken'=tag("Begin") }
  action First = all { Register(0), taken'=tag("First") }
  action Second = all { Register(1), taken'=tag("Second") }
  action EndFirst = all { FinishChild(0), taken'=tag("EndFirst") }
  action EndSecond = all { FinishChild(1), taken'=tag("EndSecond") }
  action ReportFirst = all { Deliver(Set(0)), taken'=tag("ReportFirst") }
  action ReportBoth = all { Deliver(children), taken'=tag("ReportBoth") }
  action Reopen = all { Open(0), taken'=tag("Reopen") }
  action Recover = all { RecoverResults(children), taken'=tag("Recover") }
  action ChildStart = all { Wake(0,true), taken'=tag("ChildStart") }
  action Explicit = all { Prompt, taken'=tag("Explicit") }
  action Request = all { Reserve, taken'=tag("Request") }
  run recoveredTest = Begin.then(First).then(EndFirst).then(Reopen).then(Recover)
    .then(Recover).then(Reopen).then(Recover).then(ChildStart).then(Explicit).then(Request)
  run groupedTest = Begin.then(First).then(Second).then(EndFirst).then(ReportFirst)
    .then(EndSecond).then(ReportBoth).then(ReportBoth).then(ChildStart).then(Request)
  run reopenedTest = Begin.then(First).then(EndFirst).then(ReportFirst).then(Reopen)
    .then(ChildStart).then(Explicit).then(Request)
}
