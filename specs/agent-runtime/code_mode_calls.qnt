// The tool calls of a code mode script.
//
// A call of a script is a nested call of one `exec` call. This model does
// not describe the rules of a nested call. It imports the sawyer-runtime model
// `specs/kernel/nested.qnt` as the instance `rt`, and that model imports the
// model of the round. The grant before each start, the order of the calls, the
// barriers of cancel and steer, the limit of the runtime, the abort request at
// the end of a tool, and recovery have one definition, in the runtime.
//
// This model adds the parts of Sawyer:
// - The script: it makes calls, runs code, waits, and ends. It ends with a
//   return, an exception, the time limit, the call limit, or a cancellation.
//   The memory limit and an engine failure both count as an exception.
// - The clock of the script. It stops only while the script only waits for
//   a decision: it runs no code, and no tool of it runs.
// - `exec`: it gives the runtime only a call of the script API, and no
//   call after the abort signal of the run. It has a limited number of places
//   for the calls of one script. A call above that number waits for a place,
//   and `exec` gives it to the runtime later, or not at all.
// - The failure report. `exec` tells the model which calls a script
//   made before it failed, each with its end. The list is the answer of the
//   runtime to a close, and `exec` gives its result after that answer.
// - The policy of the run. "native" decides at once. "host" is ACP mode: the
//   adapter sends a question to the client, and the client answers.
// - The ACP adapter at a cancel request or a disconnect: it takes no answer
//   of the client, it denies each question that waits, it denies each new
//   question, and then it sends the abort.
// - The kind of the tool of each call. "read" is a read-only tool of Sawyer.
//   "write" is `write` or `edit`: an exclusive tool, so the runtime starts
//   it only when it can run alone. "remote" is a tool of a configured MCP
//   server.
// - The effect of a `write`, and its end. The tool has an effect after it
//   opens its file. An error after that open is an unknown result, and each
//   other error is a known result. The tool does not read its abort signal.
// - The stop of a run at an unknown result. Sawyer stops a run when a call
//   of the model has an unknown result.
//
// Each of the two model calls of the round is an `exec` call or a direct
// tool call. Thus the model has two scripts at the same time, and a script
// beside a direct tool call.
module code_mode_protocol {
  import runtime_types.* from "../../../shared/agent-runtime/specs/kernel/types"
  const policy: str
  const fault: str
  // The places of `exec` for the calls of one script: the calls that the
  // runtime has with no end, at the same time. The call limit of this model
  // is 2. Thus with 2 places no call waits for a place, and with 1 place the
  // second call of a script can wait.
  const places: int
  // Each constant of the runtime model is one old rule. All are off here.
  // `nested_gen.py --import` of the runtime writes this list, and the gate
  // checks it: see check.sh.
  import nested_protocol(SKIP_GRANT=false,RUN_DENIED=false,IGNORE_BARRIER=false,IGNORE_PAUSE=false,IGNORE_PARENT=false,KEEP_UNSTARTED=false,END_WITH_RUNNING=false,KEEP_PARENT=false,EARLY_UNKNOWN=false,IGNORE_UNKNOWN=false,WAIT_FOR_SIBLING=false,REPLAY_ON_RESTART=false,ACCEPT_STALE=false,IGNORE_ORDER=false,PARENT_SCOPE=false,WAIT_EXCLUSIVE=false,NO_NEST_LIMIT=false,EARLY_RECONCILE=false,CLOSE_WAITS=false,ABORT_IS_DONE=false,SILENT_RECOVERY=false,RECONCILE_PARENT=false,DROP_HELD=false,ABORT_BEFORE_CLOSE=false,RECONCILE_RUNNING=false,LIST_BY_TOOL=false,LIST_FROM_LOG=false,REFUSE_EXCLUSIVE=false,INHERIT_MODE=false,BESIDE_NESTED=false,BESIDE_MODEL=false,START_NESTED_BESIDE=false,START_MODEL_BESIDE=false,WAITS_UNGRANTED=false,LATER_FIRST=false,BESIDE_CLOSED=false,ABORT_ON_SEAL=false,LIST_AT_CLOSE=false,POLICY_CHANGES=1) as rt from "../../../shared/agent-runtime/specs/kernel/nested"
  // The time limit of a script, in ticks of its clock.
  pure val TIME_LIMIT = 2
  // The call limit of a script. In Sawyer it is lower than the limit of the
  // runtime. The runtime model has one limit, so both are equal here.
  pure val CALL_LIMIT = rt::NEST_LIMIT
  pure val TICKS = 4
  // One call that a script made. `signal`: the run had its abort signal.
  // `api`: the tool is in the script API. `reached`: the runtime recorded it.
  // `over`: the clock of the script was at the time limit.
  type Made = {script:int, signal:bool, api:bool, reached:bool, over:bool}
  // One answer that the host policy holds while it asks the client. sent:
  // the adapter sent the question to the client.
  type Question = {slot:int, ticket:Ticket, cancelled:bool, sent:bool}
  // One decision. `by`: "policy", "client", or "adapter". `cancelled`: the
  // adapter had a cancel request or a disconnect.
  type Decision = {slot:int, ticket:Ticket, by:str, allow:bool, cancelled:bool}
  // One effect: a tool opened its file. slot: the nested call of that tool.
  // -1: `exec` made the effect with no call to the runtime.
  type Effect = {script:int, slot:int}
  // One end of the tool of a `write` call. effect: the tool had its effect.
  // error: the tool gave an error. known: the runtime got a known result.
  type End = {slot:int, effect:bool, error:bool, known:bool}
  // role: "script" for an `exec` call, and "tool" for a direct tool call.
  // cause: how the script ended. "none", "return", "exception", "time",
  //   "calls", or "cancel".
  // queued: the calls that the script made, and that wait for a place in
  //   `exec`, each with the kind of its tool. The runtime does not have
  //   them.
  // kinds: the kind of the tool of each call that the runtime recorded.
  // effects: history, each effect of a tool. ends: history, each end of the
  //   tool of a `write` call.
  // begun: the `write` calls whose tool runs: the tool adapter polled the
  //   tool, and the call had no abort at that poll.
  // late: history, the `write` calls that had an abort at the first poll
  //   of the adapter.
  // stopped: Sawyer stopped the run at an unknown result.
  // busy: the script runs code. If not, it waits for its calls.
  // ticks: the time that passed while the script ran. counted: the part that
  //   its clock counted. waited: the part in which the script only waited:
  //   a call of it waited for its start, it ran no code, and no tool of it ran.
  // reported: the scripts for which `exec` wrote its failure report.
  // report: the list of the calls in that report.
  // before: dispatches with no end at the seal. This history is not the wait set.
  // scanned: parents that read their notices. pending: the notices they found.
  type State = {before:Set[int],scanned:Set[int],pending:Set[int],role:int -> str, cause:int -> str, busy:int -> bool, calls:int -> int,
    queued:int -> List[str], ticks:int -> int, counted:int -> int, waited:int -> int,
    made:List[Made], questions:List[Question], decisions:List[Decision],
    cancelAsked:bool, signal:bool, reported:Set[int], report:int -> List[rt::Listed],
    kinds:int -> str, effects:List[Effect], ends:List[End], begun:Set[int], late:Set[int], stopped:bool}
  var c: State
  pure def start(role1:str):State = {before:Set(),scanned:Set(),pending:Set(),
    role:Map(0->"script",1->role1),cause:rt::CALLS.mapBy(_=>"none"),
    busy:rt::CALLS.mapBy(_=>false),calls:rt::CALLS.mapBy(_=>0),queued:rt::CALLS.mapBy(_=>[]),
    ticks:rt::CALLS.mapBy(_=>0),
    counted:rt::CALLS.mapBy(_=>0),waited:rt::CALLS.mapBy(_=>0),made:[],questions:[],decisions:[],
    cancelAsked:false,signal:false,reported:Set(),report:rt::CALLS.mapBy(_=>[]),
    kinds:rt::SLOTS.mapBy(_=>"read"),effects:[],ends:[],begun:Set(),late:Set(),stopped:false}
  // `exec` is a parallel tool, and a direct tool call of this model is
  // one too. The old plan gave `exec` an exclusive grant, so that a
  // `write` of a script ran alone. With it, a second script does not start
  // while a script runs.
  pure val EXCLUSIVE_SCRIPT = fault=="exclusive_script"
  action initWith(role1:str):bool = all {
    rt::initWith(EXCLUSIVE_SCRIPT,EXCLUSIVE_SCRIPT and role1=="script"),c'=start(role1)}
  action init = {nondet role1=Set("script","tool").oneOf(); initWith(role1)}

  // The script of `p` runs: its `exec` call runs, and it did not end.
  def active(p:int):bool = c.role.get(p)=="script" and rt::runs(p) and c.cause.get(p)=="none"
  // The calls of `p` whose tool did not start: they wait for a decision,
  // for a pause, or for an earlier call.
  def waits(p:int):int = rt::kids(p).filter(k=>rt::UNSTARTED.contains(rt::status(k))).size()
  // The script only waits: a call of it waits for its start, it runs no
  // code, and no tool of it runs.
  def onlyWaits(p:int):bool = not(c.busy.get(p)) and waits(p)>0 and rt::runningOf(p).size()==0
  // The clock stops only while the script only waits. The old rule stopped
  // it at each waiting call, also while a tool of the script ran.
  def counts(p:int):bool =
    if(fault=="count_wait") true
    else if(fault=="stop_beside_tool") c.busy.get(p) or waits(p)==0
    else not(onlyWaits(p))
  def overTime(p:int):bool = c.counted.get(p)>=TIME_LIMIT
  // The script can do its next step.
  def free(p:int):bool = active(p) and not(overTime(p)) and not(c.signal)
  // The calls of `p` that the runtime has with no end.
  def flying(p:int):int = rt::kids(p).filter(k=>rt::UNSTARTED.contains(rt::status(k)) or rt::status(k)=="running").size()
  // The places of `exec` that the calls of `p` have. A call gives its
  // place back at its end, also at an end with no start. The old rule kept
  // the place of a call that ended with no start.
  def placed(p:int):int = if(fault!="queue_leak") flying(p)
    else rt::kids(p).filter(k=>rt::status(k)!="done" and rt::status(k)!="uncertain").size()
  // `exec` has a place for the next call of `p` that waits.
  def hasPlace(p:int):bool = placed(p)<places
  // The number of calls of `p` that wait for a place.
  def queuedOf(p:int):int = c.queued.get(p).length()
  // The kind of the tool of nested call `k`.
  def kind(k:int):str = c.kinds.get(k)
  // Nested call `k` is a call of `write` or of `edit`.
  def writes(k:int):bool = rt::status(k)!="absent" and kind(k)=="write"
  // The tool of nested call `k` opened its file: it has an effect.
  def opened(k:int):bool = c.effects.listAny(e=>e.slot==k)
  // The tool of `write` call `k` runs: see `Begins`.
  def begun(k:int):bool = c.begun.contains(k)
  action keep = c'=c
  // The current authorization of a nested call.
  def auth(k:int):Ticket = rt::child(k).auth

  // The script starts to run code, or it waits for its calls.
  action Think(p:int):bool = all {free(p),not(c.busy.get(p)),rt::Idle,c'=c.with("busy",c.busy.set(p,true))}
  action Wait(p:int):bool = all {active(p),c.busy.get(p),rt::Idle,c'=c.with("busy",c.busy.set(p,false))}
  // An MCP call uses the same clock after the engine exits. Replace the
  // saved outcome at the deadline, even if a restart prevents Close.
  action Tick(p:int):bool = {
    val elapsed=c.counted.get(p)+(if(counts(p)) 1 else 0)
    all {active(p) or draining(p),not(overTime(p)),c.ticks.get(p)<TICKS,rt::Idle,
      c'=c.with("ticks",c.ticks.set(p,c.ticks.get(p)+1))
        .with("counted",c.counted.set(p,elapsed))
        .with("cause",if(rt::sealed(p) and elapsed>=TIME_LIMIT) c.cause.set(p,"time") else c.cause)
        .with("waited",if(onlyWaits(p)) c.waited.set(p,c.waited.get(p)+1) else c.waited)}
  }
  // The script makes a call. `exec` answers at once, with no call to the
  // runtime, in two cases: the run has its abort signal, or the tool is not
  // in the script API. Above the call limit, the engine ends the script.
  // A call with no free place waits for one: see `Send`. The calls of a
  // script keep their order, so a call also waits behind a call that waits.
  // The runtime can refuse the call too: then it records nothing.
  // `tool` is the kind of the tool. `exec` does not tell the runtime the
  // mode of a call: the runtime reads it from the tool. `write` and `edit`
  // are exclusive tools, so the nested call of one gets an exclusive grant.
  // Two old rules. The call of a `write` got a parallel grant. `exec`
  // held the tool, and it made the effect with no call to the runtime.
  pure def exclusive(tool:str):bool = tool=="write" and fault!="write_parallel"
  action CallOf(p:int,api:bool,tool:str):bool = {
    val over=c.calls.get(p)>=CALL_LIMIT
    val local=(c.signal and fault!="late_call") or (not(api) and fault!="api")
    val owns=not(local) and tool=="write" and fault=="own_effect"
    val queues=not(local) and not(owns) and (not(hasPlace(p)) or queuedOf(p)>0)
    val sent=not(local) and not(owns) and not(queues)
    val recorded=not(over) and sent and rt::admits(p)
    val made=c.made.append({script:p,signal:c.signal,api:api,reached:recorded,over:overTime(p)})
    all {active(p),not(overTime(p)) or fault=="over_time",
      if(over) StopScript(p,if(c.signal) "cancel" else "calls",made)
      else all {
        if(sent) rt::Nest(p,exclusive(tool)) else rt::Idle,
        c'=c.with("calls",c.calls.set(p,c.calls.get(p)+1))
          .with("queued",if(queues) c.queued.set(p,c.queued.get(p).append(tool)) else c.queued)
          .with("kinds",if(recorded) c.kinds.set(rt::n.made,tool) else c.kinds)
          .with("effects",if(owns) c.effects.append({script:p,slot:-1}) else c.effects)
          .with("made",if(queues) c.made else made)}}
  }
  // A call of a read-only tool.
  action Call(p:int,api:bool):bool = CallOf(p,api,"read")
  // A place is free, and `exec` takes the next call that waits for it.
  // The script made that call at an earlier time. Thus `exec` makes the
  // checks of a call again: it gives the call to the runtime only if the
  // clock of the script is below the time limit and the run has no abort
  // signal. If not, the call gets its answer from `exec`, and the
  // runtime gets nothing. The old rules made each check only when the script
  // made the call. A script that ended has no call that waits: see `Finish`.
  action Send(p:int):bool = {
    val stopped=(overTime(p) and fault!="queue_over_time") or (c.signal and fault!="queue_after_signal")
    val tool=if(queuedOf(p)>0) c.queued.get(p).head() else "read"
    val recorded=not(stopped) and rt::admits(p)
    all {aSend(p),
      if(stopped) rt::Idle else rt::Nest(p,exclusive(tool)),
      c'=c.with("queued",c.queued.set(p,c.queued.get(p).tail()))
        .with("kinds",if(recorded) c.kinds.set(rt::n.made,tool) else c.kinds)
        .with("made",if(stopped) c.made
          else c.made.append({script:p,signal:c.signal,api:true,reached:recorded,over:overTime(p)}))}
  }
  // Save the outcome and seal entry for every tool kind. With no outstanding
  // MCP request, the empty scan and close are part of this step.
  def hasRemote(p:int):bool = rt::kids(p).exists(k=>kind(k)=="remote" and not(rt::ENDS.contains(rt::status(k))))
  action StopScript(p:int,cause:str,made:List[Made]):bool = {
    val immediate=if(cause=="calls") fault=="calls_immediate_close" else fault=="immediate_close"
    all {
      if(cause=="time" or cause=="cancel" or immediate or not(hasRemote(p))) rt::Close(p) else rt::Seal(p),
      c'=atStop(p,cause).with("cause",c.cause.set(p,cause)).with("queued",c.queued.set(p,[]))
        .with("before",c.before.union(rt::runningOf(p))).with("made",made)}
  }
  // Only an attempt above the call limit can give the cause "calls".
  action Finish(p:int,cause:str):bool = all {active(p),
    if(c.signal) cause=="cancel"
    else if(overTime(p)) cause=="time" or (fault=="late_success" and cause=="return")
    else ENDS.contains(cause),
    StopScript(p,cause,c.made)}
  // The host posts the notice before entry. A scan never waits for approval.
  // The fault reads the notices while a new dispatch can still enter.
  def aScan(p:int):bool = not(c.scanned.contains(p)) and
    (rt::sealed(p) or (fault=="early_scan" and active(p) and hasRemote(p)))
  action Scan(p:int):bool = all {aScan(p),rt::Idle,
    c'=c.with("scanned",c.scanned.union(Set(p)))
      .with("pending",c.pending.union(rt::runningOf(p).filter(k=>kind(k)=="remote")))}
  def draining(p:int):bool = rt::sealed(p) and rt::runningOf(p).exists(k=>c.pending.contains(k))
  def aClose(p:int):bool = rt::sealed(p) and (c.signal or (overTime(p) and fault!="ignore_limit")
    or (c.scanned.contains(p) and not(draining(p))))
  action Close(p:int):bool = all {aClose(p),rt::Close(p),
    c'=c.with("cause",c.cause.set(p,if(c.signal) "cancel" else c.cause.get(p)))}
  // A pre-seal dispatch can already have passed the entry check. A later
  // dispatch gets a known refusal. The runtime also checks the first poll.
  def lateDispatch(k:int):bool = rt::status(k)=="running" and not(c.before.contains(k))
    and (rt::sealed(rt::child(k).parent) or rt::n.closing.contains(rt::child(k).parent))
  def canEnter(k:int):bool = fault=="late_entry" or (rt::startAllowed(k) and not(rt::n.closing.contains(rt::child(k).parent)))
  def refusedEntry(k:int):bool = lateDispatch(k) and not(canEnter(k))
  action RefuseEntry(k:int):bool = all {refusedEntry(k),rt::Complete(k,true),keep}
  // Outcomes that the engine can give without a limit or a cancel.
  pure val ENDS = Set("return","exception")
  // The ends of a script that failed. `exec` reports the calls of such
  // a script to the model.
  pure val FAILS = Set("exception","time","calls","cancel")
  def failed(p:int):bool = c.role.get(p)=="script" and FAILS.contains(c.cause.get(p))
  // The old rule of the report: `exec` writes it when the script stops,
  // from what it has at that moment. A call that runs then has no end in
  // the report. The list is the list of the runtime at the commit of the
  // close.
  def atStop(p:int,cause:str):State = if(fault=="report_at_stop" and FAILS.contains(cause))
    c.with("reported",c.reported.union(Set(p))).with("report",c.report.set(p,rt::listed(p,rt::suppressed(rt::kids(p)))))
    else c
  // `exec` can write the report of script `p`: the runtime has the
  // answer of the close, so each call of the script has its end. A second
  // old rule read the list from the result message of the call. The runtime
  // writes that message after the result of `exec`, so that report
  // never comes.
  def aReport(p:int):bool = failed(p) and not(c.reported.contains(p))
    and (if(fault=="report_from_message") rt::n.messages.contains(p) else rt::closeReady(p))
  // A `write` that waited for its turn at the end of the script did not
  // start. The report gives it the end of the runtime, so the model knows
  // that the file has no change. The old rule gave it the end of a tool
  // that ran.
  def told(list:List[rt::Listed]):List[rt::Listed] = if(fault!="waiting_as_failed") list
    else list.foldl([],(l,e)=>l.append(if(e.end=="suppressed" and kind(e.call)=="write") {call:e.call,end:"done"} else e))
  // `exec` takes the answer of the close, and it writes the report from
  // that list. The step and the list are those of the runtime model.
  action Report(p:int):bool = all {aReport(p),
    if(fault=="report_from_message") rt::Idle else rt::CloseAnswer(p),
    c'=c.with("reported",c.reported.union(Set(p)))
      .with("report",c.report.set(p,told(if(fault=="report_from_message") rt::n.results.get(p) else rt::closeList(p))))}
  // The result of `exec` commits. The runtime refuses it while a nested
  // call of that script runs. The result of a script that failed has the
  // report, so it comes after the report.
  action Return(p:int):bool = all {c.role.get(p)=="script",c.cause.get(p)!="none",not(rt::sealed(p)),
    not(failed(p)) or c.reported.contains(p),rt::ParentEnd(p,true),keep}
  // A direct tool call ends.
  action ToolEnd(p:int,known:bool):bool = all {c.role.get(p)=="tool",rt::ParentEnd(p,known),keep}

  // The runtime started `write` call `k`, and the tool adapter of Sawyer
  // did not poll its tool.
  def aBegins(k:int):bool = writes(k) and rt::status(k)=="running" and not(begun(k))
  // The tool adapter of Sawyer polls the tool of a `write` call for the
  // first time. It reads the abort signal of the call one time, before it
  // starts the tool. With an abort, the tool does not run: the call ends
  // with a known error, and the file has no change. With no abort, the tool
  // runs, and a later abort does not end it: see `WriteEnds`. The runtime
  // gives no order for this poll and a stop of the run, so this model has
  // each order. The old rule: the adapter started the tool with no read of
  // the signal.
  action Begins(k:int):bool = {
    val refused=(not(canEnter(k)) and not(stops(k))) or (stops(k) and fault!="start_after_abort")
    all {aBegins(k),
      if(refused) rt::Complete(k,true) else rt::Idle,
      c'=c.with("begun",if(refused) c.begun else c.begun.union(Set(k)))
        .with("late",if(stops(k)) c.late.union(Set(k)) else c.late)
        .with("ends",if(refused) c.ends.append({slot:k,effect:false,error:true,known:true}) else c.ends)}
  }
  // The tool of a `write` call opens its file, with truncate. Its effect
  // starts here: the file has a different content from this step on.
  action Opens(k:int):bool = all {writes(k),rt::status(k)=="running",begun(k),not(opened(k)),rt::Idle,
    c'=c.with("effects",c.effects.append({script:rt::child(k).parent,slot:k}))}
  // The tool adapter of Sawyer gives the runtime the end of a `write`. A
  // result is known. An error before the effect is known: the file has no
  // change. An error after the open is not known: the file can have a part
  // of the new content. Two old rules. Each error was a known result. Each
  // error was an unknown result, so a wrong path stopped the run.
  def knownEnd(k:int,error:bool):bool = not(error)
    or (if(opened(k)) fault=="error_is_known" else fault!="early_unknown")
  // The tool of a `write` call ends. It has a result only after its effect.
  // It does not read its abort signal, so an abort request does not end it:
  // it ends with this step, also after an abort request.
  action WriteEnds(k:int,error:bool):bool = all {writes(k),rt::status(k)=="running",begun(k),error or opened(k),
    rt::Complete(k,knownEnd(k,error)),
    c'=c.with("ends",c.ends.append({slot:k,effect:opened(k),error:error,known:knownEnd(k,error)}))}
  // A call of the model has an unknown result.
  def unknownCall:bool = rt::CALLS.exists(p=>rt::tool(p).status=="uncertain")
  // Sawyer stops a run at the first unknown result of a call of the model.
  // The reader of the events of the run does it: it sends the cancel
  // request of the runtime and the abort signal, in one step. No client
  // asked for it, and no adapter denied a question before it. A call of a
  // script with an unknown result gives its `exec` call an unknown
  // result at the end of that call, so the stop comes after that end. Until
  // the stop, the run continues: a call that waited can start.
  // javiermuniz/sawyer-runtime#23 is the issue.
  def aStopUnknown:bool = unknownCall and not(c.stopped)
  action StopUnknown = all {aStopUnknown,
    if(rt::round.cancelled) rt::Idle else rt::Cancel,
    c'=c.with("signal",true).with("stopped",true)}

  // The policy decides a nested call that the runtime sent to it. The
  // native policy decides at once. The host policy sends a question to the
  // client, and it holds its answer to the runtime. The runtime gets no
  // answer during that time, so the call stays in its authorization. After
  // a cancel request or a disconnect, the adapter denies the question and
  // sends nothing.
  // The runtime has one more answer: a host can tell it that the call waits
  // for a person. No policy of Sawyer gives that answer. `NoWaitingAnswer`
  // checks this. The fault `waiting_answer` gives that answer.
  action Decide(k:int,allow:bool):bool = {
    val asks=policy=="host" and fault!="skip"
    val closed=c.cancelAsked and fault!="no_auto_deny"
    val published=fault!="lost_question"
    all {aDecide(k),
      if(not(asks)) all {rt::AnswerCurrent(k,if(allow) 0 else 2),
        c'=decision(k,"policy",allow)}
      else if(closed) all {rt::AnswerCurrent(k,2),
        c'=decision(k,"adapter",false)}
      else all {if(fault=="waiting_answer") rt::AnswerCurrent(k,1) else rt::Idle,
        c'=c.with("questions",c.questions.append({slot:k,ticket:auth(k),cancelled:c.cancelAsked,sent:published}))}}
  }
  // The state with one more decision for the current authorization of `k`.
  def decision(k:int,by:str,allow:bool):State = c.with("decisions",
    c.decisions.append({slot:k,ticket:auth(k),by:by,allow:allow,cancelled:c.cancelAsked}))
  // The policy holds its answer for the current authorization of `k`.
  def held(k:int):bool = rt::status(k)=="authorizing"
    and c.questions.listAny(q=>q.slot==k and q.ticket==auth(k))
  // The client has the question for that answer.
  def asked(k:int):bool = c.questions.listAny(q=>q.slot==k and q.ticket==auth(k) and q.sent)
  // The client answers a question that waits. The adapter takes no answer
  // after a cancel request or a disconnect.
  action ClientAnswer(k:int,allow:bool):bool = all {held(k),asked(k),
    not(c.cancelAsked) or fault=="late_allow",
    rt::AnswerCurrent(k,if(allow) 0 else 2),
    c'=decision(k,"client",allow)}
  // The client sends `session/cancel`, or its connection ends.
  action ClientCancel = all {not(c.cancelAsked),rt::Idle,c'=c.with("cancelAsked",true)}
  // The adapter denies a question that waits.
  action Refuse(k:int):bool = all {aRefuse(k),rt::AnswerCurrent(k,2),
    c'=decision(k,"adapter",false)}
  // The calls with a held answer: they wait for the client.
  def waiting:Set[int] = rt::SLOTS.filter(k=>held(k))
  // The abort of the run has two parts: the abort signal, and the cancel
  // request of the runtime. Each one can come first. The adapter sends them
  // after it denied each question that waits.
  def refused:bool = waiting.size()==0 or fault=="leak"
  action AbortSignal = all {aAbortSignal,rt::Idle,c'=c.with("signal",true)}
  action AbortRun = all {aAbortRun,rt::Cancel,keep}

  // The answers of the policy to a call of the model: Allow (0) and Deny (2).
  // The waiting answer (1) is not one of them: see `NoWaitingAnswer`.
  pure val ANSWERS = if(fault=="waiting_answer") Set(0,1,2) else Set(0,2)
  // The steps of the runtime and of the round that change no part of Sawyer.
  // The tool of a `write` call ends with `WriteEnds`.
  action Kernel = all {keep, any {
    {nondet k=rt::SLOTS.oneOf(); any {rt::Authorize(k),rt::Reserve(k)}},
    {nondet k=rt::SLOTS.oneOf(); nondet gave=Set(true,false).oneOf(); all {not(writes(k)),not(refusedEntry(k)),rt::Complete(k,gave)}},
    {nondet p=rt::CALLS.oneOf(); any {rt::ModelAuthorize(p),rt::ModelReserve(p),rt::Reconcile(p)}},
    {nondet g=rt::round.offers.oneOf(); nondet kind=ANSWERS.oneOf(); rt::ModelAnswer(g,kind)},
    {nondet tools=Set(true,false).oneOf(); rt::Response(tools)},
    rt::Schedule,rt::Suppress,rt::PolicyChange,rt::Steer,rt::Pause,rt::Resume,rt::FollowUp,rt::Pair,
    rt::NextModel,rt::Restart}}
  // The step has three parts. A model that imports this one gives a call of
  // a script and an answer of the client conditions of its own: see
  // code_mode_display.qnt.
  pure val KINDS = Set("read","write","remote")
  action callStep = {nondet p=rt::CALLS.oneOf(); nondet flag=Set(true,false).oneOf(); nondet tool=KINDS.oneOf()
    CallOf(p,flag,tool)}
  action answerStep = {nondet k=rt::SLOTS.oneOf(); nondet allow=Set(true,false).oneOf(); ClientAnswer(k,allow)}
  action otherStep = any {
    {nondet p=rt::CALLS.oneOf(); any {Think(p),Wait(p),Tick(p),Scan(p),Close(p),Return(p),Report(p)}},
    {nondet p=rt::CALLS.oneOf(); nondet flag=Set(true,false).oneOf(); ToolEnd(p,flag)},
    {nondet p=rt::CALLS.oneOf(); nondet cause=ENDS.union(Set("time","cancel")).oneOf(); Finish(p,cause)},
    {nondet p=rt::CALLS.oneOf(); Send(p)},
    {nondet k=rt::SLOTS.oneOf(); nondet allow=Set(true,false).oneOf(); Decide(k,allow)},
    {nondet k=rt::SLOTS.oneOf(); Refuse(k)},
    {nondet k=rt::SLOTS.oneOf(); nondet error=Set(true,false).oneOf(); any {RefuseEntry(k),Begins(k),Opens(k),WriteEnds(k,error)}},
    ClientCancel,AbortSignal,AbortRun,StopUnknown,Kernel
  }
  action step = any {callStep,answerStep,otherStep}

  def decided(r:rt::Start,by:str):bool = c.decisions.listAny(d=>d.slot==r.call and d.ticket==r.grant.ticket
    and d.by==by and d.allow)
  // Each tool of a script starts with an Allow decision of the policy of the
  // run. In ACP mode, that decision is an answer of the client.
  val PolicyDecides = rt::n.starts.listAll(r=>decided(r,if(policy=="host") "client" else "policy"))
  // After a cancel request or a disconnect, no decision is an Allow, and
  // the client gets no question.
  val NoAllowAfterCancel = c.decisions.listAll(d=>not(d.allow and d.cancelled and d.by!="policy"))
  val NoQuestionAfterCancel = c.questions.listAll(q=>not(q.cancelled))
  // No policy of Sawyer gives the runtime a waiting answer: not for a call
  // of the model, and not for a nested call. This reads each answer that
  // the runtime accepted. Thus the status "waiting" of the runtime is a
  // path that Sawyer does not use.
  val NoWaitingAnswer = rt::round.authAccepted.listAll(a=>a.kind!=1) and rt::n.accepted.listAll(a=>a.kind!=1)
  // The runtime gets only a call of the script API, and no call after the
  // abort signal of the run.
  val ScriptApiOnly = c.made.listAll(m=>not(m.reached) or m.api)
  val NoCallAfterSignal = c.made.listAll(m=>not(m.reached) or not(m.signal))
  // A script makes a limited number of calls.
  val CallLimit = rt::CALLS.forall(p=>c.role.get(p)!="script" or rt::kids(p).size()<=CALL_LIMIT)
  // The time limit ends a script only after that much time outside a wait
  // for a decision.
  val WaitIsNotCounted = rt::CALLS.forall(p=>c.cause.get(p)!="time"
    or c.ticks.get(p)-c.waited.get(p)>=TIME_LIMIT)
  // The clock counts all the time in which the script does not only wait.
  // Thus a tool of the script that runs beside a waiting call uses the time.
  val RunTimeIsCounted = rt::CALLS.forall(p=>c.counted.get(p)+c.waited.get(p)>=c.ticks.get(p))
  // A script at its time limit makes no call, and `exec` gives the
  // runtime no call of it that waited for a place. Its next step is its end.
  val NoCallAfterTimeLimit = c.made.listAll(m=>not(m.over))
  // A script whose clock reached the time limit never ends with a result.
  val NoSuccessAtTimeLimit = rt::CALLS.forall(p=>not(c.cause.get(p)=="return" and overTime(p)))
  val NoRemoteAbortAtScriptEnd = c.before.forall(k=>kind(k)!="remote" or not(rt::n.aborted.contains(k))
    or Set("time","cancel").contains(c.cause.get(rt::child(k).parent)))
  val NoEffectStartsAfterScriptEnd = rt::running.forall(k=>not(lateDispatch(k) and canEnter(k)))
  val LimitEndsWait = rt::CALLS.forall(p=>not(rt::sealed(p) and (overTime(p) or c.signal)) or aClose(p))
  // Progress, as enabledness. Each answer that the policy holds has a
  // question that the client can answer, or the adapter denies it.
  val WaitHasQuestion = policy!="host" or waiting.forall(k=>asked(k))
  // Only a dispatched MCP call can delay close after the scan.
  val EndedScriptCloses = rt::CALLS.forall(p=>c.cause.get(p)=="none" or not(rt::runs(p))
    or rt::n.closing.contains(p) or aScan(p) or draining(p) or aClose(p))
  // Progress, as enabledness. A call that waits for a place does not wait
  // while the runtime has no call of its script with no end: `exec` can
  // take it. This reads the calls of the runtime, not the places.
  val QueueMoves = rt::CALLS.forall(p=>not(active(p)) or queuedOf(p)==0 or flying(p)>0 or aSend(p))
  // A model with one place for each call of the call limit has no call that
  // waits for a place. Thus the queue adds no state to such a model. The
  // search of a model with 2 places proves this. A model with 1 place does
  // not have this rule: the fixed runs `Queued` show a call that waits.
  val NoQueueWithPlaces = places<CALL_LIMIT or rt::CALLS.forall(p=>queuedOf(p)==0)
  // The report that `exec` wrote for a script that failed is the list
  // of the runtime: each nested call of the script, in the order of the
  // calls, each with its end. The records of the runtime and the result
  // message of the call agree with it. This reads history: `report` is the
  // list that `exec` wrote. The rule is `isResultList` of the runtime
  // model, which that model uses for the answer of a close.
  val ReportIsKernelList = c.reported.forall(p=>rt::isResultList(p,c.report.get(p)))
  // Progress, as enabledness. A script that ended, with no call that runs,
  // can give its result: `exec` can write the report, or the result can
  // commit. Thus the report waits only for the receipt of a call that runs.
  val ResultComes = rt::CALLS.forall(p=>not(c.role.get(p)=="script" and c.cause.get(p)!="none"
    and rt::n.executing.contains(p) and rt::runningOf(p).size()==0) or aScan(p) or aClose(p) or aReport(p) or aReturn(p))
  // The abort signal of the adapter finds no question that waits for the
  // client: the adapter denied each one first, so each waiting call has its
  // answer. The stop at an unknown result is not a step of the adapter. The
  // cancel request of that stop ends a call that waits: the runtime
  // suppresses it.
  val NoWaitAtSignal = not(c.signal) or c.stopped or waiting.size()==0
  // The tool of a `write` call runs alone: no other nested call runs. The
  // runtime gives the rule for an exclusive nested call, and its model has
  // the calls of the model that run beside it: see `ExclusiveAlone` there.
  val WriteRunsAlone = rt::running.forall(k=>not(writes(k)) or rt::running==Set(k))
  // An error of a `write` after its effect is an unknown result. The run
  // stops, and the user checks the file.
  val ErrorAfterEffectIsUnknown = c.ends.listAll(e=>not(e.error and e.effect) or not(e.known))
  // Progress. An error of a `write` before its effect is a known result,
  // and a result is known. Thus a wrong path or a refusal of the file
  // system does not stop the run.
  val ErrorBeforeEffectIsKnown = c.ends.listAll(e=>e.known or (e.error and e.effect))
  // Each effect is the effect of a nested call. `exec` makes no effect
  // by itself: the runtime cannot see such an effect, so it cannot keep an
  // exclusive call alone. This is the contract of a tool that makes nested
  // calls.
  val EffectIsOfACall = c.effects.listAll(e=>e.slot>=0)
  // An `exec` call that runs has a parallel grant. Thus two scripts run
  // at the same time.
  val ScriptIsParallel = rt::CALLS.forall(p=>not(c.role.get(p)=="script" and rt::runs(p)) or not(rt::tool(p).exclusive))
  // A `write` call with an abort at the first poll of the adapter has no
  // effect: its tool did not run. Thus a `write` that the runtime starts
  // after an unknown result changes no file, if the stop of the run comes
  // before that poll. javiermuniz/sawyer-runtime#23 is the issue for the
  // other order: the runtime does not hold a start after an unknown result.
  val AbortAtStartHasNoEffect = c.effects.listAll(e=>not(c.late.contains(e.slot)))
  // Progress, as enabledness. A tool with an abort request can end: it is
  // a step that the run takes by itself. The tool of a `write` call that
  // runs is the exception: it ends with its own steps. A `write` call with
  // no first poll of the adapter can have that poll, and the call ends at
  // it. Thus the answer of a close does not wait for the time limit of a
  // tool.
  val AbortEndsCall = rt::SLOTS.forall(k=>not(stops(k)) or aStopped(k) or (writes(k) and (begun(k) or aBegins(k))))
  val CodeSafe = PolicyDecides and NoAllowAfterCancel and NoQuestionAfterCancel and NoWaitingAnswer and NoWaitAtSignal and ScriptApiOnly
    and NoCallAfterSignal and CallLimit and WaitIsNotCounted and RunTimeIsCounted and NoCallAfterTimeLimit
    and NoSuccessAtTimeLimit and NoRemoteAbortAtScriptEnd and NoEffectStartsAfterScriptEnd and LimitEndsWait
    and WaitHasQuestion and EndedScriptCloses and QueueMoves and NoQueueWithPlaces and ReportIsKernelList
    and ResultComes
    and WriteRunsAlone and ErrorAfterEffectIsUnknown and ErrorBeforeEffectIsKnown and EffectIsOfACall
    and ScriptIsParallel and AbortEndsCall and AbortAtStartHasNoEffect
  // The rules of the runtime still hold under the script and the adapter.
  val Safe = CodeSafe and rt::Safe

  // The steps that a real run takes by itself, with no input between them:
  // the runtime schedules, the policy decides, the adapter denies and
  // aborts, an aborted tool ends, and a result commits. The replay on a real
  // run uses them: see code_mode_calls_trace.qnt. The four actions of the
  // adapter and of the policy read their definition here.
  def inTools:bool = rt::round.phase=="tools"
  // A weaker form of `rt::canRespond`, which the runtime model exports.
  def aResponse:bool = rt::round.phase=="model" and rt::tool(0).status=="absent"
  // A weaker form of `rt::canModelAuthorize(p)`, which the runtime model exports.
  def aModelAuthorize(p:int):bool = inTools and rt::tool(p).status=="pending"
  def aModelGrant(p:int):bool = rt::tool(p).status=="authorizing"
  // A weaker form of `rt::canModelReserve(p)`, which the runtime model exports.
  def aModelReserve(p:int):bool = inTools and rt::tool(p).status=="prepared"
  def aSchedule:bool = inTools and rt::CALLS.exists(p=>rt::runs(p)) and (rt::staleAny or rt::hasEffect)
  def aDecide(k:int):bool = rt::status(k)=="authorizing" and not(held(k))
  def aRefuse(k:int):bool = c.cancelAsked and held(k)
  def aAbortSignal:bool = c.cancelAsked and refused and not(c.signal)
  def aAbortRun:bool = c.cancelAsked and refused and not(rt::round.cancelled)
  def aFinish(p:int):bool = active(p) and c.signal
  // `exec` takes a call that waits for a place when a place is free.
  def aSend(p:int):bool = active(p) and queuedOf(p)>0 and hasPlace(p)
  // The tool of nested call `k` runs, and it has an abort request or the
  // abort signal of the run.
  def stops(k:int):bool = rt::status(k)=="running" and (rt::n.aborted.contains(k) or c.signal)
  // A tool with an abort request ends, and its kind gives the end:
  // - "read": the tool adapter of Sawyer drops the tool. It gives a known
  //   receipt: an error result.
  // - "remote": the call to the MCP server ends. The server possibly did
  //   the work, so the result is not known.
  // - "write": the tool does not read the abort signal. See `WriteEnds`.
  // The old rule: a tool of an MCP server did not end at its abort request.
  def aStopped(k:int):bool = stops(k) and not(writes(k)) and not(fault=="abort_ignored" and kind(k)=="remote")
  // The receipt of a tool that ended at its abort request is a known result.
  def stopKnown(k:int):bool = kind(k)!="remote" or refusedEntry(k)
  def aDirectStopped:bool = c.role.get(1)=="tool" and rt::runs(1) and c.signal
  def aReturn(p:int):bool = not(rt::sealed(p)) and c.role.get(p)=="script" and c.cause.get(p)!="none" and rt::runs(p)
    and rt::runningOf(p).size()==0 and (not(failed(p)) or c.reported.contains(p))
  // Each call of the round has its end. The runtime then pairs the results:
  // it writes the result message of each call, with the list of its nested
  // calls. After that step, the real run takes the last answer of the model
  // and ends. The model stops at the pair: `ended`.
  pure val ENDED = Set("done","suppressed")
  def settledAll:bool = rt::CALLS.forall(p=>ENDED.contains(rt::tool(p).status))
  // The run ended after the stop at an unknown result: no call of the model
  // runs, and no nested call runs. The runtime does not pair the results of
  // a round with an unknown result. Thus such a run has no `ended` state,
  // and the kernel keeps the records of its calls.
  def halted:bool = c.stopped and rt::round.cancelled and rt::running.size()==0
    and rt::CALLS.forall(p=>ENDED.contains(rt::tool(p).status) or rt::tool(p).status=="uncertain")
  // The round can pair: the runtime model gives the condition of
  // `rt::Pair`, so this model has no copy of it.
  def aPair:bool = rt::canPair
  // The order of the stop at an unknown result in a real run. This order is
  // an observation of the code of today, and not a contract of the runtime:
  // the search of this model keeps each order. The replay uses this one.
  // - The reader of the events of the run makes the stop, and the run takes
  //   each step that the commit of the unknown result enables before that.
  //   Thus the runtime starts a `write` that waited for the end of the
  //   script before the stop: see `StopUnknown`.
  // - The runner of the runtime gives the events of a pass before it
  //   schedules the tool of that pass, and the run takes no step during the
  //   stop. Thus the first poll of that `write` comes after the stop: see
  //   `Begins`. The tool does not run.
  def anyAuto:bool = runAuto or aStopUnknown or rt::SLOTS.exists(k=>aBegins(k))
  def runAuto:bool = aResponse or aSchedule or aAbortSignal or aAbortRun or aDirectStopped or aPair
    or rt::CALLS.exists(p=>aModelAuthorize(p) or aModelGrant(p) or aModelReserve(p) or aFinish(p) or aReturn(p)
      or aScan(p) or aClose(p) or aSend(p) or aReport(p))
    or rt::SLOTS.exists(k=>refusedEntry(k) or aDecide(k) or aRefuse(k) or aStopped(k))
  action Automatic = any {
    all {aResponse,rt::Response(true),keep},
    all {aSchedule,rt::Schedule,keep},
    all {aPair,rt::Pair,keep},
    AbortSignal,AbortRun,
    all {not(runAuto),StopUnknown},
    all {aDirectStopped,ToolEnd(1,true)},
    {nondet p=rt::CALLS.oneOf(); any {
      all {aModelAuthorize(p),rt::ModelAuthorize(p),keep},
      all {aModelGrant(p),rt::ModelCurrent(p,0),keep},
      all {aModelReserve(p),rt::ModelReserve(p),keep},
      all {aFinish(p),Finish(p,"cancel")},
      all {aReturn(p),Return(p)},
      Scan(p),Close(p),Send(p),Report(p)}},
    {nondet k=rt::SLOTS.oneOf(); any {
      RefuseEntry(k),Decide(k,true),Refuse(k),
      all {not(aStopUnknown),Begins(k)},
      all {aStopped(k),rt::Complete(k,stopKnown(k)),keep}}}
  }
  // The steps of the adapter after a cancel request: it denies each
  // question that waits, and it sends the two parts of the abort. The
  // adapter does them in one handler, and the run does not continue during
  // that handler. The cancel request of the runtime is a barrier at once:
  // the kernel raises the epoch when it admits the control. The search of
  // this model keeps each order of these steps and the steps of the run,
  // which is a wider behavior. The replay takes these steps first: see
  // code_mode_calls_trace.qnt.
  def aCancelPart:bool = aAbortSignal or aAbortRun or rt::SLOTS.exists(k=>aRefuse(k))
  action CancelPart = any {AbortSignal,AbortRun,{nondet k=rt::SLOTS.oneOf(); Refuse(k)}}
  // The inputs of the replay: one step of a script, of the client, or of a
  // tool. The engine can refuse a call above the limit even in a full round.
  def open:int = rt::SLOTS.filter(k=>rt::UNSTARTED.contains(rt::status(k)) or rt::status(k)=="running").size()
  action InCall(p:int,api:bool,tool:str):bool = all {active(p),not(c.signal),
    c.calls.get(p)>=CALL_LIMIT or open<rt::PARALLEL,CallOf(p,api,tool)}
  action InFinish(p:int,cause:str):bool = all {ENDS.contains(cause),Finish(p,cause)}
  // Two inputs of a fixed run of the replay. Time passes for a script. A
  // script returns when its clock is at the time limit, and `exec` ends
  // it with the cause "time".
  action InTick(p:int):bool = Tick(p)
  action InLate(p:int):bool = all {overTime(p),not(c.signal),Finish(p,"time")}
  action InAnswer(k:int,allow:bool):bool = all {not(c.cancelAsked),ClientAnswer(k,allow)}
  action InProceed(k:int):bool = all {rt::status(k)=="running",not(writes(k)),rt::Complete(k,true),keep}
  // Two inputs for the tool of a `write` call: it opens its file, and it
  // ends.
  action InOpens(k:int):bool = Opens(k)
  action InWriteEnd(k:int,error:bool):bool = WriteEnds(k,error)
  action InDirectEnd = all {c.role.get(1)=="tool",rt::runs(1),ToolEnd(1,true)}
  // The client cancels a run. After the end of the run, a cancel has no
  // effect, and the replay does not send one.
  action InCancel = all {rt::CALLS.exists(p=>rt::runs(p)),ClientCancel}
  action InSteer = all {rt::CALLS.exists(p=>rt::runs(p)),not(c.cancelAsked),rt::Steer,keep}
  action InIdle = all {rt::Idle,keep}
  def useful:bool = rt::CALLS.exists(q=>active(q) or rt::runs(q)) or rt::running.size()>0
  // Names for a module that imports this one. It does not see `rt`.
  pure val SCRIPTS = rt::CALLS
  pure val NESTED = rt::SLOTS
  def slot(k:int):str = rt::status(k)
  def call(p:int):str = rt::tool(p).status
  def reached:int = rt::n.made
  // The runtime paired the results of the round. A real run ends then.
  def ended:bool = rt::round.phase=="ready"
  // The nested calls in the result message of call `p`, each with its end.
  def listed(p:int):List[rt::Listed] = rt::n.results.get(p)
  def nestedRunning:int = rt::running.size()
  def abortRequest(k:int):bool = rt::n.aborted.contains(k)
  // The call of the model that made nested call `k`.
  def parentOf(k:int):int = rt::child(k).parent
  // The owner of the run. A restart gives the run a new owner.
  def owner:int = rt::round.owner
  // The calls of script `p` that the runtime recorded.
  def reachedOf(p:int):int = c.made.select(m=>m.script==p and m.reached).length()
  // The questions for the current authorization of `k`, as positions in the
  // list of the questions.
  def currentQuestions(k:int):Set[int] = c.questions.indices()
    .filter(i=>c.questions[i].slot==k and c.questions[i].ticket==auth(k))
  // Fixed runs. A run with a fault states the invariant that the fault breaks.
  action K(step:bool):bool = all {step,keep}
  // The kernel closes a call with an unknown result. A model that imports
  // this one uses it in a fixed run.
  action Reconciled(p:int):bool = K(rt::Reconcile(p))
  // The runtime pairs the results of the round.
  action Paired = K(rt::Pair)
  // The tool of nested call `k` ends with an unknown result.
  action Lost(k:int):bool = K(rt::Complete(k,false))
  // Two steps of the scheduler for nested call `k`, for a module that
  // imports this one: it asks the policy, and it starts the tool.
  action Sends(k:int):bool = K(rt::Authorize(k))
  action Starts(k:int):bool = K(rt::Reserve(k))
  // The first model call runs, and the second one waits.
  action begins(role1:str):bool = initWith(role1).then(K(rt::Response(true)))
  action modelGrant(p:int):bool = K(rt::ModelAuthorize(p)).then(K(rt::ModelCurrent(p,0)))
  action firstRuns(role1:str):bool = begins(role1).then(modelGrant(0)).then(K(rt::ModelReserve(0)))
  // Both model calls run. The steps after the first state have numbers, so
  // that a model that imports this one can take them after a state of its
  // own.
  pure val BOTH_STEPS = 7
  action bothStep(i:int):bool = K(if(i==0) rt::Response(true) else if(i==1) rt::ModelAuthorize(0)
    else if(i==2) rt::ModelCurrent(0,0) else if(i==3) rt::ModelAuthorize(1) else if(i==4) rt::ModelCurrent(1,0)
    else if(i==5) rt::ModelReserve(0) else rt::ModelReserve(1))
  action bothRun(role1:str):bool = initWith(role1).then(BOTH_STEPS.reps(i=>bothStep(i)))
  // A script beside a direct tool call makes its first call. The call goes
  // to the policy, and the policy gets an Allow for it.
  action oneCall = firstRuns("tool").then(Call(0,true))
  action oneSent = oneCall.then(K(rt::Authorize(0)))
  action oneDecided = oneSent.then(Decide(0,true))
  // The tool of that call starts.
  action oneRuns = oneCall.then(started(0))
  // The policy of the run allows nested call `k`, and its tool starts.
  action allowed(k:int):bool = K(rt::Authorize(k)).then(Decide(k,true))
    .then(if(policy=="host" and fault!="skip") ClientAnswer(k,true) else K(rt::Idle))
  action started(k:int):bool = allowed(k).then(K(rt::Reserve(k)))
  // A script makes a call, the policy allows it, and the script returns.
  run allowTest = oneRuns.then(K(rt::Complete(0,true)))
    .then(Finish(0,"return")).then(Return(0))
    .expect(Safe and call(0)=="done" and rt::status(0)=="done")
  // The defect of the first version: a call of a script runs with no
  // decision of the client.
  run skipTest = oneRuns
    .expect(PolicyDecides==(fault!="skip") and rt::status(0)=="running")
  // A denied call does not run. The script continues, and it ends later.
  run denyTest = oneSent.then(Decide(0,false))
    .then(if(policy=="host") ClientAnswer(0,false) else K(rt::Idle)).then(K(rt::Reserve(0)))
    .expect(Safe and rt::status(0)=="suppressed" and active(0)).then(Call(0,true)).then(Finish(0,"exception"))
    .then(Report(0)).then(Return(0)).expect(Safe and call(0)=="done" and rt::n.starts.length()==0
      and c.report.get(0)==[{call:0,end:"suppressed"},{call:1,end:"suppressed"}])
  // Two scripts run at the same time, and each one makes a call.
  run twoScriptsTest = bothRun("script").then(Call(0,true)).then(Call(1,true)).then(started(0)).then(started(1))
    .expect(Safe and rt::running.size()==2).then(K(rt::Complete(0,true))).then(K(rt::Complete(1,true)))
    .then(Finish(0,"return")).then(Finish(1,"return")).then(Return(0)).then(Return(1))
    .expect(Safe and call(0)=="done" and call(1)=="done")
  // The time limit ends a script while its tool runs. The tool gets an
  // abort request. `exec` waits for the receipt of the tool, then it
  // writes the report, and then it gives its result.
  run timeLimitTest = oneRuns.then(Tick(0)).then(Tick(0))
    .expect(overTime(0) and active(0)).then(Finish(0,"time"))
    .expect(Safe and rt::n.aborted.contains(0) and rt::status(0)=="running" and not(aReport(0)) and not(aReturn(0)))
    .then(K(rt::Complete(0,true))).expect(Safe and aReport(0) and not(aReturn(0))).then(Report(0))
    .expect(Safe and c.report.get(0)==[{call:0,end:"done"}]).then(Return(0))
    .expect(Safe and call(0)=="done" and c.cause.get(0)=="time")
  run overTimeTest = firstRuns("tool").then(Tick(0)).then(Tick(0)).expect(overTime(0))
    .then(if(fault=="over_time") Call(0,true) else Finish(0,"time"))
    .expect(NoCallAfterTimeLimit==(fault!="over_time"))
  // The answer of a call comes when the clock of the script is at the time
  // limit, and the script returns then. `exec` gives the failure of the
  // time limit, with the report. The script has no result.
  run lateSuccessTest = oneRuns.then(Tick(0)).then(Tick(0)).then(K(rt::Complete(0,true)))
    .expect(overTime(0) and active(0) and rt::status(0)=="done")
    .then(Finish(0,if(fault=="late_success") "return" else "time"))
    .expect(NoSuccessAtTimeLimit==(fault!="late_success") and failed(0)==(fault!="late_success"))
    .then(if(fault=="late_success") K(rt::Idle) else Report(0))
    .expect(fault=="late_success" or c.report.get(0)==[{call:0,end:"done"}]).then(Return(0))
    .expect(call(0)=="done" and (c.cause.get(0)=="time")==(fault!="late_success"))
  // A return is not an end of a script at its time limit.
  run lateReturnRefusedTest = oneRuns.then(Tick(0)).then(Tick(0)).then(K(rt::Complete(0,true)))
    .then(Finish(0,"return")).fail()
  // The clock does not count a wait for a decision. A script that runs
  // code during the wait uses its time.
  run waitTest = oneSent.then(Tick(0)).then(Tick(0))
    .expect((c.counted.get(0)==0)==(fault!="count_wait") and c.waited.get(0)==2)
    .then(if(overTime(0)) Finish(0,"time") else Think(0)).then(if(overTime(0)) K(rt::Idle) else Tick(0))
    .expect(WaitIsNotCounted==(fault!="count_wait") and (c.counted.get(0)==1)==(fault!="count_wait"))
  // A tool of the script runs, and its next call waits for a decision. The
  // script does not only wait, so its clock counts the time.
  run toolWaitTest = oneRuns.then(Call(0,true)).then(Tick(0))
    .expect(waits(0)==1 and rt::runningOf(0).size()==1 and c.waited.get(0)==0)
    .expect(RunTimeIsCounted==(fault!="stop_beside_tool") and (c.counted.get(0)==1)==(fault!="stop_beside_tool"))
  // The script API: `exec` gives the runtime no call for a different
  // tool, and the engine ends a script above the call limit.
  run apiTest = firstRuns("tool").then(Call(0,false))
    .expect(ScriptApiOnly==(fault!="api") and (rt::n.made==0)==(fault!="api") and active(0))
  run callLimitTest = oneCall.then(Call(0,true)).then(Call(0,true))
    .expect(Safe and c.cause.get(0)=="calls" and rt::n.made==2 and rt::n.closing.contains(0))
  // A script fails while one tool of it runs and its next call waits for a
  // decision. The close suppresses the call that waits. The script has no
  // end for the call that runs, so a report at the stop does not have it.
  // The report after the answer of the close has each end, and the result
  // message of the call keeps the same list.
  run reportTest = bothRun("tool").then(Call(0,true)).then(started(0)).then(Call(0,true)).then(Finish(0,"exception"))
    .expect(rt::status(0)=="running" and rt::status(1)=="suppressed" and not(aReturn(0))
      and c.reported.contains(0)==(fault=="report_at_stop") and ReportIsKernelList==(fault!="report_at_stop"))
    .then(K(rt::Complete(0,true))).then(if(fault=="report_at_stop") K(rt::Idle) else Report(0))
    .expect(ReportIsKernelList==(fault!="report_at_stop")
      and (c.report.get(0)==[{call:0,end:"done"},{call:1,end:"suppressed"}])==(fault!="report_at_stop"))
    .then(Return(0)).then(ToolEnd(1,true)).then(Paired)
    .expect(ended and (listed(0)==c.report.get(0))==(fault!="report_at_stop")
      and ReportIsKernelList==(fault!="report_at_stop"))
  // The tool that runs at the stop gives no outcome after its abort
  // request. The report says that its result is not known.
  run reportUnknownTest = oneRuns.then(Finish(0,"exception")).then(K(rt::Complete(0,false))).then(Report(0))
    .expect(Safe and c.report.get(0)==[{call:0,end:"uncertain"}]).then(Return(0))
    .expect(Safe and call(0)=="uncertain")
  // A tool of the script gives no outcome while the script runs. The
  // runtime then refuses each later call of the script, and it records
  // nothing for that call. Thus the report has three different facts: the
  // call with the unknown result is in the list with that end, a call that
  // the runtime had with no start has the end "suppressed", and a call that
  // the runtime refused is not in the list.
  run reportAfterUnknownTest = oneRuns.then(K(rt::Complete(0,false))).then(Call(0,true))
    .expect(Safe and active(0) and rt::n.made==1 and not(c.made[c.made.length()-1].reached))
    .then(Finish(0,"exception")).then(Report(0))
    .expect(Safe and c.report.get(0)==[{call:0,end:"uncertain"}]).then(Return(0))
    .expect(Safe and call(0)=="uncertain")
  // A second call of the script waits for a decision at the unknown result.
  // The runtime suppresses it, and the report has it with that end.
  run reportUnknownSiblingTest = oneRuns.then(Call(0,true)).then(K(rt::Complete(0,false)))
    .expect(Safe and rt::status(1)=="suppressed")
    .then(Finish(0,"exception")).then(Report(0))
    .expect(Safe and c.report.get(0)==[{call:0,end:"uncertain"},{call:1,end:"suppressed"}])
  // A script with no call fails. The report is an empty list. A report
  // from the result message never comes, and the result waits for it.
  run reportEmptyTest = firstRuns("tool").then(Finish(0,"exception"))
    .expect(ResultComes==(fault!="report_from_message") and aReport(0)==(fault!="report_from_message")
      and not(aReturn(0)))
    .then(if(fault=="report_from_message") K(rt::Idle) else Report(0))
    .expect(c.reported.contains(0)==(fault!="report_from_message") and c.report.get(0)==[])
  // The call limit and a cancel end a script too, and each one has a report.
  run reportLimitTest = oneCall.then(Call(0,true)).then(Call(0,true)).expect(failed(0) and aReport(0))
    .then(Report(0)).expect(Safe and c.report.get(0)==[{call:0,end:"suppressed"},{call:1,end:"suppressed"}])
    .then(Return(0)).expect(Safe and call(0)=="done")
  run reportCancelTest = oneRuns.then(ClientCancel).then(AbortSignal).then(Finish(0,"cancel")).then(AbortRun)
    .expect(Safe and not(aReport(0))).then(K(rt::Complete(0,true))).then(Report(0))
    .expect(Safe and c.report.get(0)==[{call:0,end:"done"}])
  // A script that returns has no report.
  run noReportTest = oneRuns.then(K(rt::Complete(0,true))).then(Finish(0,"return"))
    .expect(Safe and not(aReport(0)) and aReturn(0)).then(Return(0)).expect(Safe and c.reported==Set())
  // A cancel request while a question waits. The adapter denies the
  // question, and then it sends the abort. `exec` ends its script. A
  // call that the script makes after the abort signal does not reach the
  // runtime.
  run cancelTest = oneDecided
    .then(ClientCancel).then(if(policy=="host" and fault!="leak" and fault!="skip") Refuse(0) else K(rt::Idle)).then(AbortSignal)
    .expect(NoWaitAtSignal==(fault!="leak")).then(Call(0,true))
    .expect(NoCallAfterSignal==(fault!="late_call")).then(Finish(0,"cancel")).then(AbortRun)
    .expect(c.cause.get(0)=="cancel" and (rt::n.starts.length()==0 or policy=="native" or fault=="skip"))
  // After a cancel request, the adapter denies a new question, and it takes
  // no answer of the client.
  run cancelFirstTest = firstRuns("tool").then(ClientCancel).then(Call(0,true)).then(K(rt::Authorize(0)))
    .then(Decide(0,true)).expect(NoQuestionAfterCancel==(fault!="no_auto_deny" or policy!="host"))
  run lateAnswerTest = oneDecided
    .then(ClientCancel).then(if(fault=="late_allow") ClientAnswer(0,true) else K(rt::Idle))
    .expect(NoAllowAfterCancel==(fault!="late_allow"))
  // The runtime waits for the host. The client has a question for it.
  run questionTest = oneDecided
    .expect(WaitHasQuestion==(fault!="lost_question") and (policy!="host" or fault=="skip" or held(0))
      and NoWaitingAnswer and (policy!="host" or fault=="skip" or rt::status(0)=="authorizing"))
  // The policy holds its answer. It does not tell the runtime that the call
  // waits.
  run waitingAnswerTest = oneDecided
    .expect(NoWaitingAnswer==(fault!="waiting_answer") and (policy!="host" or fault=="skip"
      or rt::status(0)==(if(fault=="waiting_answer") "waiting" else "authorizing")))
  // A second prompt during a script is a steer. The runtime refuses each
  // later call of the script, and the script still ends.
  run steerTest = oneCall.then(K(rt::Steer)).then(Call(0,true))
    .expect(Safe and rt::n.made==1 and c.made.length()==2 and not(c.made[1].reached)).then(K(rt::Schedule))
    .expect(rt::status(0)=="suppressed").then(Finish(0,"return")).then(Return(0)).expect(Safe and call(0)=="done")
  // A direct tool call ends with no known result beside a script. The
  // calls of the script still start.
  run besideTest = bothRun("tool").then(ToolEnd(1,false)).then(Call(0,true)).then(K(rt::Schedule))
    .expect(Safe and rt::status(0)=="authorizing" and call(1)=="uncertain")
  // A restart: the script is gone, and no call is replayed.
  run restartTest = oneRuns.then(Call(0,true)).then(K(rt::Restart))
    .expect(Safe and not(active(0)) and rt::status(0)=="uncertain" and rt::status(1)=="suppressed")
  // The runs of `write` and of a tool of an MCP server.
  // Two scripts each call `write`, and the policy allows both calls.
  action twoWriters = bothRun("script").then(CallOf(0,true,"write")).then(CallOf(1,true,"write"))
    .then(allowed(0)).then(allowed(1))
  pure val RIGHT_MODE = fault!="write_parallel"
  // The runtime starts one `write` at a time. The second one waits for the
  // end of the first script: after its `write`, that script works again.
  // javiermuniz/sawyer-runtime#18 is the issue. The old rule: both tools
  // ran at the same time.
  run writersTest = twoWriters.then(K(rt::Reserve(0))).then(K(rt::Reserve(1)))
    .expect(WriteRunsAlone==RIGHT_MODE and rt::status(0)=="running" and (rt::status(1)=="prepared")==RIGHT_MODE
      and rt::child(0).exclusive==RIGHT_MODE)
    .then(Begins(0)).then(Opens(0)).then(WriteEnds(0,false)).then(K(rt::Reserve(1)))
    .expect(rt::status(0)=="done" and (rt::status(1)=="prepared")==RIGHT_MODE)
    .then(Finish(0,"return")).then(Return(0)).then(K(rt::Reserve(1)))
    .then(Begins(1)).then(Opens(1)).then(WriteEnds(1,false))
    .then(Finish(1,"return")).then(Return(1))
    .expect(call(0)=="done" and call(1)=="done" and c.effects==[{script:0,slot:0},{script:1,slot:1}]
      and c.ends.length()==2 and c.ends.listAll(e=>e.known and e.effect))
  // A `write` of a script waits while a different call of the model works:
  // here a script that only reads. It starts after the end of that script.
  // A read of the second script runs beside the first script.
  run writeWaitsForScriptTest = bothRun("script").then(CallOf(0,true,"read")).then(CallOf(1,true,"write"))
    .then(started(0)).then(allowed(1)).then(K(rt::Reserve(1)))
    .expect(Safe and rt::status(0)=="running" and rt::status(1)=="prepared")
    .then(K(rt::Complete(0,true))).then(K(rt::Reserve(1))).expect(Safe and rt::status(1)=="prepared")
    .then(Finish(0,"return")).then(Return(0)).then(K(rt::Reserve(1)))
    .expect(Safe and call(0)=="done" and rt::status(1)=="running")
  // A `write` of a script waits for its turn: a direct tool call runs beside
  // the script. A script that only waits does not use its time. The script
  // then runs code until its time limit, and it ends. The `write` did not
  // start: the close ends it, the report says so, and the file has no
  // change. The old rule of the report gave it the end of a tool that ran.
  run writeWaitsTest = bothRun("tool").then(CallOf(0,true,"write")).then(allowed(0)).then(K(rt::Reserve(0)))
    .expect(rt::status(0)=="prepared" and onlyWaits(0)).then(Tick(0))
    .expect(c.counted.get(0)==0 and c.waited.get(0)==1).then(Think(0)).then(Tick(0)).then(Tick(0))
    .expect(overTime(0) and rt::status(0)=="prepared").then(Finish(0,"time")).then(Report(0))
    .expect(rt::status(0)=="suppressed" and c.effects==[] and ReportIsKernelList==(fault!="waiting_as_failed")
      and (c.report.get(0)==[{call:0,end:"suppressed"}])==(fault!="waiting_as_failed"))
    .then(Return(0)).expect(call(0)=="done" and c.cause.get(0)=="time")
  // An abort request does not end the tool of a `write` that runs. The script ends
  // while the tool runs. The tool makes its effect and ends, and then
  // `exec` writes the report and gives its result.
  run writeAtAbortTest = firstRuns("tool").then(CallOf(0,true,"write")).then(started(0)).then(Begins(0))
    .expect(Safe and rt::status(0)=="running" and begun(0)).then(Finish(0,"exception"))
    .expect(Safe and rt::n.aborted.contains(0) and stops(0) and not(aStopped(0)) and not(aReport(0)))
    .then(Opens(0)).then(WriteEnds(0,false)).then(Report(0))
    .expect(Safe and c.report.get(0)==[{call:0,end:"done"}] and c.effects==[{script:0,slot:0}])
    .then(Return(0)).expect(Safe and call(0)=="done")
  // The tool of a `write` has no result before its effect.
  run resultNeedsEffectTest = firstRuns("tool").then(CallOf(0,true,"write")).then(started(0)).then(Begins(0))
    .then(WriteEnds(0,false)).fail()
  // The tool of a `write` has no effect before the first poll of the
  // adapter.
  run effectNeedsStartTest = firstRuns("tool").then(CallOf(0,true,"write")).then(started(0))
    .then(Opens(0)).fail()
  // An error of a `write` before its effect: a known result, and the script
  // continues. The old rule gave an unknown result.
  run errorBeforeEffectTest = twoWriters.then(K(rt::Reserve(0))).then(Begins(0)).then(WriteEnds(0,true))
    .expect(ErrorBeforeEffectIsKnown==(fault!="early_unknown") and (rt::status(0)=="done")==(fault!="early_unknown")
      and c.effects==[] and active(0))
  // An error of a `write` after its effect: an unknown result. The old rule
  // gave a known error, and the run continued with a file in a state that
  // no one knows.
  run errorAfterEffectTest = twoWriters.then(K(rt::Reserve(0))).then(Begins(0)).then(Opens(0)).then(WriteEnds(0,true))
    .expect(ErrorAfterEffectIsUnknown==(fault!="error_is_known")
      and (rt::status(0)=="uncertain")==(fault!="error_is_known") and active(0))
  // The `write` of the first script has an unknown result. The script ends,
  // and its `exec` call gets an unknown result. Sawyer stops the run at
  // the event of that result. Before the stop, the runtime starts the
  // `write` of the second script: the first script ended, so the call can
  // run alone. javiermuniz/sawyer-runtime#23 is the issue for a rule that
  // holds each later start. The three runs below have the three orders of
  // that start, of the first poll of the tool adapter, and of the stop.
  action firstUnknown = twoWriters.then(K(rt::Reserve(0))).then(Begins(0)).then(Opens(0)).then(WriteEnds(0,true))
    .then(K(rt::Reserve(1))).expect(Safe and rt::status(0)=="uncertain" and rt::status(1)=="prepared" and not(aStopUnknown))
    .then(Finish(0,"exception")).then(Report(0)).expect(Safe and c.report.get(0)==[{call:0,end:"uncertain"}])
    .then(Return(0)).expect(Safe and call(0)=="uncertain" and aStopUnknown and rt::status(1)=="prepared")
  // The first poll comes before the stop: the tool of the second `write`
  // runs. The stop does not end that tool. It changes its file, it ends
  // with a known result, and then the run ends. The runtime permits this
  // order, and the rules of this model hold for it.
  run unknownWriterTest = firstUnknown
    .then(K(rt::Reserve(1))).expect(Safe and rt::status(1)=="running" and aBegins(1))
    .then(Begins(1)).expect(Safe and begun(1) and c.late==Set())
    .then(StopUnknown).expect(Safe and c.signal and c.stopped and rt::round.cancelled and not(aStopped(1)) and aFinish(1))
    .then(Finish(1,"cancel")).then(Opens(1)).then(WriteEnds(1,false)).then(Report(1))
    .expect(Safe and c.report.get(1)==[{call:1,end:"done"}]).then(Return(1))
    .expect(Safe and call(1)=="done" and c.effects==[{script:0,slot:0},{script:1,slot:1}])
  // The stop comes before the first poll: the order of a real run. The
  // adapter finds the abort and does not start the tool. The call ends with
  // a known error, and its file has no change. The old rule: the adapter
  // started the tool, and the file of the second `write` changed after the
  // stop.
  pure val READS_ABORT = fault!="start_after_abort"
  run abortAtStartTest = firstUnknown.then(K(rt::Reserve(1))).then(StopUnknown)
    .expect(rt::status(1)=="running" and stops(1) and aBegins(1) and AbortEndsCall)
    .then(Begins(1))
    .expect(c.late==Set(1) and (rt::status(1)=="done")==READS_ABORT and begun(1)==not(READS_ABORT)
      and AbortAtStartHasNoEffect)
    .then(if(READS_ABORT) K(rt::Idle) else Opens(1))
    .expect(AbortAtStartHasNoEffect==READS_ABORT and (c.effects==[{script:0,slot:0}])==READS_ABORT)
    .then(if(READS_ABORT) K(rt::Idle) else WriteEnds(1,false))
    .then(Finish(1,"cancel")).then(Report(1)).expect(c.report.get(1)==[{call:1,end:"done"}]).then(Return(1))
    .expect(call(1)=="done" and Safe==READS_ABORT)
  // The stop comes before the start of the second `write`: the cancel
  // request of the runtime ends that call with no start.
  run stopBeforeWriterTest = firstUnknown.then(StopUnknown).then(K(rt::Schedule))
    .expect(Safe and rt::status(1)=="suppressed").then(K(rt::Reserve(1)))
    .expect(Safe and rt::status(1)=="suppressed" and c.effects==[{script:0,slot:0}] and not(aBegins(1)))
  // A script reaches its time limit while a call to an MCP server runs. The
  // tool gets its abort request, and it ends with an unknown result. The
  // `exec` call gets an unknown result, and Sawyer stops the run. The
  // old rule: the tool did not end at its abort request, so the answer of
  // the close waited for the time limit of the tool.
  run remoteTimeLimitTest = firstRuns("tool").then(CallOf(0,true,"remote")).then(started(0)).then(Tick(0)).then(Tick(0))
    .expect(overTime(0) and rt::status(0)=="running").then(Finish(0,"time"))
    .expect(rt::n.aborted.contains(0) and AbortEndsCall==(fault!="abort_ignored") and aStopped(0)==(fault!="abort_ignored")
      and not(stopKnown(0)))
    .then(K(rt::Complete(0,stopKnown(0)))).then(Report(0)).expect(c.report.get(0)==[{call:0,end:"uncertain"}])
    .then(Return(0)).expect(call(0)=="uncertain" and c.cause.get(0)=="time" and aStopUnknown)
    .then(StopUnknown).expect(c.signal and rt::round.cancelled and (Safe or fault=="abort_ignored"))
  action remoteGranted = firstRuns("tool").then(CallOf(0,true,"remote")).then(allowed(0))
  action remoteRuns = remoteGranted.then(K(rt::Reserve(0)))
  run immediateCloseTest = remoteRuns.then(Finish(0,"exception"))
    .expect(NoRemoteAbortAtScriptEnd==(fault!="immediate_close"))
  run callsImmediateCloseTest = remoteRuns.then(Call(0,false)).then(Call(0,true))
    .expect(c.cause.get(0)=="calls" and NoRemoteAbortAtScriptEnd==(fault!="calls_immediate_close"))
  run remoteAtExceptionTest = remoteRuns.then(Finish(0,"exception")).then(Scan(0))
    .expect(Safe and draining(0) and not(active(0)) and not(aClose(0)))
    .then(InProceed(0)).then(Close(0)).then(Report(0)).expect(c.report.get(0)==[{call:0,end:"done"}])
    .then(Return(0)).expect(Safe and call(0)=="done" and c.cause.get(0)=="exception" and not(aStopUnknown))
  run waitLimitTest = remoteRuns.then(Tick(0)).then(Finish(0,"return")).then(Scan(0)).then(Tick(0))
    .expect(overTime(0) and LimitEndsWait==(fault!="ignore_limit"))
    .then(if(fault=="ignore_limit") K(rt::Idle) else Close(0))
    .expect((c.cause.get(0)=="time" and aStopped(0))==(fault!="ignore_limit"))
  run earlyScanTest = remoteGranted.then(if(fault=="early_scan") Scan(0) else K(rt::Idle))
    .then(K(rt::Reserve(0))).then(Finish(0,"return"))
    .then(if(fault=="early_scan") Close(0) else Scan(0))
    .expect(NoRemoteAbortAtScriptEnd==(fault!="early_scan") and draining(0)==(fault!="early_scan"))
  run lateEntryTest = remoteGranted.then(Finish(0,"return")).then(K(rt::Reserve(0))).then(Scan(0))
    .expect(draining(0) and lateDispatch(0) and NoEffectStartsAfterScriptEnd==(fault!="late_entry"))
    .then(if(fault=="late_entry") K(rt::Idle) else RefuseEntry(0))
    .expect(aClose(0)==(fault!="late_entry"))
  run approvalOnlyTest = firstRuns("tool").then(CallOf(0,true,"remote")).then(Sends(0)).then(Decide(0,true))
    .then(Finish(0,"return")).then(Scan(0)).expect(Safe and aClose(0)).then(Close(0))
    .expect(Safe and rt::status(0)=="suppressed")
  // A read-only tool with an abort request ends with a known result, and
  // the run does not stop.
  run readAtAbortTest = oneRuns.then(Finish(0,"exception")).expect(Safe and aStopped(0) and stopKnown(0))
    .then(K(rt::Complete(0,stopKnown(0)))).then(Report(0)).then(Return(0))
    .expect(Safe and call(0)=="done" and not(aStopUnknown))
  // `exec` makes no effect by itself: the effect of a `write` comes
  // from its nested call, after the start of that call.
  run ownEffectTest = firstRuns("tool").then(CallOf(0,true,"write"))
    .expect(EffectIsOfACall==(fault!="own_effect") and (rt::n.made==1)==(fault!="own_effect")
      and (c.effects==[])==(fault!="own_effect"))
  // Two scripts run at the same time: `exec` is a parallel tool. With
  // an exclusive grant, the second script does not start.
  run scriptsTogetherTest = initWith("script").then((BOTH_STEPS-1).reps(i=>bothStep(i)))
    .expect(ScriptIsParallel==not(EXCLUSIVE_SCRIPT) and rt::runs(0) and call(1)=="prepared"
      and rt::canModelReserve(1)==not(EXCLUSIVE_SCRIPT))
    .then(if(EXCLUSIVE_SCRIPT) K(rt::Idle) else bothStep(BOTH_STEPS-1))
    .expect(rt::runs(1)==not(EXCLUSIVE_SCRIPT))
  // Seeds for the search. Each one is a seed of the runtime model with the
  // state of Sawyer for it. Each seed test shows that real actions reach it.
  val view = {rt:rt::view,code:c}
  pure val MADE:Made = {script:0,signal:false,api:true,reached:true,over:false}
  pure val CODE_SCRIPTS:State = start("script").with("calls",Map(0->1,1->1)).with("made",[MADE,MADE.with("script",1)])
  pure val CODE_BESIDE:State = start("tool").with("calls",Map(0->1,1->0)).with("made",[MADE])
  action initScripts = all {rt::initParents,c'=CODE_SCRIPTS}
  action initBeside = all {rt::initSibling,c'=CODE_BESIDE}
  // The state is the state of a seed.
  def atScripts:bool = view=={rt:rt::SEED_PARENTS,code:CODE_SCRIPTS}
  def atBeside:bool = view=={rt:rt::SEED_SIBLING,code:CODE_BESIDE}
  run seedScriptsTest = bothRun("script").then(Call(0,true)).then(Call(1,true))
    .expect(atScripts and Safe)
  run seedBesideTest = bothRun("tool").then(ToolEnd(1,false)).then(Call(0,true))
    .expect(atBeside and Safe)
  // A question at the client. No seed of the runtime model has a held
  // answer, because no host of the runtime model holds one. Thus a search
  // from the seed `Question` starts at the seed `Beside`, and it takes
  // these steps first: see prefixed.py. The steps are real actions, so the
  // search is a search of reachable states.
  pure val QUESTION_STEPS = 2
  action toQuestion(i:int):bool = if(i==0) Sends(0) else Decide(0,true)
  run seedQuestionTest = initBeside.then(toQuestion(0)).then(toQuestion(1))
    .expect(policy!="host" or fault=="skip" or (Safe==(fault!="lost_question") and held(0)
      and asked(0)==(fault!="lost_question") and rt::status(0)=="authorizing"))
  // The start of a run with two scripts. A search of an old rule that
  // changes the start of a run starts here.
  action initStart = initWith("script")
  // The seed `Writers`: three calls with a grant, and no tool runs. The
  // second script called a tool of an MCP server and then `write`. The first
  // script called `write`. It is the seed `Beside` of the runtime model. The
  // state of Sawyer for it has the decisions of the policy, and they are
  // different for each policy. Thus a search from this seed starts at
  // `Start`, and it takes these steps first: see prefixed.py.
  pure val ASKS = policy=="host" and fault!="skip"
  pure val DECIDE_STEPS = if(ASKS) 3 else 2
  pure val WRITERS_STEPS = BOTH_STEPS+3+3*DECIDE_STEPS
  action toWriters(i:int):bool = {
    val j=i-BOTH_STEPS-3
    val k=j/DECIDE_STEPS
    val part=j%DECIDE_STEPS
    if(i<BOTH_STEPS) bothStep(i)
    else if(j==-3) CallOf(1,true,"remote")
    else if(j==-2) CallOf(1,true,"write")
    else if(j==-1) CallOf(0,true,"write")
    else if(part==0) Sends(k) else if(part==1) Decide(k,true) else ClientAnswer(k,true)
  }
  action grantedWriters = initStart.then(WRITERS_STEPS.reps(i=>toWriters(i)))
  // A restart clears the seal but gives no result. An MCP call with no
  // receipt and its parent both have an unknown result.
  action sealedRemote = grantedWriters.then(K(rt::Reserve(0))).then(Finish(1,"return"))
  action restartWithoutReceipt = K(rt::Restart).expect(Safe and not(rt::n.gave.contains(1))
    and call(1)=="uncertain" and rt::status(0)=="uncertain" and not(rt::sealed(1)))
  run restartBeforeScanTest = sealedRemote.expect(Safe and aScan(1)).then(restartWithoutReceipt)
  run restartDuringWaitTest = sealedRemote.then(Scan(1)).then(Tick(1))
    .expect(Safe and draining(1) and not(overTime(1))).then(restartWithoutReceipt)
  run restartAtWaitLimitTest = grantedWriters.then(Finish(1,"return")).then(K(rt::Reserve(0))).then(Scan(1))
    .then(Tick(1)).then(Tick(1)).expect(Safe and aClose(1) and c.cause.get(1)=="time")
    .then(restartWithoutReceipt)
  action callLimitWait = grantedWriters.then(K(rt::Reserve(0))).then(Call(1,true)).then(Scan(1))
    .expect(Safe and draining(1) and c.cause.get(1)=="calls")
  run restartAtCallLimitTest = callLimitWait.then(restartWithoutReceipt).expect(c.cause.get(1)=="calls")
  run restartAtCallWaitLimitTest = callLimitWait.then(Tick(1)).then(Tick(1))
    .expect(Safe and aClose(1) and c.cause.get(1)=="time").then(restartWithoutReceipt)
  run seedWritersTest = grantedWriters
    .expect(Safe and rt::view==rt::SEED_BESIDE and kind(0)=="remote" and kind(1)=="write" and kind(2)=="write"
      and rt::SLOTS.forall(k=>k>2 or rt::status(k)=="prepared"))
  // The runs below are for a model with one place: `places` is 1. Their names
  // end with `Queued`. Each other fixed run is for a model with two places.
  // A script makes a second call while its first one runs. The call waits
  // for the place, and the runtime does not have it. `exec` gives it to
  // the runtime when the first call has its end.
  run orderQueued = oneRuns.then(Call(0,true))
    .expect(Safe and queuedOf(0)==1 and rt::n.made==1 and c.made.length()==1 and not(aSend(0)))
    .then(K(rt::Complete(0,true))).expect(aSend(0)).then(Send(0))
    .expect(Safe and queuedOf(0)==0 and rt::n.made==2 and rt::status(1)=="pending" and c.made[1].reached)
  // The clock of the script reaches the time limit while a call waits for
  // a place. The runtime does not get that call.
  run timeLimitQueued = oneRuns.then(Call(0,true)).then(Tick(0)).then(Tick(0))
    .expect(overTime(0) and queuedOf(0)==1).then(K(rt::Complete(0,true))).then(Send(0))
    .expect(NoCallAfterTimeLimit==(fault!="queue_over_time") and (rt::n.made==1)==(fault!="queue_over_time")
      and queuedOf(0)==0)
    .then(Finish(0,"time")).expect(c.cause.get(0)=="time")
  // The run gets its abort signal while a call waits for a place. The
  // runtime has no cancel request at that time, so it does not refuse a call.
  run signalQueued = oneRuns.then(Call(0,true)).then(ClientCancel).then(AbortSignal)
    .then(K(rt::Complete(0,true))).then(Send(0))
    .expect(NoCallAfterSignal==(fault!="queue_after_signal") and (rt::n.made==1)==(fault!="queue_after_signal")
      and queuedOf(0)==0)
  // A denied call gives its place back, and the call that waits can go.
  run leakQueued = oneSent.then(Call(0,true)).expect(queuedOf(0)==1 and Safe)
    .then(Decide(0,false)).then(if(policy=="host") ClientAnswer(0,false) else K(rt::Idle)).then(K(rt::Reserve(0)))
    .expect(rt::status(0)=="suppressed" and QueueMoves==(fault!="queue_leak") and aSend(0)==(fault!="queue_leak"))
  // The end of a script drops a call that waits for a place.
  run endQueued = oneRuns.then(Call(0,true)).then(Finish(0,"exception"))
    .expect(Safe and queuedOf(0)==0 and rt::n.aborted.contains(0)).then(K(rt::Complete(0,true)))
    .then(Report(0)).then(Return(0))
    .expect(Safe and call(0)=="done" and rt::n.made==1 and c.report.get(0)==[{call:0,end:"done"}])
  // A call that waits for a place is a call of the script: the call limit
  // counts it.
  run limitQueued = oneRuns.then(Call(0,true)).then(Call(0,true))
    .expect(Safe and c.cause.get(0)=="calls" and queuedOf(0)==0 and rt::n.made==1)
  // A `write` waits for a place. `exec` gives it to the runtime later,
  // and the call gets the grant of a `write`.
  run kindQueued = oneRuns.then(CallOf(0,true,"write"))
    .expect(Safe and c.queued.get(0)==["write"] and rt::n.made==1)
    .then(K(rt::Complete(0,true))).then(Send(0))
    .expect(Safe and queuedOf(0)==0 and rt::n.made==2 and kind(1)=="write" and rt::child(1).exclusive)
  // The seed for a search with one place: two scripts, each with a call,
  // and a second call of the first script that waits for a place.
  pure val CODE_QUEUE:State = CODE_SCRIPTS.with("calls",Map(0->2,1->1)).with("queued",Map(0->["read"],1->[]))
  action initQueue = all {rt::initParents,c'=CODE_QUEUE}
  def atQueueSeed:bool = view=={rt:rt::SEED_PARENTS,code:CODE_QUEUE}
  run seedQueued = bothRun("script").then(Call(0,true)).then(Call(1,true)).then(Call(0,true))
    .expect(atQueueSeed and Safe)
}
// END PROTOCOL
// ACP mode with host approval: the host policy.
module code_mode_calls { import code_mode_protocol(policy="host", fault="none", places=2).* }
// Print mode and interactive mode: the native policy.
module code_mode_calls_native { import code_mode_protocol(policy="native", fault="none", places=2).* }
// One place for the calls of a script, so a call can wait for a place.
module code_mode_calls_queue { import code_mode_protocol(policy="host", fault="none", places=1).* }
module code_mode_calls_queue_native { import code_mode_protocol(policy="native", fault="none", places=1).* }
