// One workspace has a source and one fresh destination. Only the source worker writes the source.
// A host seeds one completed turn and one saved follow-up before either client opens the source.
// Each provider request succeeds without tools. There are no failures, concurrent prompts, or compactions.
// Histories contain user text only. The driver also checks assistant replay and provider request order.
module history_wire {
  const fault: str
  var s: {host: bool, phase: int, source: List[str], captured: List[str], child: List[str],
    held: List[str], queued: List[str], capturedPending: int, childPending: int, sourcePending: int, later: bool, replay: List[str], expectedReplay: List[str], calls: int,
    refusalClean: bool, refused: bool, choice: str, rounds: List[List[str]]}
  var taken: {tag: str, value: {arg: str}}
  pure def tag(name,arg) = {tag:name,value:{arg:arg}}
  pure val seed = List("seed")
  pure def first(choice) = if (choice == "send") seed.concat(List("held","next")) else seed.append("next")
  action Begin(host: bool): bool = all {
    s' = {host:host,phase:0,source:seed,captured:List(),child:List(),held:List("held"),queued:List(),capturedPending:0,childPending:0,sourcePending:1,later:false,
      replay:List(),expectedReplay:List(),calls:1,refusalClean:true,refused:false,choice:"",rounds:List()},
    taken' = tag("Begin",if(host) "host" else "editor"),
  }
  action Open(method: str): bool = all {
    s.phase == 0,
    s' = s.with("phase",1).with("expectedReplay",if(method == "load") s.source else List())
      .with("replay",if ((method == "load") != (fault == "replay")) s.source else List()),
    taken' = tag("Open",method),
  }
  action Capture = all { s.phase == 1, s' = s.with("phase",2).with("captured",s.source).with("capturedPending",s.sourcePending), taken' = tag("Capture","") }
  action Queue = all { s.phase == 2, s.host, not(s.later), s' = s.with("later",true).with("queued",List("later")).with("sourcePending",s.sourcePending + 1), taken' = tag("Queue","") }
  action Install = all { s.phase >= 2, s.phase <= 4, s.child == List(),
    s' = s.with("child",if (fault == "reread") s.source else s.captured)
      .with("childPending",if (fault == "inherit") s.capturedPending else 0), taken' = tag("Install",""),
  }
  action Refuse(meta: str): bool = all { s.phase == 2, meta == "none" or not(s.host),
    val leak = fault == "meta" and meta != "none"
    s' = s.with("phase",3).with("refused",not(leak)).with("refusalClean",fault != "save")
      .with("calls",if(leak or fault == "call") s.calls + 1 else s.calls), taken' = tag("Refuse",meta),
  }
  // Hosts choose through metadata. Editors choose through an ordinary slash command.
  action Choose(choice: str): bool = all { s.phase == 3,
    val send = (choice == "send") != (fault == "swap")
    val batch = s.source.concat(if(send) s.held else List()).append("next")
    val follow = s.queued != List() and fault != "loseLater"
    val last = if(follow) batch.concat(s.queued) else batch
    s' = s.with("phase",4).with("held",List()).with("queued",List()).with("sourcePending",0).with("choice",choice).with("source",last)
      .with("rounds",if(follow) List(batch,last) else List(batch)).with("calls",s.calls + (if(follow) 2 else 1)),
    taken' = tag("Choose",choice),
  }
  action Child = all { s.phase == 4, s.child != List(),
    s' = s.with("phase",5).with("child",s.child.append("child")).with("calls",s.calls + 1), taken' = tag("Child",""),
  }
  action init = nondet host = Bool.oneOf() Begin(host)
  action step = any { nondet m = Set("load","resume").oneOf() Open(m), Capture, Queue, Install,
    nondet m = Set("none","send","drop").oneOf() Refuse(m), nondet c = Set("send","drop").oneOf() Choose(c), Child,
    all { s.phase == 5, s' = s, taken' = taken },
  }
  val Safe = all { s.replay == s.expectedReplay, s.childPending == 0, s.refusalClean,
    s.sourcePending == s.held.length() + s.queued.length(),
    s.rounds == (if(s.phase < 4) List() else if(s.later) List(first(s.choice),s.source) else List(first(s.choice))),
    s.sourcePending == (if(s.phase >= 4) 0 else if(s.later) 2 else 1),
    s.refused == (s.phase >= 3), s.child == List() or s.child == (if (s.phase == 5) seed.append("child") else seed),
    s.calls == (if(s.phase < 4) 1 else 2 + (if(s.later) 1 else 0) + (if(s.phase == 5) 1 else 0)),
    s.source == (if(s.phase < 4) seed else if(s.later) first(s.choice).append("later") else first(s.choice)),
  }
}
module acp_history {
  import history_wire(fault="none").*
  run hostSendTest = Begin(true).then(Open("load")).then(Capture).then(Queue).then(Refuse("none"))
    .then(Choose("send")).then(Install).then(Child).expect(Safe)
  run hostDropTest = Begin(true).then(Open("resume")).then(Capture).then(Install).then(Queue).then(Refuse("none"))
    .then(Choose("drop")).then(Child).expect(Safe)
  run editorSendTest = Begin(false).then(Open("resume")).then(Capture).then(Install).then(Refuse("drop"))
    .then(Choose("send")).then(Child).expect(Safe)
  run editorDropTest = Begin(false).then(Open("load")).then(Capture).then(Refuse("send"))
    .then(Choose("drop")).then(Install).then(Child).expect(Safe)
}
module acp_history_reread {
  import history_wire(fault="reread").*
  run counterexampleTest = Begin(true).then(Open("resume")).then(Capture).then(Refuse("none")).then(Choose("send")).then(Install).expect(not(Safe))
}
module acp_history_inherit {
  import history_wire(fault="inherit").*
  run counterexampleTest = Begin(true).then(Open("load")).then(Capture).then(Install).expect(not(Safe))
}
module acp_history_replay {
  import history_wire(fault="replay").*
  run counterexampleTest = Begin(false).then(Open("resume")).expect(not(Safe))
}
module acp_history_meta {
  import history_wire(fault="meta").*
  run counterexampleTest = Begin(false).then(Open("load")).then(Capture).then(Refuse("send")).expect(not(Safe))
}
module acp_history_save {
  import history_wire(fault="save").*
  run counterexampleTest = Begin(true).then(Open("load")).then(Capture).then(Refuse("none")).expect(not(Safe))
}
module acp_history_call {
  import history_wire(fault="call").*
  run counterexampleTest = Begin(true).then(Open("load")).then(Capture).then(Refuse("none")).expect(not(Safe))
}
module acp_history_swap {
  import history_wire(fault="swap").*
  run counterexampleTest = Begin(false).then(Open("load")).then(Capture).then(Refuse("send")).then(Choose("drop")).expect(not(Safe))
}
module acp_history_later {
  import history_wire(fault="loseLater").*
  run counterexampleTest = Begin(true).then(Open("load")).then(Capture).then(Queue).then(Refuse("none")).then(Choose("drop")).expect(not(Safe))
}
