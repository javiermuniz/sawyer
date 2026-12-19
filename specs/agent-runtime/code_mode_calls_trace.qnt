// The replay of code_mode_calls.qnt and code_mode_display.qnt on a real run.
//
// A real run does not wait for the test between its own steps. After one
// input, the runtime schedules, the policy decides, an aborted tool ends, a
// result commits, and the run gives its events, with no step of the test
// between them. Thus the trace has two kinds of step:
// - An automatic step: a step that the run takes by itself (`RunAuto` in
//   the display model), or a step of the adapter that takes the events and
//   the approval requests. While one is enabled, the trace takes no other
//   step.
// - An input: a step of the script, of the client, or of a tool. The trace
//   takes one only when no automatic step is enabled.
// Between them, the action `Quiet` changes nothing and sets `quiet`. The test
// compares the real run with the model in each state with `quiet`. In such a
// state, the feed of the run read the last state of each nested call, and the
// run gave each event. Thus the test compares the last state that the stream
// showed for each nested call. The order of the events before that state is
// free in the model, and the test checks the order rules on the real stream.
//
// A real run does not stop after the last result of its tools. It pairs the
// results, it takes the last answer of the model, and it ends. At its end,
// the kernel removes the records of the calls. Thus the trace has the pair
// as an automatic step, and the test compares two things:
// - While the run is live: the state of each call in the records of the
//   kernel.
// - After the end of the run (`ended`): the result message of each call of
//   the model, with the list of its nested calls (`listed`).
//
// A session has more than one round of calls: see `Next` in the display
// model. Two fixed runs have a second part:
// - A second round in one run. The model provider gives the same calls
//   again, so the real run takes this step by itself after the pair. The
//   trace has it as an automatic step, `Round`. `more` is the number of
//   rounds that the provider still gives.
// - A second run in one session. The next prompt is an input, `Prompt`.
// The random traces have one round.
//
// The failure report of a script: `exec` gets the list of the kernel in
// an automatic step, before its result. The test compares the report in the
// result message of each script that failed with that list.
//
// The replay has no pause, policy change, or restart. The search of the
// model covers those steps.
//
// A call of a script is a call of one of three tools of the test: a
// read-only tool, a tool with the mode and the two ends of `write`, and a
// tool with the abort of a tool of an MCP server. An unknown result comes
// from an error of the second one after its effect, and from an abort of
// the third one. Sawyer then stops the run: the run has no pair of the
// results and no `ended` state, and the test compares the records of the
// kernel in each state.
//
// The first poll of the tool of a `write` call is an automatic step,
// `Begins` in the calls model. The trace takes it after the stop at an
// unknown result: see `anyAuto` there. That order is the order of the code
// of today, and the view of the test has the calls whose tool started.
//
// Only fixed traces advance the clock of a script.
// The inputs `Tick` and `Late` are not in a random trace. The real clock of
// the script gets the time of a `Tick` with no real wait, and the replay
// reads the cause of the end of the script from the real result of
// `exec`.
module code_mode_trace_protocol {
  const TRACE_POLICY: str
  // The places of `exec` for the calls of one script.
  const TRACE_PLACES: int
  import code_mode_display_protocol(POLICY=TRACE_POLICY, FAULT="none", PLACES=TRACE_PLACES).* from "./code_mode_display"
  // kind, state: the event that the adapter takes, with its call in `k`
  // and the parent call in `p`.
  type Taken = {role1:str, p:int, k:int, flag:bool, cause:str, kind:str, state:str}
  var taken:{tag:str,value:Taken}
  var quiet:bool
  // The model provider gives this number of rounds of calls after the
  // current one.
  var more:int
  pure val NONE:Taken = {role1:"",p:0,k:0,flag:false,cause:"",kind:"",state:""}
  action markWith(tag:str,value:Taken,rounds:int):bool = all {taken'={tag:tag,value:value},quiet'=false,more'=rounds}
  action mark(tag:str,value:Taken):bool = markWith(tag,value,more)
  // The replay is in agent mode. The trace test of plan_mode_api.qnt has
  // the script API of plan mode. `k` of the step: the rounds after the
  // first one.
  action BeginWith(role1:str,rounds:int):bool = all {initWith(role1,false),
    markWith("Begin",NONE.with("role1",role1).with("k",rounds),rounds)}
  action Begin(role1:str):bool = BeginWith(role1,0)
  action traceInit = {nondet role1=Set("script","tool").oneOf(); Begin(role1)}
  // A step of the run, and the three steps of the adapter. The replay on
  // the real adapter gives it the same event or approval request. `flag`
  // of `Ask`: the call still waits for this answer.
  // After a cancel request, the adapter denies each question that waits,
  // and it sends the abort, in one handler. The run does not continue
  // during that handler, and the kernel has the barrier of the cancel at
  // once. Thus the trace takes these steps before each other automatic
  // step. Without this order, the model can start a call that has its
  // grant between the denial and the cancel request of the runtime. A real
  // run does not start that call: the replay found this difference.
  action RunStep = all {if(aCancelPart) CancelAuto else RunAuto,mark("Auto",NONE)}
  action ATake = all {Take,mark("Take",NONE.with("kind",nextEvent.kind).with("k",nextEvent.id)
    .with("p",if(nextEvent.parent<0) 0 else nextEvent.parent).with("state",nextEvent.state))}
  action AAsk = all {Ask,mark("Ask",NONE.with("k",nextAsk.k).with("p",nextAsk.parent).with("flag",nextAsk.asks))}
  // The model provider gives the calls again, and the run did not get a
  // cancel. A real run then starts the next round, and the adapter does
  // not answer the prompt.
  def again:bool = more>0 and not(cancelAsked)
  action ARespond = all {not(again),Respond,mark("Respond",NONE)}
  action ARound = all {again,Next("round",role1,false),markWith("Round",NONE.with("role1",role1),more-1)}
  action Auto = if(aCancelPart) RunStep else any {RunStep,ATake,AAsk,ARespond,ARound}
  action Quiet = all {InIdle,taken'={tag:"Quiet",value:NONE},quiet'=true,more'=more}
  // A call of a tool of the script API, or of the tool "other" outside it.
  // `kind` of the step: the tool.
  action TTool(p:int,tool:str):bool = all {InCall(p,tool),
    mark("Call",NONE.with("p",p).with("flag",tool!="other").with("kind",tool))}
  action TCall(p:int,api:bool):bool = TTool(p,if(api) "read" else "other")
  // The tool of a `write` call opens its file, and it ends. `flag` of the
  // end: with an error.
  action TOpens(k:int):bool = all {InOpens(k),mark("Opens",NONE.with("k",k))}
  action TWriteEnd(k:int,error:bool):bool = all {InWriteEnd(k,error),mark("WriteEnd",NONE.with("k",k).with("flag",error))}
  action TFinish(p:int,cause:str):bool = all {InFinish(p,cause),mark("Finish",NONE.with("p",p).with("cause",cause))}
  // Time passes for script `p`. The script returns when its clock is at the
  // time limit: `exec` ends it with the cause "time".
  action TTick(p:int):bool = all {InTick(p),mark("Tick",NONE.with("p",p))}
  action TLate(p:int):bool = all {InLate(p),mark("Late",NONE.with("p",p))}
  action TAnswer(k:int,allow:bool):bool = all {InAnswer(k,allow),mark("Answer",NONE.with("k",k).with("flag",allow))}
  action TProceed(k:int):bool = all {InProceed(k),mark("Proceed",NONE.with("k",k))}
  action TDirectEnd = all {InDirectEnd,mark("DirectEnd",NONE)}
  action TCancel = all {InCancel,mark("Cancel",NONE)}
  action TSteer = all {InSteer,mark("Steer",NONE)}
  action TIdle = all {InIdle,mark("Idle",NONE)}
  // The next prompt of the client, after the answer to the one before.
  action TPrompt(role:str):bool = all {Next("run",role,false),markWith("Prompt",NONE.with("role1",role),0)}
  // The calls that an answer or the end of a tool can change. A pick from
  // them gives more traces with a decision and a result.
  def undecided:Set[int] = NESTED.filter(k=>held(k) or slot(k)=="running")
  action Input = {
    nondet p=SCRIPTS.oneOf()
    nondet k=(if(undecided.size()==0) NESTED else undecided).oneOf()
    nondet flag=Set(true,false).oneOf()
    nondet choice=0.to(19).oneOf()
    any {
      all {choice<8,TTool(p,if(choice==0) "other" else if(choice<4) "read" else if(choice<6) "write" else "remote")},
      all {choice>=8 and choice<14,any {TAnswer(k,flag or choice<12),TProceed(k),TOpens(k),
        TWriteEnd(k,flag and choice>11)}},
      all {choice==14 or choice==15,TFinish(p,if(flag) "return" else "exception")},
      all {choice==16,TDirectEnd},
      all {choice==17,TCancel},
      all {choice==18,TSteer},
      all {choice==19 or not(useful),TIdle}
    }
  }
  action Step = if(anyAuto) Auto else if(not(quiet)) Quiet else Input
  // The invariant of the model, for the simulation of this module.
  val TraceSafe = Safe
  // For a fixed run: the run takes each automatic step, and then it is quiet.
  action Hold = all {InIdle,taken'={tag:"Hold",value:NONE},quiet'=true,more'=more}
  action wait = if(anyAuto) Auto else if(not(quiet)) Quiet else Hold
  action wait6 = wait.then(wait).then(wait).then(wait).then(wait).then(wait)
  action settle = wait6.then(wait6).then(wait6).then(wait6).then(wait6).then(wait6)
  // The last state that the stream showed for nested call `k`.
  def shown(k:int):str = if(states(k).length()==0) "none" else states(k)[states(k).length()-1]
  action input(a:bool):bool = all {not(anyAuto),quiet,a}
  // One input, and then each automatic step that follows it.
  action give(a:bool):bool = input(a).then(settle)
  // The first call of a script gets its decision. The native policy gave
  // it before, with no input.
  action allowFirst = give(if(POLICY=="host") TAnswer(0,true) else TIdle)
  // A script makes two calls. The policy decides each one, and the script
  // returns after their results.
  run replayDecideTest = Begin("tool").then(settle).expect(quiet and active(0) and call(1)=="running")
    .then(give(TCall(0,true))).then(give(TCall(0,true)))
    .then(if(POLICY=="host") give(TAnswer(1,true)).then(give(TAnswer(0,false)))
      else give(TProceed(0)))
    .expect(Safe and quiet and slot(1)=="running" and shown(1)=="running"
      and shown(0)==(if(POLICY=="host") "skipped" else "done"))
    .then(give(TProceed(1))).expect(shown(1)=="done").then(give(TFinish(0,"return")))
    .expect(Safe and quiet and call(0)=="done" and not(ended) and not(reported(0))).then(give(TDirectEnd))
    .expect(Safe and quiet and call(1)=="done" and ended and listed(1)==[]
      and listed(0)==[{call:0,end:if(POLICY=="host") "suppressed" else "done"},{call:1,end:"done"}])
  // The script ends while its tool runs: the time limit of a real engine.
  // The tool gets an abort request, `exec` gets the list of the kernel
  // for its failure report, and the result of `exec` commits.
  run replayEndEarlyTest = Begin("tool").then(settle).then(give(TCall(0,true)))
    .then(allowFirst)
    .expect(slot(0)=="running" and shown(0)=="running").then(give(TFinish(0,"exception")))
    .expect(Safe and quiet and slot(0)=="done" and call(0)=="done" and abortRequest(0) and shown(0)=="done"
      and reported(0) and report(0)==[{call:0,end:"done"}])
    .then(give(TDirectEnd)).expect(Safe and quiet and call(1)=="done" and ended
      and listed(0)==[{call:0,end:"done"}])
  // A script fails after a call that ran, while a second call is open. The
  // failure report of `exec` is the list of the kernel: the call that
  // ran, and the call that the end of the script ended. The result message
  // gets the same list.
  run replayReportTest = Begin("tool").then(settle).then(give(TCall(0,true))).then(allowFirst)
    .then(give(TProceed(0))).then(give(TCall(0,true)))
    .expect(Safe and quiet and slot(0)=="done" and not(reported(0))
      and (if(POLICY=="host") held(1) else slot(1)=="running"))
    .then(give(TFinish(0,"exception")))
    .expect(Safe and quiet and call(0)=="done" and reported(0)
      and report(0)==[{call:0,end:"done"},{call:1,end:if(POLICY=="host") "suppressed" else "done"}])
    .then(give(TDirectEnd)).expect(Safe and quiet and ended and listed(0)==report(0))
  // The clock of a script, and an answer at the time limit.
  // - With the host policy, time passes while the first call waits for the
  //   client. The script only waits, so its clock does not count that time.
  // - Time passes while the tool of the first call runs. The clock is below
  //   the limit, so `exec` still gives the runtime a second call.
  // - Time passes again, with a tool that runs. The clock is at the limit.
  // - The first tool ends: its answer comes at the limit.
  // - The direct call of the model ends. The run gives the end event of a
  //   call only when each call of the round has its end, and the replay
  //   reads the result of `exec` from that event.
  // - The script returns.
  // `exec` gives the failure of the time limit and the report, and the
  // script has no result. The end of the script ends its second call.
  run replayLateAnswerTest = Begin("tool").then(settle).then(give(TCall(0,true)))
    .then(give(if(POLICY=="host") TTick(0) else TIdle))
    .expect(Safe and quiet and not(overTime(0)) and (if(POLICY=="host") held(0) else slot(0)=="running"))
    .then(allowFirst).then(give(TTick(0))).then(give(TCall(0,true)))
    .expect(Safe and quiet and not(overTime(0)) and reached==2 and slot(0)=="running")
    .then(give(TTick(0)))
    .expect(Safe and quiet and overTime(0) and active(0))
    .then(give(TProceed(0)))
    .expect(Safe and quiet and slot(0)=="done" and active(0) and not(reported(0)))
    .then(give(TDirectEnd))
    .expect(Safe and quiet and active(0) and not(ended))
    .then(give(TLate(0)))
    .expect(Safe and quiet and cause(0)=="time" and call(0)=="done" and reported(0)
      and report(0)==[{call:0,end:"done"},{call:1,end:if(POLICY=="host") "suppressed" else "done"}]
      and ended and listed(0)==report(0))
  // A cancel while a call waits and a tool runs. The run ends, and each
  // result message has the list of its script.
  run replayCancelTest = Begin("script").then(settle).then(give(TCall(0,true)))
    .then(give(TCall(1,true)))
    .then(allowFirst)
    .then(give(TCancel))
    .expect(Safe and quiet and signal and cause(0)=="cancel" and cause(1)=="cancel"
      and call(0)=="done" and call(1)=="done" and nestedRunning==0
      and FINAL.contains(shown(0)) and FINAL.contains(shown(1))
      and ended and listed(0).length()==1 and listed(1).length()==1
      and reported(0) and reported(1) and report(0)==listed(0) and report(1)==listed(1))
  // A cancel while a call has its grant and waits for the decision of the
  // call before it. With the host policy, the client allows the second
  // call of a script, and the first one waits for the client. The cancel
  // ends both with no start. The native policy allows each call at once,
  // so both tools run, and the cancel ends them.
  run replayCancelOrderTest = Begin("script").then(settle).then(give(TCall(1,true)))
    .then(give(TCall(1,true)))
    .then(give(if(POLICY=="host") TAnswer(1,true) else TIdle))
    .expect(Safe and quiet and (if(POLICY=="host") held(0) and slot(1)=="prepared"
      else slot(0)=="running" and slot(1)=="running"))
    .then(give(TCancel))
    .expect(Safe and quiet and ended and nestedRunning==0 and listed(0)==[]
      and listed(1)==(if(POLICY=="host") [{call:0,end:"suppressed"},{call:1,end:"suppressed"}]
        else [{call:0,end:"done"},{call:1,end:"done"}]))
  // A steer: the runtime refuses each later call of the script, and the
  // script still ends.
  run replaySteerTest = Begin("tool").then(settle).then(give(TCall(0,true))).then(give(TSteer))
    .then(give(TCall(0,true)))
    .expect(Safe and quiet and reached==1 and tries==2)
    .then(give(TDirectEnd)).then(give(TFinish(0,"return")))
    .expect(Safe and quiet and call(0)=="done" and call(1)=="done" and ended
      and listed(0).length()==1)
  // One round of a script beside a direct tool call. The script makes a
  // call, the policy allows it, its tool ends, the script returns, and the
  // direct tool call ends.
  action oneRound = give(TCall(0,true)).then(allowFirst).then(give(TProceed(0)))
    .then(give(TFinish(0,"return"))).then(give(TDirectEnd))
  // Two rounds in one run. In the second round, the model gives the two
  // calls again, with the ids of the first round. The run gives the events
  // of the second nested call after the second start of its parent call,
  // and the adapter announces each call of the model two times.
  run replayRoundTest = BeginWith("tool",1).then(settle).then(oneRound)
    .expect(Safe and quiet and d.part==1 and not(ended) and not(responded) and active(0) and call(1)=="running"
      and calls(false,0)==2 and calls(false,1)==2 and shown(0)=="done")
    .then(oneRound)
    .expect(Safe and quiet and ended and responded and listed(0)==[{call:0,end:"done"}]
      and shown(5)=="done" and calls(true,0)==1 and calls(true,5)==1)
  // Two runs in one session. The nested call of the second run has the id
  // of the nested call of the first run. The adapter announces it again.
  run replayPromptTest = Begin("tool").then(settle).then(oneRound)
    .expect(Safe and quiet and ended and responded and calls(true,0)==1)
    .then(give(TPrompt("tool")))
    .expect(Safe and quiet and d.part==1 and not(ended) and active(0) and call(1)=="running")
    .then(oneRound)
    .expect(Safe and quiet and ended and responded and listed(0)==[{call:0,end:"done"}]
      and shown(0)=="done" and calls(true,0)==2 and calls(false,0)==2)
  // Two scripts each call `write`, and the policy allows both calls. The
  // first tool runs alone, and the second call waits.
  action writers = Begin("script").then(settle).then(give(TTool(0,"write"))).then(give(TTool(1,"write")))
    .then(give(if(POLICY=="host") TAnswer(0,true) else TIdle)).then(give(if(POLICY=="host") TAnswer(1,true) else TIdle))
  // One `write` runs at a time. The second one starts after the end of the
  // first script.
  run replayWritersTest = writers
    .expect(Safe and quiet and slot(0)=="running" and slot(1)=="prepared" and writing==Set(0))
    .then(give(TOpens(0))).then(give(TWriteEnd(0,false)))
    .expect(Safe and quiet and slot(0)=="done" and slot(1)=="prepared" and effects==[{script:0,slot:0}])
    .then(give(TFinish(0,"return")))
    .expect(Safe and quiet and call(0)=="done" and slot(1)=="running" and writing==Set(1))
    .then(give(TOpens(1))).then(give(TWriteEnd(1,false))).then(give(TFinish(1,"return")))
    .expect(Safe and quiet and ended and responded and effects==[{script:0,slot:0},{script:1,slot:1}]
      and listed(0)==[{call:0,end:"done"}] and listed(1)==[{call:1,end:"done"}])
  // The first `write` gives an error after its effect: an unknown result.
  // Its script fails, and the `exec` call gets an unknown result. The
  // runtime starts the second `write`, and then Sawyer stops the run. The
  // tool adapter polls the tool of the second `write` after the stop: it
  // finds the abort, and it does not start the tool. That call ends with a
  // known error and no effect, with no input. The stop ends the second
  // script, and the run ends. The client gets the text of an unknown result
  // for the first `write` and for its script.
  // This order is the order of the code of today. The runtime gives no
  // contract for it: javiermuniz/sawyer-runtime#23. With a different poll
  // order of the runtime, the replay of this run fails.
  run replayUnknownWriterTest = writers.then(give(TOpens(0))).then(give(TWriteEnd(0,true)))
    .expect(Safe and quiet and slot(0)=="uncertain" and shown(0)=="unknown" and slot(1)=="prepared" and active(0)
      and not(stopped) and begun==Set(0))
    .then(give(TFinish(0,"exception")))
    .expect(Safe and quiet and call(0)=="uncertain" and report(0)==[{call:0,end:"uncertain"}] and stopped and signal
      and slot(1)=="done" and shown(1)=="done" and begun==Set(0) and late==Set(1) and cause(1)=="cancel"
      and halted and not(ended) and call(1)=="done" and report(1)==[{call:1,end:"done"}]
      and effects==[{script:0,slot:0}] and responded
      and d.closes.select(x=>x.unknown)==[closeOf(true,0,true),closeOf(false,0,true)])
  // An error of a `write` before its effect is a known result. The script
  // gets the error, and the run continues.
  run replayWriteErrorTest = writers.then(give(TWriteEnd(0,true)))
    .expect(Safe and quiet and slot(0)=="done" and active(0) and not(stopped) and effects==[])
    .then(give(TFinish(0,"return"))).then(give(TOpens(1))).then(give(TWriteEnd(1,false))).then(give(TFinish(1,"return")))
    .expect(Safe and quiet and ended and responded and effects==[{script:1,slot:1}])
  // The engine exits before the MCP receipt. The parent still runs.
  action remoteRunning = Begin("tool").then(settle).then(give(TTool(0,"remote"))).then(allowFirst)
  action remoteWait(cause:str):bool = remoteRunning.then(give(TFinish(0,cause)))
    .expect(Safe and quiet and not(active(0)) and slot(0)=="running" and call(0)=="running" and not(abortRequest(0)))
  run replayRemoteReturnTest = remoteWait("return").then(give(TProceed(0))).then(give(TDirectEnd))
    .expect(Safe and ended and listed(0)==[{call:0,end:"done"}] and cause(0)=="return" and not(stopped))
  run replayRemoteExceptionTest = remoteWait("exception").then(give(TProceed(0))).then(give(TDirectEnd))
    .expect(Safe and ended and report(0)==[{call:0,end:"done"}] and cause(0)=="exception" and not(stopped))
  // The second call ends. The third attempt stops the script, not the MCP call.
  run replayRemoteCallLimitTest = remoteRunning.then(give(TCall(0,true)))
    .then(give(if(POLICY=="host") TAnswer(1,true) else TIdle)).then(give(TProceed(1)))
    .then(give(TCall(0,true)))
    .expect(Safe and quiet and tries==3 and reached==2 and cause(0)=="calls" and not(active(0))
      and slot(0)=="running" and call(0)=="running" and not(abortRequest(0)) and not(reported(0)))
    .then(give(TProceed(0))).then(give(TDirectEnd))
    .expect(Safe and ended and cause(0)=="calls" and not(stopped) and listed(0)==report(0)
      and report(0)==[{call:0,end:"done"},{call:1,end:"done"}])
  run replayRemoteWaitLimitTest = remoteWait("return").then(give(TTick(0)))
    .expect(Safe and quiet and not(overTime(0)) and slot(0)=="running")
    .then(give(TTick(0)))
    .expect(Safe and quiet and cause(0)=="time" and slot(0)=="uncertain" and call(0)=="uncertain"
      and report(0)==[{call:0,end:"uncertain"}] and stopped and signal and halted and responded)
  run replayRemoteCancelTest = remoteWait("return").then(give(TCancel))
    .expect(Safe and quiet and cause(0)=="cancel" and slot(0)=="uncertain" and signal)
  // A script reaches its time limit while a call to an MCP server runs. The
  // tool gets its abort request and ends with an unknown result. The
  // `exec` call gets an unknown result, and Sawyer stops the run. The
  // stop ends the direct call of the model.
  run replayRemoteLimitTest = Begin("tool").then(settle).then(give(TTool(0,"remote"))).then(allowFirst)
    .then(give(TTick(0))).then(give(TTick(0)))
    .expect(Safe and quiet and overTime(0) and active(0) and slot(0)=="running")
    .then(give(TLate(0)))
    .expect(Safe and quiet and cause(0)=="time" and slot(0)=="uncertain" and call(0)=="uncertain"
      and report(0)==[{call:0,end:"uncertain"}] and stopped and signal and call(1)=="done" and halted and responded)
  // A `write` waits for its turn: a read of the same script runs, and a
  // direct call of the model runs beside the script. The read uses the time
  // of the script. At the time limit the script ends. The `write` did not
  // start, and the report says so.
  run replayWriteWaitsTest = Begin("tool").then(settle).then(give(TTool(0,"read"))).then(allowFirst)
    .then(give(TTool(0,"write"))).then(give(if(POLICY=="host") TAnswer(1,true) else TIdle))
    .expect(Safe and quiet and slot(0)=="running" and slot(1)=="prepared")
    .then(give(TTick(0))).then(give(TTick(0))).expect(Safe and quiet and overTime(0))
    .then(give(TLate(0)))
    .expect(Safe and quiet and cause(0)=="time" and call(0)=="done" and effects==[]
      and report(0)==[{call:0,end:"done"},{call:1,end:"suppressed"}] and not(stopped))
    .then(give(TDirectEnd)).expect(Safe and quiet and ended and listed(0)==report(0))
  // The script API: the runtime gets no call for a different tool.
  run replayApiTest = Begin("script").then(settle).then(give(TCall(1,false)))
    .expect(Safe and quiet and reached==0 and active(1)).then(give(TCall(1,true)))
    .expect(Safe and quiet and reached==1)
}
module code_mode_trace_host { import code_mode_trace_protocol(TRACE_POLICY="host", TRACE_PLACES=2).* }
module code_mode_trace_native { import code_mode_trace_protocol(TRACE_POLICY="native", TRACE_PLACES=2).* }
