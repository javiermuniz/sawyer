// The replay of plan_mode_api.qnt on a real run.
//
// A real run does not wait for the test between its own steps. After one
// input, the controller asks for the decision of each call, the kernel
// gives the dispatch reservations, the tools start, the round pairs its
// results, and the next model request goes out, with no step of the test
// between them. Thus the trace has two kinds of step:
// - An automatic step: a step that the run takes by itself. While one is
//   enabled, the trace takes no other step. The runtime model gives the
//   condition of each one, so this model has no copy of a condition.
// - An input: the user changes the mode, a script calls a tool, a tool
//   ends, or a script ends. The trace takes one only when no automatic step
//   is enabled.
// Between them, the action `Quiet` changes nothing in the run. It sets
// `quiet`, and it writes what the test compares into `seen`. The test
// compares the real run with `seen` in each state with `quiet`.
//
// A run of Sawyer has the native policy, and each tool can run beside each
// other tool. Thus a call of a real run does not wait with a grant, and a
// change of the mode reaches three things: a call of the model that comes
// after it, a call of a script that comes after it, and the next model
// request. The trace has each of them. The search of plan_mode_api.qnt also
// has a call that waits, and the replay of the runtime has it on the real
// controller: `tool_list_trace.qnt` of sawyer-runtime.
//
// `flips`: the user changes the mode while the model makes its first
// answer. The calls of that answer then go through the new list.
//
// The replay has a smaller scope than the model. It has no cancel, no
// steer, no denial of the policy, and one round of calls. The search of the
// model covers those.
module plan_mode_api_trace {
  import plan_mode_view.* from "./plan_mode_api"
  import plan_mode_api_protocol(FAULT="none",RUNTIME_FAULT="none").* from "./plan_mode_api"
  type Taken = {plan:bool, script0:bool, script1:bool, a:str, b:str, flag:bool, p:int, k:int, tool:str}
  var taken:{tag:str,value:Taken}
  var quiet:bool
  var seen:Seen
  // The tools of the two calls that the model provider gives.
  var gives:{a:str,b:str}
  var flips:bool
  pure val NONE:Taken = {plan:false,script0:false,script1:false,a:"",b:"",flag:false,p:0,k:0,tool:""}
  pure val UNSEEN:Seen = {plan:false,version:0,ended:false,calls:[],slots:[],made:[],starts:Set(),refused:Set(),
    requests:[],results:[]}
  action mark(tag:str,value:Taken):bool = all {taken'={tag:tag,value:value},quiet'=false,seen'=seen,gives'=gives,flips'=flips}
  // A new session in the mode `plan`, and its run. The model provider gives
  // two calls: an `exec` call for each call of `script`, and a call to
  // the tool `a` or `b` for each other one.
  action TBegin(plan:bool,script:Set[int],a:str,b:str,flip:bool):bool = all {initWith(plan,script),
    taken'={tag:"Begin",value:NONE.with("plan",plan).with("script0",script.contains(0))
      .with("script1",script.contains(1)).with("a",a).with("b",b).with("flag",flip)},
    quiet'=false,seen'=UNSEEN,gives'={a:a,b:b},flips'=flip}
  action traceInit = {
    nondet plan=Set(true,false).oneOf()
    nondet script=CALLS.powerset().oneOf()
    nondet a=TOOLS.oneOf()
    nondet b=TOOLS.oneOf()
    nondet flip=0.to(3).oneOf()
    TBegin(plan,script,a,b,flip==0)
  }
  // One step of the run. With `flips`, the first one is the change of the
  // mode: the user changes it while the model makes its first answer.
  def auto:bool = flips or anyAuto
  action Auto = if(flips) all {Toggle,taken'={tag:"Auto",value:NONE},quiet'=false,seen'=seen,gives'=gives,flips'=false}
    else all {Automatic(gives.a,gives.b),mark("Auto",NONE)}
  action Quiet = all {Idle,taken'={tag:"Quiet",value:NONE},quiet'=true,seen'=observed,gives'=gives,flips'=flips}

  // The inputs.
  action TToggle = all {Toggle,mark("Toggle",NONE)}
  action TCall(p:int,tool:str):bool = all {canCall(p),Call(p,tool),mark("Call",NONE.with("p",p).with("tool",tool))}
  // The tool of the nested call `c` ends.
  action TProceed(c:int):bool = all {Complete(c),mark("Proceed",NONE.with("k",c))}
  // The tool of the call `p` of the model ends: a tool, or a script after
  // the end of each of its calls.
  action TEnd(p:int):bool = all {canEnd(p),ParentEnd(p),mark("End",NONE.with("p",p))}
  action TIdle = all {Idle,taken'={tag:"Idle",value:NONE},quiet'=true,seen'=observed,gives'=gives,flips'=flips}
  action Input = {
    nondet p=(if(scripts.size()==0) CALLS else scripts).oneOf()
    nondet e=(if(ending.size()==0) CALLS else ending).oneOf()
    nondet c=(if(proceeding.size()==0) SLOTS else proceeding).oneOf()
    nondet tool=TOOLS.oneOf()
    nondet choice=0.to(19).oneOf()
    any {
      all {choice<8,TCall(p,tool)},
      all {choice>=8 and choice<12,TToggle},
      all {choice>=12 and choice<16,TProceed(c)},
      all {choice>=16,TEnd(e)},
      TIdle
    }
  }
  action Step = if(auto) Auto else if(not(quiet)) Quiet else Input
  // The invariant of the model, for the simulation of this module.
  val TraceSafe = Safe

  // For a fixed run: the run takes each automatic step, and then it is quiet.
  action wait = if(auto) Auto else if(not(quiet)) Quiet else TIdle
  action wait6 = wait.then(wait).then(wait).then(wait).then(wait).then(wait)
  action settle = wait6.then(wait6).then(wait6)
  action input(a:bool):bool = all {not(auto),quiet,a}
  // One input, and then each automatic step that follows it.
  action give(a:bool):bool = input(a).then(settle)
  def lastSeenRequest = seen.requests[seen.requests.length()-1]
  // Plan mode starts during a script. The script keeps its script API. The
  // list refuses its next `write` call, and its `bash` call starts the
  // limited tool. The next model request has the read-only view.
  run replayPlanInScriptTest = TBegin(false,Set(0),"read","read",false).then(settle)
    .expect(quiet and seen.calls==["running","running"])
    .then(give(TCall(0,"write"))).expect(seen.slots==[{parent:0,status:"running"}])
    .then(give(TToggle)).expect(seen.plan and seen.version==1)
    .then(give(TCall(0,"write")))
    .expect(Safe and seen.slots[1].status=="suppressed" and seen.refused==Set({nested:true,call:1,withheld:true}))
    .then(give(TProceed(0))).then(give(TEnd(0))).then(give(TEnd(1)))
    .expect(Safe and quiet and seen.ended and lastSeenRequest=={tools:1,text:1}
      and seen.results[0]==[{call:0,end:"done"},{call:1,end:"suppressed"}])
  // The limited `bash` of plan mode for a script that started in agent mode.
  run replayLimitedInScriptTest = TBegin(false,Set(1),"bash","read",false).then(settle)
    .then(give(TToggle)).then(give(TCall(1,"bash")))
    .expect(Safe and seen.starts==Set({nested:false,call:0,limited:false},{nested:false,call:1,limited:false},
      {nested:true,call:0,limited:true}))
    .then(give(TProceed(0))).then(give(TEnd(1))).then(give(TEnd(0))).expect(Safe and seen.ended)
  // Agent mode starts during a script of a run in plan mode. The script
  // keeps the script API of the read-only view. Its `bash` call starts the
  // full tool, and the next model request has the full list.
  run replayAgentInScriptTest = TBegin(true,Set(0),"read","bash",false).then(settle)
    .expect(quiet and seen.starts.contains({nested:false,call:1,limited:true}))
    .then(give(TCall(0,"write"))).expect(seen.made==[{script:0,tool:"write",shown:false}] and seen.slots==[])
    .then(give(TToggle)).then(give(TCall(0,"write"))).expect(Safe and not(seen.made[1].shown) and seen.slots==[])
    .then(give(TCall(0,"bash"))).expect(Safe and seen.starts.contains({nested:true,call:0,limited:false}))
    .then(give(TProceed(0))).then(give(TEnd(0))).then(give(TEnd(1)))
    .expect(Safe and seen.ended and lastSeenRequest=={tools:0,text:0})
  // Plan mode starts while the model answers. The list refuses the `write`
  // call of that answer, and its `bash` call starts the limited tool.
  run replayPlanInRunTest = TBegin(false,Set(),"write","bash",true).then(settle)
    .expect(Safe and quiet and seen.plan and seen.calls==["suppressed","running"]
      and seen.refused==Set({nested:false,call:0,withheld:true})
      and seen.starts==Set({nested:false,call:1,limited:true}))
    .then(give(TEnd(1))).expect(Safe and seen.ended and seen.requests==[{tools:0,text:0},{tools:1,text:1}])
  // Agent mode starts while the model of a run in plan mode answers. The
  // `write` call of that answer starts.
  run replayAgentInRunTest = TBegin(true,Set(),"write","bash",true).then(settle)
    .expect(Safe and quiet and not(seen.plan) and seen.calls==["running","running"] and seen.refused==Set()
      and seen.starts==Set({nested:false,call:0,limited:false},{nested:false,call:1,limited:false}))
    .then(give(TEnd(0))).then(give(TEnd(1)))
    .expect(Safe and seen.ended and seen.requests==[{tools:1,text:1},{tools:0,text:0}])
  // The mode changes between two model requests of a run, with no call
  // between the change and the request.
  run replayRequestTest = TBegin(false,Set(),"read","read",false).then(settle).then(give(TToggle))
    .then(give(TEnd(0))).then(give(TEnd(1)))
    .expect(Safe and seen.ended and seen.requests==[{tools:0,text:0},{tools:1,text:1}])
  // Two changes in one run. A `write` call of a script starts before plan
  // mode, the list refuses one in plan mode, and one starts after it.
  run replayThereAndBackTest = TBegin(false,Set(0,1),"read","read",false).then(settle)
    .then(give(TCall(0,"write"))).then(give(TToggle)).then(give(TCall(0,"write"))).then(give(TToggle))
    .then(give(TCall(1,"write")))
    .expect(Safe and seen.version==2 and seen.slots==[{parent:0,status:"running"},{parent:0,status:"suppressed"},
      {parent:1,status:"running"}])
    .then(give(TProceed(0))).then(give(TProceed(2))).then(give(TEnd(0))).then(give(TEnd(1)))
    .expect(Safe and seen.ended and lastSeenRequest=={tools:0,text:0})
  // A run in plan mode with no change. The read-only view has `exec`.
  run replayPlanTest = TBegin(true,Set(0),"read","write",false).then(settle)
    .expect(Safe and quiet and seen.calls==["running","suppressed"])
    .then(give(TCall(0,"bash"))).then(give(TCall(0,"read"))).then(give(TProceed(0))).then(give(TProceed(1)))
    .then(give(TEnd(0))).expect(Safe and seen.ended and seen.requests==[{tools:1,text:1},{tools:1,text:1}])
}
