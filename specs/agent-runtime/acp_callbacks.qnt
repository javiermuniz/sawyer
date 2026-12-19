// Two workers reuse the same provider call ID. Each wait has a separate wire ticket.
// Tickets 0 and 1 belong to worker 0. Ticket 2 belongs to worker 1.
module acp_callback_protocol {
  const fault: str
  pure val tickets = Set(0, 1, 2)
  pure val workers = Set(0, 1)
  pure def owner(k: int): int = if (k == 2) 1 else 0
  pure def each(f: int => int): List[int] = [f(0), f(1), f(2)]
  // Results: 0 absent, 1 waiting, 2 allowed, 3 denied, 4 future dropped.
  var s: {phase: List[str], issued: List[int], emitted: List[int], wire: List[int],
          local: List[int], result: List[int], expected: List[int], valid: bool}
  pure val empty = [0, 0, 0]
  action init = s' = {phase: ["live", "live"], issued: empty, emitted: empty, wire: empty,
    local: empty, result: empty, expected: empty, valid: true}

  action register(k: int): bool = all {
    s.result[k] == 0, s.phase[owner(k)] != "closed",
    s' = s.with("result", s.result.replaceAt(k, 1)).with("expected", s.expected.replaceAt(k, 1)),
  }
  // An approval can be queued before cancellation and read after cancellation.
  action publish(k: int): bool = all {
    s.result[k] != 0, s.issued[k] == 0,
    val live = s.phase[owner(k)] == "live"
    val show = live and s.result[k] == 1
    s' = s.with("issued", s.issued.replaceAt(k, 1))
          .with("emitted", s.emitted.replaceAt(k, if (show) 1 else 0))
          .with("wire", s.wire.replaceAt(k, if (show) owner(k) + 1 else 0))
          .with("local", s.local.replaceAt(k, if (show) 1 else 0))
          .with("result", s.result.replaceAt(k, if (not(live) and s.result[k] == 1) 3 else s.result[k]))
          .with("expected", s.expected.replaceAt(k, if (not(live) and s.expected[k] == 1) 3 else s.expected[k])),
  }
  action abandon(k: int): bool = all {
    s.result[k] == 1, s' = s.with("result", s.result.replaceAt(k, 4)).with("expected", s.expected.replaceAt(k, 4)),
  }
  action stop(w: int, how: str): bool = all {
    s.phase[w] == "live" or (s.phase[w] == "cancel" and how == "closed"),
    s' = s.with("phase", s.phase.replaceAt(w, how))
          .with("expected", each(i => if (owner(i) == w and s.expected[i] == 1) 3 else s.expected[i]))
          .with("result", each(i => if (owner(i) == w and s.result[i] == 1 and fault != how) 3 else s.result[i]))
          .with("local", each(i => if (owner(i) == w) 0 else s.local[i]))
          .with("wire", each(i => if (owner(i) == w and how == "closed") 0 else s.wire[i])),
  }
  action restart(w: int): bool = all {
    s.phase[w] != "live", not(tickets.exists(i => owner(i) == w and s.result[i] == 1)),
    s' = s.with("phase", s.phase.replaceAt(w, "live")),
  }
  // A reply carries a wire ticket, not a trusted session ID. Ticket 3 is unrelated.
  action reply(k: int, choice: str): bool = {
    val route = if (k == 3) 0 else s.wire[k]
    val local = if (k == 3) 0 else s.local[k]
    val wrong = if (k == 2) 0 else 2
    val dst = if (route == 0) -1 else if (fault == "cross" and s.result[wrong] == 1) wrong
      else if (local == 0) -1 else if (fault == "alias" and k == 0 and s.result[1] == 1) 1 else k
    val received = if (dst < 0) false else s.result[dst] == 1
    val allow = choice == "allow" or (fault == "error" and choice == "error")
    // The oracle uses the original ticket and wait, not the route selected above.
    val owed = if (k == 3) false else s.expected[k] == 1 and s.emitted[k] == 1 and s.phase[owner(k)] == "live"
    s' = s.with("wire", each(i => if (k == i) 0 else s.wire[i]))
          .with("local", each(i => if (k == i and route != 0) 0 else s.local[i]))
          .with("result", each(i => if (received and i == dst) (if (allow) 2 else 3) else s.result[i]))
          .with("expected", each(i => if (owed and i == k) (if (choice == "allow") 2 else 3) else s.expected[i]))
          .with("valid", s.valid and received == owed and (not(received) or (dst == k and allow == (choice == "allow"))))
  }
  val Safe = s.valid and s.result == s.expected and tickets.forall(k => s.result[k] != 2 or s.emitted[k] == 1)
  action step = any {
    nondet k = tickets.oneOf() register(k),
    nondet k = tickets.oneOf() publish(k),
    nondet k = tickets.oneOf() abandon(k),
    nondet w = workers.oneOf() nondet how = Set("cancel", "closed").oneOf() stop(w, how),
    nondet w = workers.oneOf() restart(w),
    nondet k = Set(0,1,2,3).oneOf() nondet choice = Set("allow","deny","error").oneOf() reply(k,choice),
  }
}
module acp_callbacks {
  import acp_callback_protocol(fault="none").*
}
module acp_callbacks_alias {
  import acp_callback_protocol(fault="alias").*
  run counterexampleTest = init.then(register(0)).then(publish(0)).then(abandon(0))
    .then(register(1)).then(publish(1)).then(reply(0,"allow")).expect(not(Safe))
}
module acp_callbacks_cross {
  import acp_callback_protocol(fault="cross").*
  run counterexampleTest = init.then(register(0)).then(publish(0)).then(register(2))
    .then(publish(2)).then(reply(0,"allow")).expect(not(Safe))
}
module acp_callbacks_error {
  import acp_callback_protocol(fault="error").*
  run counterexampleTest = init.then(register(0)).then(publish(0)).then(reply(0,"error")).expect(not(Safe))
}
module acp_callbacks_cancel {
  import acp_callback_protocol(fault="cancel").*
  run counterexampleTest = init.then(register(0)).then(publish(0)).then(stop(0,"cancel")).expect(not(Safe))
}
module acp_callbacks_closed {
  import acp_callback_protocol(fault="closed").*
  run counterexampleTest = init.then(register(0)).then(publish(0)).then(stop(0,"closed")).expect(not(Safe))
}
module acp_callbacks_trace {
  import acp_callback_protocol(fault="none").*
  var taken: {tag: str, value: {k: int, arg: str}}
  pure def mark(tag: str, k: int, arg: str): {tag: str, value: {k: int, arg: str}} = {tag: tag, value: {k: k, arg: arg}}
  action Begin = all { init, taken' = mark("Begin",0,"") }
  action Register(k: int): bool = all {register(k), taken' = mark("Register",k,"")}
  action Publish(k: int): bool = all {publish(k), taken' = mark("Publish",k,"")}
  action Abandon(k: int): bool = all {abandon(k), taken' = mark("Abandon",k,"")}
  action Stop(k: int, arg: str): bool = all {stop(k,arg), taken' = mark("Stop",k,arg)}
  action Restart(k: int): bool = all {restart(k), taken' = mark("Restart",k,"")}
  action Reply(k: int, arg: str): bool = all {reply(k,arg), taken' = mark("Reply",k,arg)}
  run crossTest = Begin.then(Register(0)).then(Publish(0)).then(Register(2)).then(Publish(2))
    .then(Reply(3,"allow")).then(Reply(2,"deny")).then(Reply(2,"allow")).then(Reply(0,"allow")).expect(Safe)
  run aliasTest = Begin.then(Register(0)).then(Publish(0)).then(Abandon(0)).then(Register(1))
    .then(Publish(1)).then(Reply(0,"allow")).then(Reply(1,"allow")).expect(Safe)
  run cancelTest = Begin.then(Register(0)).then(Publish(0)).then(Register(2)).then(Publish(2))
    .then(Stop(0,"cancel")).then(Restart(0)).then(Register(1)).then(Publish(1))
    .then(Reply(0,"allow")).then(Reply(1,"error")).then(Reply(2,"allow")).expect(Safe)
  run closeTest = Begin.then(Register(0)).then(Publish(0)).then(Stop(0,"closed")).then(Restart(0))
    .then(Register(1)).then(Publish(1)).then(Reply(0,"allow")).then(Reply(1,"allow")).expect(Safe)
  run queuedTest = Begin.then(Register(0)).then(Stop(0,"cancel")).then(Register(1))
    .then(Publish(1)).then(Restart(0)).then(Publish(0)).then(Reply(1,"allow")).expect(Safe)
}
