// Plan mode and agent mode in a live run, and the script API of `exec`.
//
// A session has one tool list at a time: the full list in agent mode, and
// the read-only view in plan mode. A change of the mode changes the list of
// the session at once, also while a run is live. This model does not
// describe that change. It imports the sawyer-runtime model
// `specs/kernel/tool_list.qnt` as the instance `tl`, and that model imports
// the models of the nested calls and of the round. Thus the list of each
// offer, the refusal of a call to a tool that the list withholds, the new
// authorization of each call after a change, the tool that starts, and the
// tools and the system text of each model request have one definition, in
// the runtime.
//
// This model adds the parts of Sawyer:
// - The mode that the user sees. One step changes the mode and the list.
//   There is one such step for a direct tool call and for a call of a
//   script: Sawyer has no second check of the mode.
// - The names of the tools of Sawyer in the runtime model: see
//   `runtimeName`.
// - `exec`: each list has its own `exec` tool. Its script API has
//   the names of the tools of its list.
// - A script has the script API of the `exec` that started it, from its
//   start to its end. Each call of a script is a nested call of the
//   runtime. Thus a call to `write` after plan mode started is refused, and
//   the refusal tells the model that plan mode is active.
//
// The old rule: a run had the tools of the mode at its start, and a change
// of the mode changed nothing in that run. With it, a live run writes after
// plan mode started. The old rule is
// the fault `run_tools`.
//
// The model code_mode_display.qnt uses `plan_mode_view` for one script, in
// the model of the calls of a script.
module plan_mode_view {
  // "read" has no effect. "write" has an effect. "bash" has an effect in
  // the full list. The read-only view has a limited tool with that name.
  pure val TOOLS = Set("read","write","bash")
  // The tools of a list. "own": the tool of the full list. "limited": the
  // read-only tool with the same name. "none": the list has no such tool.
  pure def runTools(plan:bool):str->str =
    if(plan) Map("read"->"own","write"->"none","bash"->"limited") else TOOLS.mapBy(_=>"own")
  // The script API of the `exec` of a list: the names of its tools.
  pure def scriptApi(plan:bool):Set[str] = TOOLS.filter(t=>runTools(plan).get(t)!="none")
}
module plan_mode_api_protocol {
  import plan_mode_view.*
  // "none", or the name of an old rule of Sawyer: see
  // plan_mode_api_faults.qnt.
  const FAULT: str
  // "none", or the name of an old rule of the runtime model. A rule of this
  // model that the runtime enforces has its counterexample from such a
  // fault.
  const RUNTIME_FAULT: str
  import tool_list_protocol(FAULT=RUNTIME_FAULT) as tl from "../../../shared/agent-runtime/specs/kernel/tool_list"
  // The list of a mode in the runtime model: list 0 is the complete list,
  // and list 1 is the reduced list.
  pure def listOfMode(plan:bool):int = if(plan) 1 else 0
  // The name of a tool of Sawyer in the runtime model. "kept": each list
  // has the tool, with one implementation. "removed": only the complete
  // list has it, and the reduced list withholds it. "swapped": each list
  // has its own implementation.
  // Old rules: `exec` was made one time, so each list had the same
  // one. The read-only view had no `exec`.
  pure def runtimeName(tool:str):str =
    if(tool=="read") "kept"
    else if(tool=="write") "removed"
    else if(tool=="bash") "swapped"
    else if(FAULT=="built_once" or FAULT=="narrowed_in_place") "kept"
    else if(FAULT=="no_script_in_plan") "removed"
    else "swapped"
  // The words of `plan_mode_view` for an implementation of the runtime
  // model.
  pure def viewOf(impl:int):str = if(impl==0) "none" else if(impl==1) "own" else "limited"
  // One change of the mode. plan: the mode after it. The other fields are
  // the lengths of the histories of the runtime model at the change. They
  // give the mode at each record of those histories.
  type Mark = {plan:bool, reserved:int, answers:int, requests:int, starts:int}
  // One call of a script. script: the `exec` call. shown: the script
  // API had the tool. sent: `exec` gave the call to the runtime.
  // held: `exec` started a tool that it held, with no call to the
  // runtime. listPlan: the mode of the list of the script. plan: the mode
  // at the call.
  type Made = {script:int, tool:str, shown:bool, sent:bool, held:bool, listPlan:bool, plan:bool}
  // plan: the mode that the user sees. first: the mode at the start.
  // script: the calls of the model that are `exec` calls. kept: the
  // script API of the one `exec` of an old rule.
  type State = {plan:bool, first:bool, script:Set[int], kept:Set[str], marks:List[Mark], made:List[Made]}
  var s: State
  pure val MAX_CALLS = 3
  action initWith(plan:bool,script:Set[int]):bool = all {tl::initWith(listOfMode(plan),false,false),
    s'={plan:plan,first:plan,script:script,marks:[],made:[],
      kept:if(FAULT=="narrowed_in_place" and plan) scriptApi(true) else TOOLS}}
  action init = {
    nondet plan=Set(true,false).oneOf()
    nondet script=tl::CALLS.powerset().oneOf()
    initWith(plan,script)
  }
  action keep = s'=s

  // The tool of Sawyer of a call of the model.
  def toolOf(p:int):str = {
    val name=tl::l.names.get(p)
    if(s.script.contains(p)) "exec" else if(name=="kept") "read" else if(name=="removed") "write" else "bash"
  }
  // The tool of Sawyer of a nested call: a script calls no `exec`.
  def kidToolOf(c:int):str = {
    val name=tl::l.kids.get(c)
    if(name=="kept") "read" else if(name=="removed") "write" else "bash"
  }
  // The mode at a record of a history of the runtime model.
  def modeAt(index:int,mark:Mark=>int):bool = s.marks.foldl(s.first,(mode,m)=>if(mark(m)<=index) m.plan else mode)
  def modeAtReserved(i:int):bool = modeAt(i,m=>m.reserved)
  def modeAtAnswer(i:int):bool = modeAt(i,m=>m.answers)
  def modeAtRequest(i:int):bool = modeAt(i,m=>m.requests)
  def modeAtStart(i:int):bool = modeAt(i,m=>m.starts)

  // The user changes the mode. The session gets the list of the new mode in
  // the same step: a commit of a new policy revision. A run can be live,
  // and a script can run.
  // The old rule: the next run got the list of the new mode. This run kept
  // its list.
  action Toggle = all {s.marks.length()<tl::CHANGES,
    if(FAULT=="run_tools") tl::Idle else tl::Change,
    s'=s.with("plan",not(s.plan))
      .with("kept",if(FAULT=="narrowed_in_place" and not(s.plan)) s.kept.intersect(scriptApi(true)) else s.kept)
      .with("marks",s.marks.append({plan:not(s.plan),reserved:tl::l.reserved.length(),
        answers:tl::l.answers.length(),requests:tl::l.requests.length(),starts:tl::l.starts.length()}))}
  // The model answers. `a` and `b` are the tools of its two calls. A call
  // of the set `script` is an `exec` call.
  def nameOf(p:int,tool:str):str = runtimeName(if(s.script.contains(p)) "exec" else tool)
  action Response(tools:bool,a:str,b:str):bool = all {tl::Response(tools,nameOf(0,a),nameOf(1,b)),keep}

  // The start of the tool of the call `p` of the model, in the history of
  // the runtime model. 0: the tool did not start.
  def startOf(p:int):int = tl::l.starts.foldl(0,(found,b)=>if(not(b.nested) and b.call==p) b.impl else found)
  // The mode at the dispatch reservation of the call `p`. The `exec` of
  // the list of that mode checked the call, and that one starts.
  def reservedIn(p:int):bool = tl::l.reserved.indices().fold(s.first,(mode,i)=>
    if(not(tl::l.reserved[i].nested) and tl::l.reserved[i].call==p) modeAtReserved(i) else mode)
  // The script API of the script of `p`: the API of the `exec` that
  // started it.
  // Old rules: `exec` was made one time, from the full list. It was
  // made one time, and plan mode removed tools from its script API. The
  // script API followed the mode during a script.
  def apiOf(p:int):Set[str] =
    if(FAULT=="built_once") TOOLS
    else if(FAULT=="narrowed_in_place") s.kept
    else if(FAULT=="live_mode") scriptApi(s.plan)
    else scriptApi(startOf(p)==tl::entry(1,"swapped"))
  // A script runs: its `exec` call started, and it runs.
  def scriptRuns(p:int):bool = s.script.contains(p) and tl::l.begun.contains(p) and tl::runs(p)
  // A script calls a tool. A tool outside the script API is not a function
  // of the script. `exec` gives each other call to the runtime, and the
  // runtime decides it with the list of the session at that time.
  // An old rule: `exec` held the tools of the full list, and it started
  // them with no call to the runtime.
  action Call(p:int,tool:str):bool = {
    val shown=apiOf(p).contains(tool)
    val held=shown and FAULT=="held_tools"
    val sent=shown and not(held)
    all {scriptRuns(p),s.made.length()<MAX_CALLS,
      if(sent) tl::Nest(p,false,runtimeName(tool)) else tl::Idle,
      s'=s.with("made",s.made.append({script:p,tool:tool,shown:shown,sent:sent,held:held,
        listPlan:reservedIn(p),plan:s.plan}))}
  }
  // The steps of the runtime model. They read no part of this model.
  action ModelAuthorize(p:int):bool = all {tl::ModelAuthorize(p),keep}
  // The policy of Sawyer gives a grant or a denial. No policy of Sawyer
  // tells the runtime that a call waits for a person: see `NoWaitingAnswer`
  // in code_mode_calls.qnt.
  action ModelCurrent(p:int,allow:bool):bool = all {tl::ModelCurrent(p,if(allow) 0 else 2),keep}
  action ModelReserve(p:int):bool = all {tl::ModelReserve(p),keep}
  action Begin(p:int):bool = all {tl::Begin(p),keep}
  action Authorize(c:int):bool = all {tl::Authorize(c),keep}
  action AnswerCurrent(c:int,allow:bool):bool = all {tl::AnswerCurrent(c,if(allow) 0 else 2),keep}
  action Reserve(c:int):bool = all {tl::Reserve(c),keep}
  action BeginNested(c:int):bool = all {tl::BeginNested(c),keep}
  action Schedule = all {tl::Schedule,keep}
  action Complete(c:int):bool = all {tl::Complete(c,true),keep}
  action Close(p:int):bool = all {tl::Close(p),keep}
  action ToolEnds(p:int):bool = all {tl::ToolEnds(p),keep}
  action ParentEnd(p:int):bool = all {tl::ParentEnd(p,true),keep}
  action Suppress = all {tl::Suppress,keep}
  action Steer = all {tl::Steer,keep}
  action FollowUp = all {tl::FollowUp,keep}
  action Cancel = all {tl::Cancel,keep}
  action Pair = all {tl::Pair,keep}
  action NextModel = all {tl::NextModel,keep}
  action Idle = all {tl::Idle,keep}
  // A restart is not a step of this model. Sawyer ends a live run when it
  // opens a session: see session_composition.qnt. A result that is not
  // known, a pause, and an edit of the history read no list, and the
  // runtime model has them.
  action step = any {
    Toggle,Suppress,Schedule,Steer,FollowUp,Cancel,Pair,NextModel,
    {nondet flag=Set(true,false).oneOf(); nondet a=TOOLS.oneOf(); nondet b=TOOLS.oneOf(); Response(flag,a,b)},
    {nondet p=tl::CALLS.oneOf(); nondet tool=TOOLS.oneOf(); Call(p,tool)},
    {nondet p=tl::CALLS.oneOf(); any {ModelAuthorize(p),ModelReserve(p),Begin(p),Close(p),ToolEnds(p),ParentEnd(p)}},
    {nondet p=tl::CALLS.oneOf(); nondet allow=Set(true,false).oneOf(); ModelCurrent(p,allow)},
    {nondet c=tl::SLOTS.oneOf(); any {Authorize(c),Reserve(c),BeginNested(c),Complete(c)}},
    {nondet c=tl::SLOTS.oneOf(); nondet allow=Set(true,false).oneOf(); AnswerCurrent(c,allow)}
  }

  // The parts of the replay on a real run: see plan_mode_api_trace.qnt. A
  // module that imports this one does not see the instance `tl`, so the
  // definitions are here.
  // What the test compares. version: the changes of the list. calls: the
  // state of each call of the model. slots: the nested calls, in the order
  // of their records. made: the calls of the scripts. starts: the tool that
  // started for a call. refused: the calls that a list refused. requests:
  // the list of the tools and of the system text of each model request.
  // results: the nested calls in the result message of each call of the
  // model. After the end of a real run, the kernel has no record of a
  // call, and the result messages stay.
  type Seen = {plan:bool, version:int, ended:bool, calls:List[str], slots:List[{parent:int,status:str}],
    made:List[{script:int,tool:str,shown:bool}], starts:Set[{nested:bool,call:int,limited:bool}],
    refused:Set[{nested:bool,call:int,withheld:bool}], requests:List[{tools:int,text:int}],
    results:List[List[{call:int,end:str}]]}
  // The run ended: the model gave its last answer.
  def ended:bool = tl::round.phase=="finishing"
  def observed:Seen = {plan:s.plan,version:tl::l.version,ended:ended,
    calls:if(ended) [] else [tl::tool(0).status,tl::tool(1).status],
    slots:if(ended) [] else tl::slots,
    made:s.made.foldl([],(list,m)=>list.append({script:m.script,tool:m.tool,shown:m.shown})),
    starts:tl::l.starts.indices().map(i=>{nested:tl::l.starts[i].nested,call:tl::l.starts[i].call,
      limited:tl::l.starts[i].impl==2}),
    refused:tl::l.answers.indices().filter(i=>tl::l.answers[i].cause!="policy")
      .map(i=>{nested:tl::l.answers[i].nested,call:tl::l.answers[i].call,withheld:tl::l.answers[i].cause=="withheld"}),
    requests:tl::l.requests.foldl([],(list,r)=>list.append({tools:r.tools,text:r.text})),
    results:if(ended) [tl::listed(0),tl::listed(1)] else []}
  // A step that a real run takes with no input: the runtime model has the
  // steps and their conditions. `a` and `b`: the tools of the calls that
  // the model provider gives. The policy of Sawyer allows each call.
  def anyAuto:bool = tl::anyAuto
  action Automatic(a:str,b:str):bool = all {tl::Automatic(nameOf(0,a),nameOf(1,b),0),keep}
  // The inputs of the replay, inside the limits of the runtime model.
  def canCall(p:int):bool = tl::canNest(p)
  def canEnd(p:int):bool = tl::canEnd(p)
  def scripts:Set[int] = tl::CALLS.filter(p=>scriptRuns(p))
  def ending:Set[int] = tl::CALLS.filter(p=>tl::canEnd(p))
  def proceeding:Set[int] = tl::SLOTS.filter(c=>tl::l.kidsBegun.contains(c) and tl::status(c)=="running")
  pure val CALLS = tl::CALLS
  pure val SLOTS = tl::SLOTS

  // Each invariant reads a history: of the runtime model, or of the calls
  // of the scripts.
  // After plan mode starts, no tool with an effect gets a dispatch
  // reservation: not a direct call that waited, and not a call of a script
  // that runs. Each tool that gets one is the tool of the read-only view.
  // A script in plan mode starts no tool by itself.
  val PlanStartsNoWriter = tl::l.reserved.indices().forall(i=>not(modeAtReserved(i))
      or (tl::l.reserved[i].checked!=0 and tl::l.reserved[i].checked==tl::entry(1,tl::l.reserved[i].name)))
    and s.made.indices().forall(i=>not(s.made[i].plan) or not(s.made[i].held)
      or runTools(true).get(s.made[i].tool)=="own")
  // After plan mode starts, no tool with an effect starts: not a call that
  // got its dispatch reservation before the change. Each tool that starts
  // in plan mode is a tool of the read-only view. The runtime starts a tool
  // only while its grant binds the session, so a `write` call with a
  // reservation from agent mode gets the result "not run".
  val NoWriterRunsInPlan = tl::l.starts.indices().forall(i=>not(modeAtStart(i))
    or tl::l.starts[i].impl==tl::entry(1,tl::l.starts[i].name))
  // Progress: after agent mode starts, the live run has the full tools. No
  // call gets a refusal of the list, and each tool that gets a dispatch
  // reservation is the tool of the full list.
  val AgentHasFullTools = tl::l.answers.indices().forall(i=>modeAtAnswer(i) or tl::l.answers[i].cause=="policy")
    and tl::l.reserved.indices().forall(i=>modeAtReserved(i)
      or tl::l.reserved[i].checked==tl::entry(0,tl::l.reserved[i].name))
  // Progress: in plan mode, the list refuses only a call to `write`. Each
  // tool of the read-only view gets the decision of the policy, also
  // `exec`.
  val PlanKeepsReaders = tl::l.answers.indices().forall(i=>{
    val a=tl::l.answers[i]
    not(modeAtAnswer(i)) or a.cause=="policy" or (if(a.nested) kidToolOf(a.call) else toolOf(a.call))=="write"
  })
  // The refusal of the list in plan mode has the cause of a tool that the
  // list withholds. The message of that cause tells the model that plan
  // mode is active. The cause of a wrong name does not.
  val PlanRefusalTellsMode = tl::l.answers.indices().forall(i=>
    not(modeAtAnswer(i)) or tl::l.answers[i].cause!="unknown")
  // Each model request has the tools and the system text of the mode at
  // its commit.
  val RequestHasItsMode = tl::l.requests.indices().forall(i=>
    tl::l.requests[i].tools==listOfMode(modeAtRequest(i)) and tl::l.requests[i].text==listOfMode(modeAtRequest(i)))
  // The script API shows only tools of the list of its `exec`.
  val ShownToolIsInList = s.made.indices().forall(i=>
    not(s.made[i].shown) or scriptApi(s.made[i].listPlan).contains(s.made[i].tool))
  // Progress: the script API shows each tool of the list of its `exec`.
  // Thus a script that starts after agent mode started has the full API.
  val ListToolIsShown = s.made.indices().forall(i=>
    s.made[i].shown or not(scriptApi(s.made[i].listPlan).contains(s.made[i].tool)))
  // A script has one script API, from its start to its end. Two calls of
  // one tool in one script are both functions of the script, or both are
  // not, with a change of the mode between them or with none.
  val OneApiInScript = s.made.indices().forall(i=>s.made.indices().forall(j=>
    s.made[i].script!=s.made[j].script or s.made[i].tool!=s.made[j].tool or s.made[i].shown==s.made[j].shown))
  val ModeSafe = PlanStartsNoWriter and NoWriterRunsInPlan and AgentHasFullTools and PlanKeepsReaders and PlanRefusalTellsMode
    and RequestHasItsMode and ShownToolIsInList and ListToolIsShown and OneApiInScript
  // The rules of the runtime model still hold.
  val Safe = ModeSafe and tl::Safe

  def lastMade:Made = s.made[s.made.length()-1]
  def lastStart = tl::l.starts[tl::l.starts.length()-1]
  def lastAnswer = tl::l.answers[tl::l.answers.length()-1]
  def lastRequest = tl::l.requests[tl::l.requests.length()-1]
  // The model made two calls, with the tools `a` and `b`.
  action called(plan:bool,script:Set[int],a:str,b:str):bool = initWith(plan,script).then(Response(true,a,b))
  action granted(p:int):bool = ModelAuthorize(p).then(ModelCurrent(p,true))
  action begun(p:int):bool = granted(p).then(ModelReserve(p)).then(Begin(p))
  action kidGranted(c:int):bool = Authorize(c).then(AnswerCurrent(c,true))
  action kidBegun(c:int):bool = kidGranted(c).then(Reserve(c)).then(BeginNested(c))
  // A fixed run with a fault name states the invariant that the old rule
  // breaks. plan_mode_api_cases.tsv has the runs of each old rule.

  // No old rule is on.
  pure val CLEAN = FAULT=="none" and RUNTIME_FAULT=="none"
  // A fixed run that an old rule cannot take starts and stops here.
  action skip = initWith(false,Set())

  // The view of Sawyer and the lists of the runtime model agree.
  run viewTest = initWith(false,Set()).expect(not(CLEAN) or Set(true,false).forall(plan=>
    TOOLS.union(Set("exec")).forall(tool=>viewOf(tl::entry(listOfMode(plan),runtimeName(tool)))
      ==(if(tool=="exec") (if(plan) "limited" else "own") else runTools(plan).get(tool)))))
  // Plan mode starts during a run. A `write` call of that run waits with
  // its grant. The call is asked again, and the list refuses it: the cause
  // tells that the list withholds the tool.
  // The old rules: the run kept its list, and the call started. The refusal
  // had the cause of a wrong name.
  run planInRunTest = called(false,Set(),"write","write").then(begun(0)).then(granted(1)).then(Toggle)
    .then(if(FAULT=="run_tools") ModelReserve(1) else granted(1))
    .expect((FAULT!="run_tools" or not(PlanStartsNoWriter))
      and (RUNTIME_FAULT!="unknown_cause" or not(PlanRefusalTellsMode))
      and (not(CLEAN) or (Safe and tl::tool(1).status=="suppressed" and lastAnswer.kind==2
        and lastAnswer.cause=="withheld")))
  // Plan mode starts between the dispatch reservation of a `write` call
  // and the start of its tool. The tool does not start. The call gets the
  // result "not run", which is a known result.
  // The old rule of the runtime: the controller started a call with a grant
  // that did not bind the session.
  run reservedInPlanTest = called(false,Set(),"write","read").then(granted(0)).then(ModelReserve(0)).then(Toggle)
    .then(Begin(0))
    .expect((RUNTIME_FAULT!="stale_start" or not(NoWriterRunsInPlan))
      and (not(CLEAN) or (Safe and tl::l.starts.length()==0 and tl::l.unrun==Set(0))))
    .then(if(CLEAN) ParentEnd(0) else Idle).expect(not(CLEAN) or (Safe and tl::tool(0).status=="not_run"))
  // The same order for a `write` call of a script. The script gets the
  // result "not run" for that call, and it runs on.
  run reservedInScriptTest = called(false,Set(0),"read","read").then(begun(0)).then(Call(0,"write")).then(kidGranted(0))
    .then(Reserve(0)).then(Toggle).then(BeginNested(0))
    .expect((RUNTIME_FAULT!="stale_start" or not(NoWriterRunsInPlan))
      and (not(CLEAN) or (Safe and tl::l.starts.length()==1 and tl::l.kidsUnrun==Set(0))))
    .then(if(CLEAN) Complete(0) else Idle).expect(not(CLEAN) or (Safe and tl::status(0)=="not_run" and scriptRuns(0)))
  // Plan mode starts during a script. A `write` call of the script waits
  // with its grant. The list refuses it. A later `bash` call of the script
  // starts the limited tool.
  // The old rules: the run kept its list. A call of a script had the list
  // at the start of the script.
  run planInScriptTest = if(FAULT=="held_tools") skip else
    called(false,Set(0),"read","read").then(begun(0)).then(Call(0,"write")).then(kidGranted(0))
    .then(Toggle).then(if(FAULT=="run_tools") Reserve(0) else kidGranted(0).then(Reserve(0)))
    .expect((FAULT!="run_tools" or not(PlanStartsNoWriter))
      and (RUNTIME_FAULT!="parent_list" or not(PlanStartsNoWriter))
      and (not(CLEAN) or (Safe and tl::status(0)=="suppressed" and lastAnswer.cause=="withheld")))
    .then(Call(0,"bash")).then(if(CLEAN) kidBegun(1) else Idle)
    .expect(not(CLEAN) or (Safe and lastMade.shown and lastStart.nested and lastStart.impl==2))
  // Agent mode starts during a run in plan mode. A `write` call of that run
  // did not start. It gets the full tool.
  // The old rule: the run kept the read-only view, and the list refused the
  // call.
  run agentInRunTest = called(true,Set(),"read","write").then(begun(0)).then(Toggle).then(granted(1))
    .expect(FAULT!="run_tools" or not(AgentHasFullTools))
    .then(if(CLEAN) ModelReserve(1).then(Begin(1)) else Idle)
    .expect(not(CLEAN) or (Safe and lastStart.impl==1 and lastStart.name=="removed"))
  // Agent mode starts during a script of a run in plan mode. That script
  // keeps its script API. A script that starts after the change has the
  // full API, and its `write` call starts.
  // The old rule: plan mode removed tools from the one script API, and they
  // did not return.
  run agentInScriptTest = if(FAULT=="no_script_in_plan") skip else
    called(true,Set(0,1),"read","read").then(begun(0)).then(Call(0,"write"))
    .expect(not(CLEAN) or (Safe and not(lastMade.shown)))
    .then(Toggle).then(Call(0,"write"))
    .expect((FAULT!="live_mode" or not(OneApiInScript)) and (not(CLEAN) or (Safe and not(lastMade.shown))))
    .then(begun(1)).then(Call(1,"write"))
    .expect((FAULT!="narrowed_in_place" or not(ListToolIsShown)) and (not(CLEAN) or (Safe and lastMade.shown)))
    .then(if(CLEAN) kidBegun(0) else Idle)
    .expect(not(CLEAN) or (Safe and lastStart.nested and lastStart.name=="removed" and lastStart.impl==1))
  // A script in plan mode has the tools of the read-only view, and it gets
  // the limited `bash`.
  // The old rules: the read-only view had no `exec`. The script API had
  // the tools of the full list. `exec` held the tools of the full list.
  run scriptInPlanTest = called(true,Set(0),"read","read")
    .then(if(FAULT=="no_script_in_plan") granted(0) else begun(0).then(Call(0,"bash")))
    .expect((FAULT!="no_script_in_plan" or not(PlanKeepsReaders)) and (FAULT!="held_tools" or not(PlanStartsNoWriter)))
    .then(if(CLEAN) kidBegun(0) else Idle).expect(not(CLEAN) or (Safe and lastStart.impl==2))
    .then(if(FAULT=="no_script_in_plan") Idle else Call(0,"write"))
    .expect((FAULT!="built_once" or not(ShownToolIsInList)) and (not(CLEAN) or (Safe and not(lastMade.shown))))
  // A script that started in agent mode keeps the full script API in plan
  // mode. The runtime refuses its `write` call.
  // The old rule: the script API followed the mode during a script.
  run apiInScriptTest = called(false,Set(0),"read","read").then(begun(0)).then(Call(0,"write"))
    .expect(not(CLEAN) or Safe)
    .then(Toggle).then(Call(0,"write"))
    .expect((FAULT!="live_mode" or not(OneApiInScript)) and (not(CLEAN) or lastMade.shown))
    .then(if(CLEAN) kidGranted(1) else Idle)
    .expect(not(CLEAN) or (Safe and tl::status(1)=="suppressed" and lastAnswer.cause=="withheld"))
  // The mode changes between two model requests of a run. The next request
  // has the tools and the system text of the new mode.
  run requestTest = called(false,Set(),"read","read").then(begun(0)).then(begun(1))
    .then(ParentEnd(0)).then(ParentEnd(1)).then(Pair).then(Toggle).then(NextModel)
    .expect((FAULT!="run_tools" or not(RequestHasItsMode))
      and (not(CLEAN) or (Safe and lastRequest.tools==1 and lastRequest.text==1)))
  // Two changes in one run: plan mode starts, and then agent mode starts
  // again. The `write` call that waits gets the full tool.
  run thereAndBackTest = called(false,Set(),"read","write").then(begun(0)).then(granted(1)).then(Toggle)
    .then(Toggle).then(if(CLEAN) begun(1) else Idle)
    .expect(not(CLEAN) or (Safe and lastStart.impl==1 and lastStart.name=="removed"))

  // The seeds of the bounded searches. `initStart` is each start of a run.
  // Each other seed is a seed of the runtime model with the state of
  // Sawyer for it. Each seed test shows that real actions reach it.
  val view = {lists:tl::view,mode:s}
  pure def seedOf(plan:bool,script:Set[int],made:List[Made]):State =
    {plan:plan,first:plan,script:script,kept:TOOLS,marks:[],made:made}
  pure def madeAt(plan:bool,tool:str):Made =
    {script:0,tool:tool,shown:true,sent:true,held:false,listPlan:plan,plan:plan}
  pure val MODE_QUEUED = seedOf(false,Set(),[])
  pure val MODE_SCRIPT = seedOf(false,Set(0),[madeAt(false,"write"),madeAt(false,"bash")])
  pure val MODE_PLAN = seedOf(true,Set(0),[madeAt(true,"bash")])
  action initStart = init
  // Agent mode. A direct `write` call waits with its grant beside a tool
  // that runs.
  action initQueued = all {tl::initQueued,s'=MODE_QUEUED}
  run seedQueuedTest = called(false,Set(),"read","write").then(begun(0)).then(granted(1))
    .expect(view=={lists:tl::SEED_QUEUED,mode:MODE_QUEUED} and Safe)
  // Agent mode. A script made a `write` call and a `bash` call. The first
  // one has its grant. A direct `write` call waits.
  action initScript = all {tl::initScript,s'=MODE_SCRIPT}
  run seedScriptTest = called(false,Set(0),"read","write").then(begun(0)).then(Call(0,"write"))
    .then(Call(0,"bash")).then(kidGranted(0))
    .expect(view=={lists:tl::SEED_SCRIPT,mode:MODE_SCRIPT} and Safe)
  // Plan mode. A script made a `bash` call. A direct `write` call waits.
  action initPlan = all {tl::initLimited,s'=MODE_PLAN}
  run seedPlanTest = called(true,Set(0),"read","write").then(begun(0)).then(Call(0,"bash"))
    .expect(view=={lists:tl::SEED_LIMITED,mode:MODE_PLAN} and Safe)
  // Agent mode. The round ended, and the next model request waits.
  action initPaired = all {tl::initPaired,s'=MODE_QUEUED}
  run seedPairedTest = called(false,Set(),"read","write").then(begun(0)).then(ParentEnd(0))
    .then(ModelAuthorize(1)).then(ModelCurrent(1,false)).then(Pair)
    .expect(view=={lists:tl::SEED_PAIRED,mode:MODE_QUEUED} and Safe)
}
// END PROTOCOL
module plan_mode_api { import plan_mode_api_protocol(FAULT="none",RUNTIME_FAULT="none").* }
