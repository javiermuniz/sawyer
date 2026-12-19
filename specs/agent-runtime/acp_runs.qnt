// One worker accepts two consecutive runs. Both use request ID 7.
// A concurrent standard prompt uses the distinct string ID "7".
module wire_runs {
  const fault: str
  var s: { host: bool, epoch: int, active: bool, token: int, joined: bool,
    ownerReply: str, joinReply: str, end: str, verdict: str, correct: bool }
  var taken: {tag: str, value: {arg: str}}
  pure def tag(name, arg) = {tag:name, value:{arg:arg}}
  action Begin(host: bool): bool = all {
    s' = {host:host, epoch:0, active:false, token:0, joined:false, ownerReply:"none",
      joinReply:"none", end:"none", verdict:"none", correct:true},
    taken' = tag("Begin", if (host) "host" else "editor"),
  }
  action Start = all {
    not(s.active), s.epoch < 2,
    val generation = s.epoch + 1
    val show = s.host or fault == "leak"
    s' = s.with("active",true).with("epoch",generation).with("joined",false)
      .with("token",if (not(show)) 0 else if (fault == "reuse") 1 else generation)
      .with("ownerReply","none").with("joinReply","none").with("end","none"),
    taken' = tag("Start",""),
  }
  action Join = all {
    s.active, not(s.joined),
    s' = s.with("joined",true).with("joinReply",if (fault == "early") "end_turn" else "none"),
    taken' = tag("Join",""),
  }
  action Steer(arg: str): bool = {
    // Handle 0 denotes no issued token. ID 7 is never a run token.
    val handle = if (arg == "first") 1 else if (arg == "second") 2 else 7
    val ok = s.active and (handle == s.token or (fault == "request" and handle == 7))
    val verdict = if (not(s.host)) "unsupported" else if (ok) "ok" else "stale"
    val expected = if (not(s.host)) "unsupported" else if (s.active and handle == s.epoch) "ok" else "stale"
    all {
      s' = s.with("verdict",verdict).with("correct",s.correct and verdict == expected),
      taken' = tag("Steer",arg),
    }
  }
  action Finish(end: str): bool = all {
    s.active,
    s' = s.with("active",false).with("end",end).with("ownerReply",end)
      .with("joinReply",if (s.joined and fault != "drop") end else "none"),
    taken' = tag("Finish",end),
  }
  action init = nondet host = Bool.oneOf() Begin(host)
  action step = any { Start, Join,
    nondet arg = Set("first","second","request").oneOf() Steer(arg),
    nondet end = Set("end_turn","cancelled","failed").oneOf() Finish(end),
  }
  val Safe = all {
    s.correct, s.token == (if (s.host) s.epoch else 0),
    s.ownerReply == (if (s.active) "none" else s.end),
    s.joinReply == (if (s.joined and not(s.active)) s.end else "none"),
  }
}
module acp_runs {
  import wire_runs(fault="none").*
  run successorTest = Begin(true).then(Start).then(Steer("request")).then(Steer("first")).then(Join)
    .then(Finish("end_turn")).then(Steer("first")).then(Start).then(Steer("first"))
    .then(Steer("second")).then(Join).then(Finish("cancelled")).expect(Safe)
  run failureTest = Begin(true).then(Start).then(Join).then(Finish("failed"))
    .expect(Safe and s.ownerReply == "failed" and s.joinReply == "failed")
  run editorTest = Begin(false).then(Start).then(Join).then(Steer("request"))
    .then(Finish("cancelled")).then(Start).then(Finish("end_turn")).expect(Safe)
}
module acp_runs_reuse {
  import wire_runs(fault="reuse").*
  run counterexampleTest = Begin(true).then(Start).then(Finish("end_turn")).then(Start).expect(not(Safe))
}
module acp_runs_request {
  import wire_runs(fault="request").*
  run counterexampleTest = Begin(true).then(Start).then(Steer("request")).expect(not(Safe))
}
module acp_runs_leak {
  import wire_runs(fault="leak").*
  run counterexampleTest = Begin(false).then(Start).expect(not(Safe))
}
module acp_runs_early {
  import wire_runs(fault="early").*
  run counterexampleTest = Begin(true).then(Start).then(Join).expect(not(Safe))
}
module acp_runs_drop {
  import wire_runs(fault="drop").*
  run counterexampleTest = Begin(true).then(Start).then(Join).then(Finish("cancelled")).expect(not(Safe))
}
