// One persisted child, two competing resume callers and its parent's scan.
// 'finished' refers to the ORIGINAL invocation, whose report the parent owns.
module child_resume_protocol {
  const fault: str
  var s: { finished: bool, manager: bool, reservations: Set[int], lease: str,
           registration: str, lastScan: str, busyAtScan: bool, finishedAtScan: bool }

  action init = s' = { finished: false, manager: true, reservations: Set(),
    lease: "original", registration: "pending", lastScan: "none",
    busyAtScan: false, finishedAtScan: false }

  action FinishOriginal = all {
    s.lease == "original", s' = s.with("finished", true),
  }
  action CloseOriginal = all {
    s.lease == "original", s.finished, s' = s.with("lease", "free"),
  }
  action Reserve(caller) = all {
    s.manager, s.finished, s.lease != "original", not(s.reservations.contains(caller)),
    s' = if (s.reservations == Set() or fault == "double_reserve")
      s.with("reservations", s.reservations.union(Set(caller))) else s,
  }
  action OpenResume(ok) = all {
    s.reservations != Set(), s.lease == "free",
    s' = if (ok) s.with("lease", "resumed") else s.with("reservations", Set()),
  }
  action CloseResume = all {
    s.lease == "resumed", s' = s.with("lease", "free").with("reservations", Set()),
  }
  // The manager's handles and its in-memory list of resumable children die.
  // The OS releases the file lease. Parent reconciliation only reads the file.
  action Crash = all {
    s.manager, s' = s.with("manager", false).with("lease", "free").with("reservations", Set()),
  }
  action Scan = all {
    s.registration == "pending",
    val result = if (s.lease != "free" and fault != "read_busy") "pending"
      else if (s.finished or fault == "report_interrupted") "reported" else "retired"
    s' = s.with("registration", result).with("lastScan", result)
      .with("finishedAtScan", s.finished).with("busyAtScan", s.lease != "free"),
  }
  action step = any {
    FinishOriginal, CloseOriginal, CloseResume, Crash, Scan,
    nondet caller = Set(0, 1).oneOf()
    Reserve(caller),
    nondet ok = Set(true, false).oneOf()
    OpenResume(ok),
  }
  val ExclusiveResume = s.reservations.size() <= 1
  val ScanRequiresFreeLease = not(s.busyAtScan) or s.lastScan == "pending"
  val OriginalOutcome = s.lastScan == "none" or s.lastScan == "pending"
    or (s.finishedAtScan == (s.lastScan == "reported"))
  val Safe = ExclusiveResume and ScanRequiresFreeLease and OriginalOutcome
}

module child_resume {
  import child_resume_protocol(fault="none").*
  run killedOriginalTest = init.then(Scan).expect(s.registration == "pending")
    .then(Crash).then(Scan).expect(s.registration == "retired" and Safe)
  run killedResumeTest = init.then(FinishOriginal).then(CloseOriginal)
    .then(Reserve(0)).then(OpenResume(true)).then(Reserve(1)).expect(s.reservations == Set(0))
    .then(Scan).expect(s.registration == "pending").then(Crash).then(Scan)
    .expect(s.registration == "reported" and Safe)
  run failedOpenTest = init.then(FinishOriginal).then(CloseOriginal).then(Reserve(0))
    .then(OpenResume(false)).then(Reserve(1)).then(OpenResume(true)).then(CloseResume)
    .expect(s.lease == "free" and s.reservations == Set() and Safe)
}
module child_resume_double {
  import child_resume_protocol(fault="double_reserve").*
  run counterexampleTest = init.then(FinishOriginal).then(CloseOriginal)
    .then(Reserve(0)).then(Reserve(1)).expect(not(Safe))
}
module child_resume_busy {
  import child_resume_protocol(fault="read_busy").*
  run counterexampleTest = init.then(Scan).expect(not(Safe))
}
module child_resume_interrupted {
  import child_resume_protocol(fault="report_interrupted").*
  run counterexampleTest = init.then(Crash).then(Scan).expect(not(Safe))
}
