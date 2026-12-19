// IDs 0 and 1 represent 7 and "7". IDs 2 and 3 are distinct strings.
// A client can reuse an ID once its reply arrives. It cannot reuse an outstanding ID.
module acp_worker_protocol {
  const fault: str
  pure val ids = Set(0, 1, 2, 3)
  pure val workers = Set(0, 1)
  pure val empty = [0, 0, 0, 0]
  // Phase: absent, open, closing. Owner: free, forwarded (1+w), close (3+w).
  // Output: none, worker reply, worker failure, close success, unavailable.
  var s: {phase: List[int], owner: List[int], output: List[int], valid: bool}
  action init = s' = {phase: [0, 0], owner: empty, output: empty, valid: true}

  action act(tag: str, w: int, k: int): bool = {
    val open = tag == "Open"
    val forward = tag == "Forward"
    val close = tag == "Close"
    val reply = tag == "Reply"
    val exit = tag == "Exit" or tag == "Crash"
    val stale = tag == "OldReply" or tag == "OldExit"
    val p = s.phase[w]
    val accepts = (open or (forward and p == 1) or (close and p != 0))
    val end = exit or (fault == "stale" and tag == "OldExit")
    def emit(i: int): int = {
      val hit = i == k or (fault == "alias" and i < 2 and k < 2)
      if ((reply or (fault == "stale" and tag == "OldReply")) and hit and s.owner[i] == 1+w) 1
      else if (end and fault != "flush" and (s.owner[i] == 1+w or (fault == "cross" and s.owner[i] == 2-w))) 2
      else if (end and s.owner[i] == 3+w) (if (tag == "Crash" and fault != "status") 2 else 3)
      else if (i == k and forward and p != 1) 4
      else if (i == k and close and p == 0) 3
      else 0
    }
    val emitted = [emit(0), emit(1), emit(2), emit(3)]
    def keep(i: int): int = if (emitted[i] != 0 and not(fault == "retain" and reply)) 0
      else if (i == k and accepts and not(fault == "repeat" and close and p == 2))
        (if (close) 3+w else 1+w) else s.owner[i]
    val owned = [keep(0), keep(1), keep(2), keep(3)]
    // Check each obligation independently of the router's selected reply or owner.
    val valid = ids.forall(i => {
      val before = s.owner[i]
      if (exit and before == 1+w) owned[i] == 0 and emitted[i] == 2
      else if (exit and before == 3+w) owned[i] == 0 and emitted[i] == (if (tag == "Crash") 2 else 3)
      else if (i == k and reply and before == 1+w) owned[i] == 0 and emitted[i] == 1
      else if (i == k and (open or forward or close)) {
        if (forward and p != 1) owned[i] == 0 and emitted[i] == 4
        else if (close and p == 0) owned[i] == 0 and emitted[i] == 3
        else owned[i] == (if (close) 3+w else 1+w) and emitted[i] == 0
      } else owned[i] == before and emitted[i] == 0
    })
    all {
      not(open or forward or close) or s.owner[k] == 0,
      not(open) or p == 0,
      s' = {phase: s.phase.replaceAt(w, if (end) 0 else if (open) 1 else if (close and p != 0) 2 else p),
        owner: owned, output: emitted, valid: s.valid and valid and (not(stale and end) or p == 0)},
    }
  }
  val Safe = s.valid and workers.forall(w => ids.forall(i =>
    (s.owner[i] != 3+w or s.phase[w] == 2) and (s.owner[i] != 1+w or s.phase[w] != 0)))
  action step = {
    nondet w = workers.oneOf()
    any {
      nondet tag = Set("Open", "Forward", "Close", "Reply", "OldReply").oneOf()
      nondet k = ids.oneOf() act(tag,w,k),
      nondet tag = Set("Exit", "Crash", "OldExit").oneOf() act(tag,w,0),
    }
  }
}
module acp_workers {
  import acp_worker_protocol(fault="none").*
}
module acp_workers_flush {
  import acp_worker_protocol(fault="flush").*
  run counterexampleTest = init.then(act("Open",0,0)).then(act("Close",0,1)).then(act("Exit",0,0)).expect(not(Safe))
}
module acp_workers_alias {
  import acp_worker_protocol(fault="alias").*
  run counterexampleTest = init.then(act("Open",0,0)).then(act("Reply",0,1)).expect(not(Safe))
}
module acp_workers_cross {
  import acp_worker_protocol(fault="cross").*
  run counterexampleTest = init.then(act("Open",1,1)).then(act("Open",0,0)).then(act("Crash",0,0)).expect(not(Safe))
}
module acp_workers_retain {
  import acp_worker_protocol(fault="retain").*
  run counterexampleTest = init.then(act("Open",0,0)).then(act("Reply",0,0)).expect(not(Safe))
}
module acp_workers_repeat {
  import acp_worker_protocol(fault="repeat").*
  run counterexampleTest = init.then(act("Open",0,0)).then(act("Close",0,1)).then(act("Close",0,2)).expect(not(Safe))
}
module acp_workers_status {
  import acp_worker_protocol(fault="status").*
  run counterexampleTest = init.then(act("Open",0,0)).then(act("Close",0,1)).then(act("Crash",0,0)).expect(not(Safe))
}
module acp_workers_stale {
  import acp_worker_protocol(fault="stale").*
  run counterexampleTest = init.then(act("Open",0,0)).then(act("Exit",0,0)).then(act("Open",0,0))
    .then(act("OldReply",0,0)).expect(not(Safe))
}
module acp_workers_trace {
  import acp_worker_protocol(fault="none").*
  var taken: {tag: str, value: {w: int, k: int}}
  action Begin = all {init, taken' = {tag:"Begin", value:{w:0,k:0}}}
  action A(tag: str, w: int, k: int): bool = all {act(tag,w,k), taken' = {tag:tag,value:{w:w,k:k}}}
  run concurrentTest = Begin.then(A("Open",0,0)).then(A("Reply",0,0)).then(A("Open",1,1))
    .then(A("Forward",0,0)).then(A("Close",0,2)).then(A("Close",0,3)).then(A("Reply",0,0))
    .then(A("Forward",0,0)).then(A("Exit",0,0)).then(A("Close",0,2)).then(A("Reply",1,1)).expect(Safe)
  run bothClosingTest = Begin.then(A("Open",0,0)).then(A("Open",1,1))
    .then(A("Close",0,2)).then(A("Close",1,3)).then(A("Exit",0,0)).then(A("OldExit",0,0))
    .then(A("Reply",1,1)).then(A("Crash",1,0)).expect(Safe)
  run crashTest = Begin.then(A("Open",0,0)).then(A("Forward",0,1)).then(A("Close",0,2))
    .then(A("Close",0,3)).then(A("Crash",0,0)).then(A("OldExit",0,0)).then(A("Close",0,0)).expect(Safe)
  run reopenTest = Begin.then(A("Open",0,0)).then(A("Open",1,1)).then(A("Reply",1,0)).then(A("Crash",0,0))
    .then(A("Open",0,0)).then(A("OldReply",0,0)).then(A("OldExit",0,0)).then(A("Reply",0,1))
    .then(A("Reply",0,0)).then(A("Reply",0,0)).then(A("Forward",1,0)).then(A("Reply",1,0))
    .then(A("Reply",1,1)).expect(Safe)
}
