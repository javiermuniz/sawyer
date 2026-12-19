// Thinking represents a durable, idle-only option. Mode represents a live option for future runs.
// Both workers stay open. At most one prompt runs, with two provider requests per prompt.
module settings {
  const fault: str
  var s: { high: List[bool], saved: List[bool], chat: List[bool], reply: str, tools: int }
  var owner: int
  var snapshot: bool
  var atStart: bool
  var isolated: bool
  var admitted: bool
  var reopened: bool
  var taken: {tag: str, value: {i: int, b: bool}}
  pure def tag(name,i,b) = {tag:name, value:{i:i,b:b}}
  action Begin = all {
    s' = {high:[false,false],saved:[false,false],chat:[false,false],reply:"none",tools:-1},
    owner' = -1, snapshot' = false, atStart' = false,
    isolated' = true, admitted' = true, reopened' = true, taken' = tag("Begin",0,false),
  }
  action Think(i,b) = {
    val ok = i != owner or fault == "busy"
    val h = if (ok) s.high.replaceAt(i,b) else s.high
    val d = if (ok and fault != "save") s.saved.replaceAt(i,b) else s.saved
    all {
      s' = s.with("high",h).with("saved",d).with("reply",if (ok) "ok" else "busy"),
      admitted' = ok == (owner != i), isolated' = isolated, reopened' = reopened,
      owner' = owner, snapshot' = snapshot, atStart' = atStart, taken' = tag("Think",i,b),
    }
  }
  action Mode(i,b) = {
    val modes = if (fault == "cross") [b,b] else s.chat.replaceAt(i,b)
    all {
      s' = s.with("chat",modes), isolated' = modes.nth(1-i) == s.chat.nth(1-i),
      snapshot' = if (fault == "snapshot" and owner == i) b else snapshot,
      owner' = owner, atStart' = atStart, admitted' = admitted, reopened' = reopened, taken' = tag("Mode",i,b),
    }
  }
  action Start(i) = all {
    owner == -1, owner' = i, snapshot' = s.chat.nth(i), atStart' = s.chat.nth(i),
    s' = s, isolated' = isolated, admitted' = admitted, reopened' = reopened, taken' = tag("Start",i,false),
  }
  action Finish(i) = all {
    owner == i, owner' = -1, s' = s.with("tools",if (snapshot) 0 else 1),
    snapshot' = snapshot, atStart' = atStart, isolated' = isolated, admitted' = admitted,
    reopened' = reopened, taken' = tag("Finish",i,false),
  }
  action Reopen(i) = {
    val h = if (fault == "forget") false else s.saved.nth(i)
    val c = fault == "retain" and s.chat.nth(i)
    all {
      owner != i, owner' = owner, s' = s.with("high",s.high.replaceAt(i,h)).with("chat",s.chat.replaceAt(i,c)),
      reopened' = (not(c) and h == s.saved.nth(i)),
      snapshot' = snapshot, atStart' = atStart, isolated' = isolated, admitted' = admitted, taken' = tag("Reopen",i,false),
    }
  }
  action init = Begin
  action step = { nondet i = Set(0,1).oneOf() nondet b = Bool.oneOf()
    any { Think(i,b), Mode(i,b), Start(i), Finish(i), Reopen(i) } }
  val LocalMode = isolated
  val BusyRefusal = admitted
  val DurableChoice = s.saved == s.high
  val StableSnapshot = snapshot == atStart
  val ReopenPolicy = reopened
  val Safe = LocalMode and BusyRefusal and DurableChoice and StableSnapshot and ReopenPolicy
}
module acp_settings {
  import settings(fault="none").*
  run heldTest = Begin.then(Think(0,true)).then(Start(0)).then(Think(0,false)).then(Think(1,true))
    .then(Mode(0,true)).then(Finish(0)).then(Start(1)).then(Finish(1)).then(Start(0)).then(Finish(0)).expect(Safe)
  run reopenTest = Begin.then(Think(1,true)).then(Mode(1,true)).then(Mode(0,true)).then(Reopen(1))
    .then(Start(1)).then(Finish(1)).then(Start(0)).then(Finish(0)).then(Reopen(0)).expect(Safe)
}
module settings_cross {
  import settings(fault="cross").*
  run counterexampleTest = Begin.then(Mode(0,true)).expect(not(LocalMode))
}
module settings_busy {
  import settings(fault="busy").*
  run counterexampleTest = Begin.then(Start(1)).then(Think(1,true)).expect(not(BusyRefusal))
}
module settings_snapshot {
  import settings(fault="snapshot").*
  run counterexampleTest = Begin.then(Start(0)).then(Mode(0,true)).expect(not(StableSnapshot))
}
module settings_save {
  import settings(fault="save").*
  run counterexampleTest = Begin.then(Think(1,true)).expect(not(DurableChoice))
}
module settings_forget {
  import settings(fault="forget").*
  run counterexampleTest = Begin.then(Think(1,true)).then(Reopen(1)).expect(not(ReopenPolicy))
}
module settings_retain {
  import settings(fault="retain").*
  run counterexampleTest = Begin.then(Mode(0,true)).then(Reopen(0)).expect(not(ReopenPolicy))
}
