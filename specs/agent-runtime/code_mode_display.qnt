// The display of the calls of a code mode script, and the script API in plan
// mode.
//
// This model does not describe a script or a nested call. It imports
// code_mode_calls.qnt as the instance `cm`, and that model imports the
// runtime model of a nested call. This model adds three parts of Sawyer:
// - The display stream of a run. The run gives its reader the events of the
//   controller for each call of the model, and one event for each new state
//   of a nested call. A feed reads the states of the nested calls from the
//   kernel. The run holds an event of a nested call until the first event of
//   its parent call. It gives each event of the nested calls of a call
//   before the end of that call.
// - The ACP adapter. It takes the events of the stream, and the approval
//   requests of the host policy. The two come on different channels. It
//   writes `tool_call` for a call one time, before each other message for
//   that call, and after the `tool_call` of the parent call. It closes each
//   call with one final `tool_call_update`. The final update of a call
//   with an unknown result has a text of its own. A call of the model with
//   an unknown result gets that update at the end of the turn.
// - The end of a run that Sawyer stopped at an unknown result. The runtime
//   does not pair the results of such a round. The controller gives the end
//   of each call that has one.
// - The script API of a run. In plan mode, `exec` has only the read-only
//   tools. In agent mode it has the full list. The rule and its old rules
//   are in plan_mode_api.qnt. This model puts the rule in one run of the
//   calls model: a call that the API refuses does not reach the runtime.
//
// The display of one run ends at a restart: the run has a new owner then.
//
// A session has more than one round of calls. The imported model has one
// round. Thus this model has a step `Next` that starts the imported model
// again, and that keeps the history of the display:
// - "round": the model gives its calls again in the same run. A call of the
//   model has the id of a call of the round before. The kernel keeps the
//   records of the run, so a nested call gets a new id.
// - "run": the client sends the next prompt. The kernel removed the records
//   of the run before, so a nested call can get an id of that run.
// The model has `PARTS` parts: the first one, and one after a `Next` step.
// Limit: the round before `Next` is complete in the stream, and the adapter
// took each event and each approval request of it. See the README.
module code_mode_display_protocol {
  import runtime_types.* from "../../../shared/agent-runtime/specs/kernel/types"
  const POLICY: str
  const FAULT: str
  // The places of `exec` for the calls of one script: see `places` in
  // the calls model.
  const PLACES: int
  import code_mode_protocol(policy=POLICY, fault="none", places=PLACES) as cm from "./code_mode_calls"
  import plan_mode_view.* from "./plan_mode_api"
  // One event of the display stream.
  // kind: "start", "end", and "recovery" for a call of the model, and
  //   "nested" for a nested call.
  // id: the call of the model, or the id of the nested call: its slot, plus
  //   `shift`.
  // parent: the call of the model that made the nested call.
  // state: the state of a nested call: "pending", "waiting", "running",
  //   "done", "skipped", or "unknown". For "end": the status of the call.
  type Shown = {kind:str, id:int, parent:int, state:str}
  // One message of the ACP adapter. kind: "call" (`tool_call`), "ask"
  // (`session/request_permission`), "update" (`tool_call_update`), or
  // "response" (the answer to the prompt). nested: for a nested call.
  // parent: of a nested call, the call that made it. The id of a nested call
  //   on the wire has the id of its parent. -1 for each other message.
  // status: of an update: "in_progress", "final", or "unknown". "unknown"
  //   is a final update with the text of an unknown result: the call
  //   possibly had an effect, and the reader must check the state.
  // One more kind is a message of the client: "prompt", the next prompt.
  // The first prompt has no message in the list.
  type Sent = {kind:str, nested:bool, id:int, parent:int, status:str}
  // One call that a script made. plan: the mode of the run. api: `exec`
  // had the tool in its script API.
  type Tried = {script:int, tool:str, plan:bool, api:bool}
  // One final update of the adapter. unknown: the call had an unknown
  // result. told: the update had the text of an unknown result.
  type Close = {nested:bool, id:int, unknown:bool, told:bool}
  // rank: the highest state of each nested call that the feed read.
  // held: the events of nested calls that wait for the first event of their
  //   parent call. ready: the events that the run can give.
  // stream: history, the events that the run gave to its reader.
  // took: the adapter took this number of events. asks: the adapter took
  //   this number of approval requests. out: history, its messages.
  // closes: history, the final updates of the adapter.
  // part: the number of `Next` steps. base: the place in `stream` of the
  //   first event of this round. shift: the id of a nested call is its slot
  //   plus this number.
  type Display = {plan:bool, tried:List[Tried], rank:int -> int, held:List[Shown], ready:List[Shown],
    stream:List[Shown], took:int, asks:int, out:List[Sent], closes:List[Close], part:int, base:int, shift:int}
  var d: Display
  pure val ORDER = [0,1,2,3,4]
  pure val FINAL = Set("done","skipped","unknown")
  // The parts of a session in this model.
  pure val PARTS = 2
  pure def fresh(plan:bool):Display = {plan:plan,tried:[],rank:Set(0,1,2,3,4).mapBy(_=>0),held:[],ready:[],
    stream:[],took:0,asks:0,out:[],closes:[],part:0,base:0,shift:0}
  action initWith(role1:str,plan:bool):bool = all {cm::initWith(role1),d'=fresh(plan)}
  action init = {nondet role1=Set("script","tool").oneOf(); nondet plan=Set(true,false).oneOf(); initWith(role1,plan)}
  action keepD = d'=d
  def alive:bool = cm::owner==1

  // The states of a nested call for a reader, in their order. A call that
  // returns to its authorization keeps its state.
  // The stream shows the state of the kernel. While the client decides a
  // question, the host policy of Sawyer holds its answer, so the kernel has
  // the call in its authorization, and the stream shows "pending". The
  // state "waiting" is the waiting answer of a host. No policy of Sawyer
  // gives it: see `NoWaitingAnswer` in the imported model.
  pure def rankOf(status:str):int = if(status=="absent") 0
    else if(Set("pending","authorizing","prepared").contains(status)) 1
    else if(status=="waiting") 2 else if(status=="running") 3 else 4
  pure def stateOf(status:str):str = if(rankOf(status)==1) "pending" else if(status=="suppressed") "skipped"
    else if(status=="uncertain") "unknown" else status
  pure def rankShown(state:str):int = if(state=="pending") 1 else if(state=="waiting") 2
    else if(state=="running") 3 else 4
  def since(from:int,kind:str,p:int):bool = d.stream.indices().exists(i=>i>=from
    and d.stream[i].kind==kind and d.stream[i].id==p)
  // The run gave this event of call `p` in this round.
  def has(kind:str,p:int):bool = since(d.base,kind,p)
  // The run gave the first event of call `p` in this round: its start, or
  // its recovery. The old feed kept the id of each call of the run, so a
  // call with the id of a call of the round before had its first event.
  def opened(p:int):bool = {
    val from=if(FAULT=="stale_opened") 0 else d.base
    since(from,"start",p) or since(from,"recovery",p)
  }
  def ofParent(events:List[Shown],p:int):List[Shown] = events.select(e=>e.parent==p)

  // The feed reads the kernel. It makes one event for each nested call with
  // a higher state. The old rule made an event for each call at each read,
  // so the stream had one state of a call two times.
  def risen(k:int):bool = if(FAULT=="each_read") rankOf(cm::slot(k))>0 and rankOf(cm::slot(k))>=d.rank.get(k)
    else rankOf(cm::slot(k))>d.rank.get(k)
  def behind:bool = alive and cm::NESTED.exists(k=>risen(k))
  def news:List[Shown] = ORDER.select(k=>risen(k))
    .foldl([],(l,k)=>l.append({kind:"nested",id:k+d.shift,parent:cm::parentOf(k),state:stateOf(cm::slot(k))}))
  def passes(e:Shown):bool = opened(e.parent) or FAULT=="early_child"
  action Refresh = all {behind,cm::InIdle,
    d'=d.with("rank",cm::NESTED.mapBy(k=>if(risen(k)) rankOf(cm::slot(k)) else d.rank.get(k)))
      .with("ready",d.ready.concat(news.select(e=>passes(e))))
      .with("held",d.held.concat(news.select(e=>not(passes(e)))))}
  // The controller gives the start of a call that runs or ended, and the
  // recovery of a call with an unknown result. The first event of a call
  // releases the events of its nested calls.
  def aStart(p:int):bool = alive and Set("running","done").contains(cm::call(p)) and not(has("start",p))
  def aRecovery(p:int):bool = alive and cm::call(p)=="uncertain" and not(has("recovery",p))
  def released(p:int):Display = if(FAULT=="keep_held") d
    else d.with("ready",d.ready.concat(ofParent(d.held,p))).with("held",d.held.select(e=>e.parent!=p))
  pure def event(kind:str,p:int,state:str):Shown = {kind:kind,id:p,parent:-1,state:state}
  action YieldStart(p:int):bool = all {aStart(p),cm::InIdle,
    d'=released(p).with("stream",d.stream.append(event("start",p,"")))}
  action YieldRecovery(p:int):bool = all {aRecovery(p),cm::InIdle,
    d'=released(p).with("stream",d.stream.append(event("recovery",p,"")))}
  // The controller gives the end of a call when each call of the round has
  // its end, in the order of the calls. The run gives the end of a call only
  // after each event of its nested calls: the feed read the last state of
  // each one, and the run holds no event of them.
  // Sawyer stopped the run at an unknown result, and the run ended: see
  // `halted` in the imported model. The runtime does not pair the results
  // of that round. The controller then gives the end of each call that has
  // an end, in the order of the calls. A call with an unknown result gets no
  // end: the reader has its recovery event.
  def settledAll:bool = cm::settledAll
  def halted:bool = cm::halted
  def hasEnd(p:int):bool = cm::ENDED.contains(cm::call(p))
  def controllerEnds(p:int):bool = alive and not(has("end",p)) and (cm::call(p)=="suppressed" or has("start",p))
    and (if(halted) hasEnd(p) and cm::SCRIPTS.forall(q=>q>=p or has("end",q) or not(hasEnd(q)))
      else settledAll and cm::SCRIPTS.forall(q=>q>=p or has("end",q)))
  def drained(p:int):bool = cm::NESTED.forall(k=>cm::slot(k)=="absent" or cm::parentOf(k)!=p or not(risen(k)))
    and ofParent(d.held,p).length()==0 and ofParent(d.ready,p).length()==0
  def aEnd(p:int):bool = controllerEnds(p) and (drained(p) or FAULT=="late_child")
  action YieldEnd(p:int):bool = all {aEnd(p),cm::InIdle,
    d'=d.with("stream",d.stream.append(event("end",p,cm::call(p))))}
  def aEmit:bool = alive and d.ready.length()>0
  action Emit = all {aEmit,cm::InIdle,
    d'=d.with("ready",d.ready.tail()).with("stream",d.stream.append(d.ready.head()))}

  // The ACP adapter. `tool_call` announces a call. A call is open from its
  // `tool_call` to its final update. The adapter announces a call that is
  // not open, so a call has one `tool_call` while it is open. A later call
  // with the same id gets a `tool_call` of its own. The adapter announces
  // the parent call before a nested call.
  pure def isCall(m:Sent,nested:bool,id:int):bool = m.kind=="call" and m.nested==nested and m.id==id
  pure def isFinal(m:Sent,nested:bool,id:int):bool = m.kind=="update" and m.status!="in_progress"
    and m.nested==nested and m.id==id
  pure def openIn(out:List[Sent],nested:bool,id:int):bool = out.indices().exists(j=>isCall(out[j],nested,id)
    and not(out.indices().exists(m=>m>j and isFinal(out[m],nested,id))))
  // The place after the last prompt of the client.
  pure def turnStart(out:List[Sent]):int = out.indices().fold(0,(a,i)=>if(out[i].kind=="prompt" and i>=a) i+1 else a)
  // The adapter does not announce the call again. Two old rules: one
  // `tool_call` for each id of a prompt, and one for each id of a session.
  // The second one was the rule of the replay of a stored session.
  pure def told(out:List[Sent],nested:bool,id:int):bool =
    if(FAULT=="prompt_announce") out.indices().exists(j=>j>=turnStart(out) and isCall(out[j],nested,id))
    else if(FAULT=="session_announce") out.indices().exists(j=>isCall(out[j],nested,id))
    else openIn(out,nested,id)
  pure def announce(out:List[Sent],nested:bool,id:int,parent:int):List[Sent] =
    if(told(out,nested,id) and FAULT!="double_announce") out
    else out.append({kind:"call",nested:nested,id:id,parent:parent,status:""})
  // `id`: the id of the nested call. `p`: its parent call.
  pure def announceNested(out:List[Sent],id:int,p:int):List[Sent] =
    announce(if(FAULT=="orphan_child") out else announce(out,false,p,-1),true,id,p)
  pure def update(nested:bool,id:int,parent:int,status:str):Sent =
    {kind:"update",nested:nested,id:id,parent:parent,status:status}
  // The status of a final update. unknown: the call has an unknown result.
  // The old adapter gave such a call the text of a call that ended: for a
  // call of the model "Cancelled", or that the run ended before the call.
  pure def closeStatus(unknown:bool):str = if(unknown and FAULT!="unknown_as_ended") "unknown" else "final"
  pure def closeOf(nested:bool,id:int,unknown:bool):Close =
    {nested:nested,id:id,unknown:unknown,told:closeStatus(unknown)=="unknown"}
  // The adapter answered the last prompt.
  def responded:bool = d.out.length()>0 and d.out[d.out.length()-1].kind=="response"
  // The messages after the adapter took one event of the stream.
  // The client gets no message for a call that did not start, and none
  // for a recovery event.
  // The messages before an update of the nested call of event `e`. One old
  // adapter wrote an update with no `tool_call` before it.
  def forUpdate(e:Shown):List[Sent] = if(FAULT=="update_first") d.out else announceNested(d.out,e.id,e.parent)
  // The messages before the final update of call `p`. Each nested call of
  // `p` has its final update then: the stream gave its last state before
  // the end of `p`. One old adapter closed each nested call again there.
  def atEnd(p:int):List[Sent] = if(FAULT!="close_again") d.out
    else ORDER.select(k=>calls(true,k+d.shift)>0 and cm::parentOf(k)==p)
      .foldl(d.out,(o,k)=>o.append(update(true,k+d.shift,p,"final")))
  def published(e:Shown):List[Sent] =
    if(e.kind=="start") announce(d.out,false,e.id,-1)
    else if(e.kind=="recovery") d.out
    else if(e.kind=="end") (if(told(d.out,false,e.id)) atEnd(e.id).append(update(false,e.id,-1,"final")) else d.out)
    else if(FINAL.contains(e.state))
      (if(FAULT=="no_close") announceNested(d.out,e.id,e.parent)
        else forUpdate(e).append(update(true,e.id,e.parent,closeStatus(e.state=="unknown"))))
    else if(e.state=="running") forUpdate(e).append(update(true,e.id,e.parent,"in_progress"))
    else announceNested(d.out,e.id,e.parent)
  // The final updates after the adapter took one event of the stream.
  def closesAt(e:Shown):List[Close] =
    if(e.kind=="end") (if(told(d.out,false,e.id)) d.closes.append(closeOf(false,e.id,false)) else d.closes)
    else if(e.kind=="nested" and FINAL.contains(e.state) and FAULT!="no_close")
      d.closes.append(closeOf(true,e.id,e.state=="unknown"))
    else d.closes
  def aTake:bool = alive and not(responded) and d.took<d.stream.length()
  action Take = all {aTake,cm::InIdle,d'=d.with("took",d.took+1).with("out",published(d.stream[d.took]))
    .with("closes",closesAt(d.stream[d.took]))}
  // The adapter takes the next approval request. It asks the client only
  // if the call still waits for this answer, and no cancel request came.
  // The old adapter sent the question with no `tool_call` before it.
  def aAsk:bool = alive and d.asks<cm::c.questions.length()
  def asksClient:bool = {
    val q=cm::c.questions[d.asks]
    not(cm::c.cancelAsked) and not(responded) and cm::held(q.slot)
      and cm::currentQuestions(q.slot).contains(d.asks)
  }
  action Ask = {
    val k=cm::c.questions[d.asks].slot
    val p=cm::parentOf(k)
    val before=if(FAULT=="ask_first") d.out else announceNested(d.out,k+d.shift,p)
    all {aAsk,cm::InIdle,d'=d.with("asks",d.asks+1)
      .with("out",if(asksClient) before.append({kind:"ask",nested:true,id:k+d.shift,parent:p,status:""}) else d.out)}
  }
  // The client answers only a question that the adapter took.
  def written(k:int):bool = cm::currentQuestions(k).exists(i=>i<d.asks)
  action Answer(k:int,allow:bool):bool = all {written(k),cm::ClientAnswer(k,allow),keepD}
  // The stream ends after the end of each call, and after each event of
  // the feed. The adapter answers the prompt after the last event. One old
  // adapter answered at the end of the round, before it took each event.
  // The stream of a run that Sawyer stopped has no end of a call with an
  // unknown result. It has the recovery event of that call.
  def streamDone:bool = (if(halted) cm::SCRIPTS.forall(p=>has("end",p) or (not(hasEnd(p)) and has("recovery",p)))
      else settledAll and cm::SCRIPTS.forall(p=>has("end",p)))
    and not(behind) and d.held.length()==0 and d.ready.length()==0
  def aRespond:bool = alive and not(responded)
    and (if(FAULT=="early_response") settledAll else streamDone and d.took==d.stream.length())
  // The adapter took the recovery event of call `p` in this round, and the
  // call is open. The adapter does not close the call at that event: an
  // event of a nested call can come after it, and a nested call closes
  // before its parent call.
  def unknownOpen(p:int):bool = openIn(d.out,false,p) and d.stream.indices().exists(i=>i>=d.base and i<d.took
    and d.stream[i].kind=="recovery" and d.stream[i].id==p)
  // The messages and the final updates at the end of a turn: the adapter
  // closes each open call with an unknown result, the last call first.
  def atResponse:{out:List[Sent],closes:List[Close]} = [1,0].foldl({out:d.out,closes:d.closes},(a,p)=>
    if(unknownOpen(p)) {out:a.out.append(update(false,p,-1,closeStatus(true))),closes:a.closes.append(closeOf(false,p,true))}
    else a)
  action Respond = all {aRespond,cm::InIdle,
    d'=d.with("out",atResponse.out.append({kind:"response",nested:false,id:0,parent:-1,status:""}))
      .with("closes",atResponse.closes)}

  // The next part of the session: see the top of this file. The imported
  // model starts again, and the display keeps its history.
  // "round": the run pairs the results, and the model gives its calls again.
  //   The stream and the feed stay. The mode of the run stays.
  // "run": the client sends the next prompt after the answer to the one
  //   before. The run has a new stream and a new feed.
  def caughtUp:bool = d.took==d.stream.length() and d.asks==cm::c.questions.length()
  def aRound:bool = alive and d.part+1<PARTS and cm::ended and not(cm::c.cancelAsked) and not(responded)
    and streamDone and caughtUp
  def aPrompt:bool = alive and d.part+1<PARTS and responded
  def nextRound:Display = fresh(d.plan).with("tried",d.tried).with("stream",d.stream).with("took",d.took)
    .with("out",d.out).with("closes",d.closes).with("part",d.part+1).with("base",d.stream.length())
    .with("shift",d.shift+ORDER.length())
  def nextRun(plan:bool):Display = fresh(plan).with("tried",d.tried).with("closes",d.closes).with("part",d.part+1)
    .with("out",d.out.append({kind:"prompt",nested:false,id:0,parent:-1,status:""}))
  action Next(kind:str,role1:str,plan:bool):bool = all {
    if(kind=="round") aRound and plan==d.plan else aPrompt,
    cm::initWith(role1),
    d'=if(kind=="round") nextRound else nextRun(plan)}

  // The script API of the run: see plan_mode_api.qnt, which has the rule
  // and its old rules. The tool "read" is read-only. The tool "write" is in
  // the full list only. The tool "other" is in no list. The tool "remote"
  // belongs to a configured server. Only the full script API includes it.
  def inApi(tool:str):bool = (tool=="remote" and not(d.plan)) or scriptApi(d.plan).contains(tool)
  // The kind of the tool in the imported model.
  pure def kindOf(tool:str):str = if(tool=="write" or tool=="remote") tool else "read"
  def tried(p:int,tool:str):Display = d.with("tried",d.tried.append({script:p,tool:tool,plan:d.plan,api:inApi(tool)}))
  action ScriptCall(p:int,tool:str):bool = all {cm::CallOf(p,inApi(tool),kindOf(tool)),d'=tried(p,tool)}

  action step = any {
    all {cm::otherStep,keepD},
    {nondet k=cm::NESTED.oneOf(); nondet allow=Set(true,false).oneOf(); Answer(k,allow)},
    {nondet p=cm::SCRIPTS.oneOf(); nondet tool=Set("read","write","remote","other").oneOf(); ScriptCall(p,tool)},
    {nondet p=cm::SCRIPTS.oneOf(); any {YieldStart(p),YieldRecovery(p),YieldEnd(p)}},
    {nondet kind=Set("round","run").oneOf(); nondet role1=Set("script","tool").oneOf()
      nondet plan=Set(true,false).oneOf(); Next(kind,role1,plan)},
    Refresh,Emit,Take,Ask,Respond
  }

  // The stream. Each invariant reads the history of the events.
  // An event of a nested call comes after the first event of its parent,
  // with no end of that parent between the two. Thus the event belongs to a
  // call that the reader has, and not to an earlier call with the same id.
  def endBetween(j:int,i:int,p:int):bool = d.stream.indices().exists(m=>j<m and m<i
    and d.stream[m].kind=="end" and d.stream[m].id==p)
  val ChildAfterParentOpen = d.stream.indices().forall(i=>d.stream[i].kind!="nested"
    or d.stream.indices().exists(j=>j<i and Set("start","recovery").contains(d.stream[j].kind)
      and d.stream[j].id==d.stream[i].parent and not(endBetween(j,i,d.stream[i].parent))))
  // The states of one nested call rise. Thus it has one final state, and
  // no event after it.
  val StatesRise = d.stream.indices().forall(i=>d.stream.indices().forall(j=>
    not(j<i and d.stream[i].kind=="nested" and d.stream[j].kind=="nested" and d.stream[i].id==d.stream[j].id)
      or rankShown(d.stream[j].state)<rankShown(d.stream[i].state)))
  // Before the end of a call, the stream has the final state of each call
  // that the runtime recorded for it. The imported model has the calls of
  // this round, so the invariant reads the events of this round. It held
  // for each earlier round at the `Next` step.
  def finalsBefore(i:int,p:int):int = d.stream.indices().filter(j=>j>=d.base and j<i and d.stream[j].kind=="nested"
    and d.stream[j].parent==p and FINAL.contains(d.stream[j].state)).size()
  val EndAfterChildren = d.stream.indices().forall(i=>i<d.base or d.stream[i].kind!="end"
    or finalsBefore(i,d.stream[i].id)==cm::reachedOf(d.stream[i].id))
  // Progress, as enabledness. The run holds an event only until the first
  // event of its parent call, and the controller can give that event now.
  val HeldIsReleasable = not(alive) or d.held.indices().forall(i=>
    aStart(d.held[i].parent) or aRecovery(d.held[i].parent))

  // The adapter. Each invariant reads the history of the messages. An id
  // can name more than one call, one after the other. Thus each invariant
  // reads the messages for an id from the last `tool_call` of that id.
  // The last `tool_call` of a call before message `i`. -1: there is none.
  def lastCall(i:int,nested:bool,id:int):int = d.out.indices().fold(-1,(a,j)=>
    if(j<i and j>a and isCall(d.out[j],nested,id)) j else a)
  def closedSince(j:int,i:int,nested:bool,id:int):bool = d.out.indices().exists(m=>j<m and m<i
    and isFinal(d.out[m],nested,id))
  // The call is open before message `i`.
  def openAt(i:int,nested:bool,id:int):bool = lastCall(i,nested,id)>=0
    and not(closedSince(lastCall(i,nested,id),i,nested,id))
  // The client has the open call of each question.
  val AnnounceBeforeAsk = d.out.indices().forall(i=>d.out[i].kind!="ask"
    or openAt(i,d.out[i].nested,d.out[i].id))
  val AnnounceBeforeUpdate = d.out.indices().forall(i=>d.out[i].kind!="update"
    or lastCall(i,d.out[i].nested,d.out[i].id)>=0)
  // A call that is open gets no second `tool_call`.
  val OneAnnounce = d.out.indices().forall(i=>d.out[i].kind!="call"
    or not(openAt(i,d.out[i].nested,d.out[i].id)))
  // The parent call of a nested call is open at the `tool_call` of the
  // nested call.
  val ParentAnnouncedFirst = d.out.indices().forall(i=>not(d.out[i].kind=="call" and d.out[i].nested)
    or openAt(i,false,d.out[i].parent))
  // A call has one final update, and no update after it.
  val OneClose = d.out.indices().forall(i=>d.out[i].kind!="update"
    or not(closedSince(lastCall(i,d.out[i].nested,d.out[i].id),i,d.out[i].nested,d.out[i].id)))
  // The answer to a prompt is the last message before the next prompt, and
  // each call that the adapter announced has its final update before it.
  val ResponseClosesAll = d.out.indices().forall(i=>d.out[i].kind!="response"
    or ((i==d.out.length()-1 or d.out[i+1].kind=="prompt")
      and d.out.indices().forall(j=>not(j<i and d.out[j].kind=="call")
        or closedSince(j,i,d.out[j].nested,d.out[j].id))))
  // Progress, as enabledness. A nested call that the adapter announced, and
  // that has its end in the kernel, does not stay open: a step of the feed,
  // of the run, or of the adapter is enabled. `HeldIsReleasable` gives the
  // step for an event that the run holds.
  def open(k:int):bool = openIn(d.out,true,k+d.shift)
  val OpenCallCanClose = not(alive) or responded or cm::NESTED.forall(k=>not(open(k) and rankOf(cm::slot(k))==4)
    or behind or d.ready.length()>0 or d.held.length()>0 or d.took<d.stream.length())

  // The script API of plan_mode_api.qnt in a run of the imported model. Both
  // read the history of the calls of the scripts.
  // In plan mode, `exec` gives the runtime no call of a tool that
  // writes. With `ScriptApiOnly` of the imported model, no such call starts.
  val PlanReachesNoWriter = d.tried.indices().forall(i=>
    not(d.tried[i].plan and Set("write", "remote").contains(d.tried[i].tool) and d.tried[i].api))
  // Progress: outside plan mode, `exec` refuses no tool of the full list.
  val AgentHasFullApi = d.tried.indices().forall(i=>
    d.tried[i].plan or d.tried[i].tool=="other" or d.tried[i].api)
  // The final update of a call with an unknown result has the text of an
  // unknown result, and no other final update has it. Thus the reader does
  // not take a call that possibly had an effect for a call that did not run.
  val UnknownIsTold = d.closes.listAll(x=>x.unknown==x.told)
  val StreamSafe = ChildAfterParentOpen and StatesRise and EndAfterChildren and HeldIsReleasable
  val AdapterSafe = AnnounceBeforeAsk and AnnounceBeforeUpdate and OneAnnounce and ParentAnnouncedFirst
    and OneClose and ResponseClosesAll and OpenCallCanClose and UnknownIsTold
  val DisplaySafe = StreamSafe and AdapterSafe and PlanReachesNoWriter and AgentHasFullApi
  // The rules of the script and of the runtime still hold under the display.
  val Safe = DisplaySafe and cm::Safe

  // The replay on real code: see code_mode_calls_trace.qnt. The steps that
  // a real run and a real adapter take with no input between them.
  def anyStream:bool = behind or aEmit or cm::SCRIPTS.exists(p=>aStart(p) or aRecovery(p) or aEnd(p))
  def anyAuto:bool = cm::anyAuto or anyStream or aTake or aAsk or aRespond
  action StreamAuto = any {Refresh,Emit,{nondet p=cm::SCRIPTS.oneOf(); any {YieldStart(p),YieldRecovery(p),YieldEnd(p)}}}
  action RunAuto = any {all {cm::Automatic,keepD},StreamAuto}
  // The steps of the adapter after a cancel request: see `CancelPart` in
  // the imported model.
  def aCancelPart:bool = cm::aCancelPart
  action CancelAuto = all {cm::CancelPart,keepD}
  // What the adapter takes at its next step, for the replay on the real
  // adapter. asks: the adapter sends the question to the client.
  def nextEvent:Shown = if(aTake) d.stream[d.took] else event("",0,"")
  // k: the id of the nested call.
  def nextAsk:{k:int,parent:int,asks:bool} = if(not(aAsk)) {k:0,parent:0,asks:false} else {
    val k=cm::c.questions[d.asks].slot
    {k:k+d.shift,parent:cm::parentOf(k),asks:asksClient}
  }
  // The inputs of the replay.
  action InCall(p:int,tool:str):bool = all {cm::InCall(p,inApi(tool),kindOf(tool)),d'=tried(p,tool)}
  action InAnswer(k:int,allow:bool):bool = all {written(k),cm::InAnswer(k,allow),keepD}
  action InFinish(p:int,cause:str):bool = all {cm::InFinish(p,cause),keepD}
  action InTick(p:int):bool = all {cm::InTick(p),keepD}
  action InLate(p:int):bool = all {cm::InLate(p),keepD}
  action InProceed(k:int):bool = all {cm::InProceed(k),keepD}
  action InOpens(k:int):bool = all {cm::InOpens(k),keepD}
  action InWriteEnd(k:int,error:bool):bool = all {cm::InWriteEnd(k,error),keepD}
  action InDirectEnd = all {cm::InDirectEnd,keepD}
  action InCancel = all {cm::InCancel,keepD}
  action InSteer = all {cm::InSteer,keepD}
  action InIdle = all {cm::InIdle,keepD}
  def useful:bool = cm::useful
  // The names of the imported model, for a module that imports this one.
  pure val SCRIPTS = cm::SCRIPTS
  pure val NESTED = cm::NESTED
  pure val BOTH_STEPS = cm::BOTH_STEPS
  def slot(k:int):str = cm::slot(k)
  def held(k:int):bool = cm::held(k)
  def call(p:int):str = cm::call(p)
  def active(p:int):bool = cm::active(p)
  def reached:int = cm::reached
  def ended:bool = cm::ended
  def listed(p:int):List[{call:int,end:str}] = cm::listed(p)
  def nestedRunning:int = cm::nestedRunning
  def abortRequest(k:int):bool = cm::abortRequest(k)
  def signal:bool = cm::c.signal
  def cause(p:int):str = cm::c.cause.get(p)
  def overTime(p:int):bool = cm::overTime(p)
  // The failure report of script `p`: `exec` has it, and its calls.
  def reported(p:int):bool = cm::c.reported.contains(p)
  def report(p:int):List[{call:int,end:str}] = cm::c.report.get(p)
  def tries:int = cm::c.made.length()
  def role1:str = cm::c.role.get(1)
  def cancelAsked:bool = cm::c.cancelAsked
  // Sawyer stopped the run at an unknown result.
  def stopped:bool = cm::c.stopped
  // The effects of the tools, and the nested calls of `write` that run.
  def effects:List[{script:int,slot:int}] = cm::c.effects
  def writing:Set[int] = NESTED.filter(k=>cm::writes(k) and slot(k)=="running")
  // The `write` calls whose tool runs or ran, and the ones with an abort at
  // the first poll of the tool adapter: their tool did not run.
  def begun:Set[int] = cm::c.begun
  def late:Set[int] = cm::c.late
  // The states of the nested call with the id `k` in the stream, in their
  // order.
  def states(k:int):List[str] = d.stream.select(e=>e.kind=="nested" and e.id==k)
    .foldl([],(l,e)=>l.append(e.state))
  // The number of `tool_call` messages for an id.
  def calls(nested:bool,id:int):int = d.out.select(m=>isCall(m,nested,id)).length()

  // Seeds for the search: the seeds of the imported model, with a display
  // that gave no event. In two more seeds, the display gave each event of
  // the seed state. Each seed test shows that real actions reach the seed.
  // The seeds `Question` and `QuestionShown` have a question at the client.
  // A search from one of them starts at `Beside` or at `BesideShown`, and
  // it takes the steps of `toQuestion` or of `toQuestionShown` first: see
  // prefixed.py, and `toQuestion` in the imported model.
  action initScriptsWith(plan:bool):bool = all {cm::initScripts,d'=fresh(plan)}
  // A seed with two scripts has two initial states: a run in plan mode, and
  // a run with the full tools. Each one is a seed too: `...Plan` and
  // `...Full`. A search from the seed visits the states of the two searches
  // together, and no other state. The gate runs the two searches, because
  // one search from the two states is too large for its time limit.
  action initScriptsPlan = initScriptsWith(true)
  action initScriptsFull = initScriptsWith(false)
  action initScripts = any {initScriptsPlan,initScriptsFull}
  action initBesideWith(plan:bool):bool = all {cm::initBeside,d'=fresh(plan)}
  action initBeside = {nondet plan=Set(true,false).oneOf(); initBesideWith(plan)}
  pure val QUESTION_STEPS = cm::QUESTION_STEPS
  action toQuestion(i:int):bool = K(cm::toQuestion(i))
  pure val QUESTION_SHOWN_STEPS = QUESTION_STEPS+1
  action toQuestionShown(i:int):bool = if(i<QUESTION_STEPS) toQuestion(i) else asks
  // With the native policy, the adapter gets no question.
  action asks = if(POLICY=="host") Ask else K(cm::InIdle)
  pure def nested(k:int,p:int,state:str):Shown = {kind:"nested",id:k,parent:p,state:state}
  // The `tool_call` of a call of the model, and of the nested call `id` of
  // call `p`.
  pure def call1(id:int):Sent = {kind:"call",nested:false,id:id,parent:-1,status:""}
  pure def child1(id:int,p:int):Sent = {kind:"call",nested:true,id:id,parent:p,status:""}
  // Two scripts run. Each one has a nested call that waits, and the reader
  // and the client have both calls.
  pure def SCRIPTS_SHOWN(plan:bool):Display = fresh(plan).with("rank",fresh(plan).rank.set(0,1).set(1,1))
    .with("stream",[event("start",0,""),event("start",1,""),nested(0,0,"pending"),nested(1,1,"pending")])
    .with("took",4).with("out",[call1(0),call1(1),child1(0,0),child1(1,1)])
  // One script runs beside a call that ended with an unknown result. Its
  // nested call waits, and the reader and the client have the script and
  // that call. From this seed, a search reaches the end of the turn.
  pure def BESIDE_SHOWN(plan:bool):Display = fresh(plan).with("rank",fresh(plan).rank.set(0,1))
    .with("stream",[event("start",0,""),nested(0,0,"pending")])
    .with("took",2).with("out",[call1(0),child1(0,0)])
  action initBesideShown = {nondet plan=Set(true,false).oneOf(); all {cm::initBeside,d'=BESIDE_SHOWN(plan)}}
  action initScriptsShownPlan = all {cm::initScripts,d'=SCRIPTS_SHOWN(true)}
  action initScriptsShownFull = all {cm::initScripts,d'=SCRIPTS_SHOWN(false)}
  action initScriptsShown = any {initScriptsShownPlan,initScriptsShownFull}
  action take(n:int):bool = n.reps(_=>Take)
  action scriptsShown(plan:bool):bool = initScriptsWith(plan).then(YieldStart(0)).then(YieldStart(1)).then(Refresh)
    .then(Emit).then(Emit).then(take(4))
  action questionWith(plan:bool):bool = initBesideWith(plan).then(toQuestion(0)).then(toQuestion(1))
  action questionShown(plan:bool):bool = besideShown(plan)
    .then(toQuestionShown(0)).then(toQuestionShown(1)).then(toQuestionShown(2))
  action besideShown(plan:bool):bool = initBesideWith(plan).then(YieldStart(0)).then(Refresh)
    .then(Emit).then(take(2))
  run seedBesideShownTest = besideShown(false).expect(d==BESIDE_SHOWN(false) and Safe)
  run seedScriptsShownTest = scriptsShown(false).expect(d==SCRIPTS_SHOWN(false) and Safe)
  run seedQuestionTest = questionWith(false)
    .expect(POLICY!="host" or (held(0) and slot(0)=="authorizing" and d==fresh(false) and (FAULT!="none" or Safe)))
  // One nested call waits for the client, and the client has the question.
  run seedQuestionShownTest = questionShown(false)
    .expect(POLICY!="host" or FAULT!="none" or (Safe and held(0) and d.asks==1 and states(0)==["pending"]
      and d.out==BESIDE_SHOWN(false).out.append({kind:"ask",nested:true,id:0,parent:0,status:""})))

  // Fixed runs. A run with a fault states the invariant that the fault breaks.
  action K(a:bool):bool = all {a,keepD}
  // The run holds the events of the nested calls until the start of each
  // parent call.
  run holdTest = initScriptsWith(false).then(Refresh)
    .expect(Safe and (d.held.length()==2)==(FAULT!="early_child"))
    .then(YieldStart(0))
    .expect(HeldIsReleasable==(FAULT!="keep_held") and (d.ready.length()==1)==(FAULT!="keep_held" and FAULT!="early_child"))
  run earlyChildTest = initScriptsWith(false).then(Refresh).then(if(FAULT=="early_child") Emit else YieldStart(0))
    .expect(ChildAfterParentOpen==(FAULT!="early_child"))
  // Both scripts return. The end of a script closes its nested call, and
  // the run gives that last state before the end of the script.
  action bothReturn = scriptsShown(false).then(K(cm::Finish(0,"return"))).then(K(cm::Finish(1,"return")))
    .then(K(cm::Return(0))).then(K(cm::Return(1)))
  run lateChildTest = bothReturn.expect(controllerEnds(0) and aEnd(0)==(FAULT=="late_child"))
    .then(if(FAULT=="late_child") YieldEnd(0) else Refresh)
    .expect(EndAfterChildren==(FAULT!="late_child"))
  // The complete turn: each event, each message, and the answer.
  run turnTest = bothReturn.then(Refresh).then(Emit).then(Emit).then(YieldEnd(0)).then(YieldEnd(1))
    .expect(Safe and streamDone and states(0)==["pending","skipped"] and not(aRespond))
    .then(take(4)).then(Respond)
    .expect(Safe and responded and d.out.length()==9 and not(aTake))
  // The adapter gets an approval request before the reader has an event of
  // the script. It announces the script, then the nested call, and then it
  // asks. The start of the script comes later and adds no second message.
  run askTest = questionWith(false).then(asks)
    .expect(AnnounceBeforeAsk==(FAULT!="ask_first" or POLICY!="host")
      and ParentAnnouncedFirst==(FAULT!="orphan_child" or POLICY!="host"))
  run doubleTest = questionWith(false).then(asks).then(YieldStart(0)).then(Take)
    .expect(OneAnnounce==(FAULT!="double_announce" or POLICY!="host"))
  // The script returns beside a call that ended. The end of the script
  // closes its nested call.
  action oneReturns = besideShown(false).then(K(cm::Finish(0,"return"))).then(K(cm::Return(0)))
  // The old adapter closed each nested call of a script again at the end
  // of the script.
  run closeAgainTest = oneReturns.then(K(cm::Reconciled(1))).then(Refresh).then(Emit).then(YieldEnd(0)).then(take(2))
    .expect(OneClose==(FAULT!="close_again") and states(0)==["pending","skipped"])
  // The old adapter answered the prompt at the end of the round. The client
  // has calls with no final update, and the adapter takes no later event.
  run earlyResponseTest = bothReturn.expect(settledAll and aRespond==(FAULT=="early_response"))
    .then(if(FAULT=="early_response") Respond else Refresh)
    .expect(ResponseClosesAll==(FAULT!="early_response"))
  // A cancel request comes before the adapter takes the approval request.
  // The adapter refuses the call and sends no question. The first message
  // for the call is its end.
  run updateFirstTest = questionWith(false).then(YieldStart(0)).then(Take)
    .then(if(POLICY=="host") K(cm::ClientCancel).then(Ask).then(K(cm::Refuse(0))).then(Refresh).then(Emit).then(Take)
      else K(cm::InIdle))
    .expect(AnnounceBeforeUpdate==(FAULT!="update_first" or POLICY!="host")
      and (POLICY!="host" or (states(0)==["skipped"] and d.out.length()==(if(FAULT=="update_first") 2 else 3))))
  // The client denies a call. The adapter closes it.
  run closeTest = questionShown(false).then(if(POLICY=="host") Answer(0,false) else K(cm::InIdle))
    .then(if(POLICY=="host") Refresh.then(Emit).then(Take) else K(cm::InIdle))
    .expect(OpenCallCanClose==(FAULT!="no_close" or POLICY!="host") and (POLICY!="host" or slot(0)=="suppressed"))
  // The client allows a call. The call returns to the scheduler. The feed
  // reads the kernel again, and the reader gets no second "pending".
  run riseTest = questionShown(false).then(if(POLICY=="host") Answer(0,true) else K(cm::InIdle))
    .expect(POLICY!="host" or behind==(FAULT=="each_read"))
    .then(if(behind) Refresh.then(Emit) else K(cm::InIdle))
    .expect(StatesRise==(FAULT!="each_read") and (POLICY!="host" or states(0)==(if(FAULT=="each_read") ["pending","pending"] else ["pending"])))
  // A cancel request before the adapter takes the approval request: the
  // adapter sends no question.
  run cancelAskTest = questionWith(false).then(K(cm::ClientCancel)).then(asks)
    .expect(Safe and d.out.length()==0 and d.asks==cm::c.questions.length())
  // Plan mode: `exec` has no tool that writes. The call of the script
  // does not reach the runtime. Outside plan mode it does.
  run planRemoteTest = initScriptsWith(true).then(ScriptCall(0,"remote"))
    .expect(PlanReachesNoWriter and reached==2)
  run planTest = initScriptsWith(true).then(ScriptCall(0,"write"))
    .expect(PlanReachesNoWriter and reached==2)
    .then(ScriptCall(1,"read")).expect(reached>=3)
  run agentTest = initScriptsWith(false).then(ScriptCall(0,"write"))
    .expect(AgentHasFullApi and reached==3)
    .then(ScriptCall(1,"other")).expect(Safe==(FAULT=="none") and tries==4)

  // The unknown result of a call of a script, and the stop of the run.
  // The seed `UnknownShown`: two scripts run, and the reader and the client
  // have both calls and their nested calls. The tool of the nested call of
  // the first script ended with an unknown result, and the feed did not
  // read it. A search from this seed starts at `ScriptsShown`, and it takes
  // these steps first: see prefixed.py.
  pure val UNKNOWN_SHOWN_STEPS = if(cm::ASKS) 6 else 4
  action toUnknownShown(i:int):bool = {
    val j=if(cm::ASKS or i<2) i else i+2
    if(j==0) K(cm::Sends(0)) else if(j==1) K(cm::Decide(0,true)) else if(j==2) Ask else if(j==3) Answer(0,true)
    else if(j==4) K(cm::Starts(0)) else K(cm::Lost(0))
  }
  action unknownShown = scriptsShown(false).then(UNKNOWN_SHOWN_STEPS.reps(i=>toUnknownShown(i)))
  run seedUnknownShownTest = unknownShown.expect(Safe and slot(0)=="uncertain" and active(0) and behind)
  // The seed `Halted`: the end of that run. The first script ended, and its
  // call has an unknown result. Sawyer stopped the run, the second script
  // ended, and the run gave each event. The adapter did not take the last
  // four events.
  pure val HALTED_STEPS = UNKNOWN_SHOWN_STEPS+12
  action toHalted(i:int):bool = {
    val j=i-UNKNOWN_SHOWN_STEPS
    if(j<0) toUnknownShown(i)
    else if(j==0) K(cm::Finish(0,"exception")) else if(j==1) K(cm::Report(0)) else if(j==2) K(cm::Return(0))
    else if(j==3) K(cm::StopUnknown)
    else if(j==4) K(cm::Finish(1,"cancel")) else if(j==5) K(cm::Report(1)) else if(j==6) K(cm::Return(1))
    else if(j==7) Refresh else if(j==8 or j==9) Emit else if(j==10) YieldRecovery(0) else YieldEnd(1)
  }
  action haltedShown = scriptsShown(false).then(HALTED_STEPS.reps(i=>toHalted(i)))
  run seedHaltedTest = haltedShown
    .expect(Safe and halted and stopped and not(ended) and call(0)=="uncertain" and call(1)=="done" and streamDone
      and not(aRespond) and d.took==4 and states(0)==["pending","unknown"] and states(1)==["pending","skipped"]
      and d.stream.length()==8 and d.stream[6]==event("recovery",0,"") and d.stream[7]==event("end",1,"done"))
  // The end of the turn of that run. The nested call with the unknown
  // result gets a final update with the text of an unknown result. The
  // adapter writes nothing at the recovery event of the first script. At
  // the end of the turn it closes that call with the same text, and then it
  // answers the prompt. The old adapter gave both calls the text of a call
  // that ended.
  run unknownTest = haltedShown.then(Take)
    .expect(UnknownIsTold==(FAULT!="unknown_as_ended") and d.out[d.out.length()-1]==update(true,0,0,closeStatus(true)))
    .then(take(3)).expect(aRespond and unknownOpen(0) and not(openIn(d.out,false,1)) and not(openIn(d.out,true,0)))
    .then(Respond)
    .expect(responded and ResponseClosesAll and d.out[d.out.length()-2]==update(false,0,-1,closeStatus(true))
      and d.closes==[closeOf(true,0,true),closeOf(true,1,false),closeOf(false,1,false),closeOf(false,0,true)]
      and Safe==(FAULT!="unknown_as_ended"))
  // A call of the model with an unknown result that the reader did not
  // have: the adapter has no `tool_call` for it, and it writes no update.
  run unknownUnseenTest = besideShown(false).then(YieldRecovery(1)).then(Take)
    .expect(Safe and d.out==BESIDE_SHOWN(false).out and not(unknownOpen(1)))

  // The second part of a session. The first part is one round of two
  // scripts: each one makes a call, and it returns while that call waits.
  action both = BOTH_STEPS.reps(i=>K(cm::bothStep(i)))
  action firstRound(plan:bool):bool = initWith("script",plan).then(both)
    .then(ScriptCall(0,"read")).then(ScriptCall(1,"read"))
    .then(YieldStart(0)).then(YieldStart(1)).then(Refresh).then(Emit).then(Emit).then(take(4))
    .then(K(cm::Finish(0,"return"))).then(K(cm::Finish(1,"return"))).then(K(cm::Return(0))).then(K(cm::Return(1)))
    .then(Refresh).then(Emit).then(Emit).then(YieldEnd(0)).then(YieldEnd(1)).then(take(4))
  pure def read1(p:int,plan:bool):Tried = {script:p,tool:"read",plan:plan,api:true}
  pure val STREAM1 = [event("start",0,""),event("start",1,""),nested(0,0,"pending"),nested(1,1,"pending"),
    nested(0,0,"skipped"),nested(1,1,"skipped"),event("end",0,"done"),event("end",1,"done")]
  pure val OUT1 = [call1(0),call1(1),child1(0,0),child1(1,1),update(true,0,0,"final"),update(true,1,1,"final"),
    update(false,0,-1,"final"),update(false,1,-1,"final")]
  pure val CLOSES1 = [closeOf(true,0,false),closeOf(true,1,false),closeOf(false,0,false),closeOf(false,1,false)]
  // Seeds for the second part: see `Next`. Each one has the state of a seed
  // of the imported model, and the history of the first part.
  // `Round2`: the second round of a run. The model gave two `exec`
  // calls again, with the ids of the first round. Each script made a call.
  pure def ROUND2(plan:bool):Display = fresh(plan).with("part",1).with("base",8).with("shift",5).with("took",8)
    .with("tried",[read1(0,plan),read1(1,plan),read1(0,plan),read1(1,plan)]).with("stream",STREAM1).with("out",OUT1)
    .with("closes",CLOSES1)
  // `Run2`: the second run of a session. A script runs beside a call that
  // ended with an unknown result. The script made a call.
  pure def RUN2(plan:bool):Display = fresh(plan).with("part",1)
    .with("tried",[read1(0,plan),read1(1,plan),read1(0,plan)]).with("closes",CLOSES1)
    .with("out",OUT1.concat([{kind:"response",nested:false,id:0,parent:-1,status:""},
      {kind:"prompt",nested:false,id:0,parent:-1,status:""}]))
  action initRound2Plan = all {cm::initScripts,d'=ROUND2(true)}
  action initRound2Full = all {cm::initScripts,d'=ROUND2(false)}
  action initRound2 = any {initRound2Plan,initRound2Full}
  action initRun2 = {nondet plan=Set(true,false).oneOf(); all {cm::initBeside,d'=RUN2(plan)}}
  action toRound2(plan:bool):bool = firstRound(plan).then(K(cm::Paired)).then(Next("round","script",plan))
    .then(both).then(ScriptCall(0,"read")).then(ScriptCall(1,"read"))
  action toRun2(plan:bool):bool = firstRound(plan).then(Respond).then(Next("run","tool",plan))
    .then(both).then(K(cm::ToolEnd(1,false))).then(ScriptCall(0,"read"))
  run seedRound2Test = toRound2(false).expect(cm::atScripts and d==ROUND2(false) and Safe)
  run seedRun2Test = toRun2(false).expect(cm::atBeside and d==RUN2(false) and Safe)
  // A call of the second round has the id of a call of the first round.
  // The run holds the events of its nested calls until its start. The old
  // feed had the id from the first round, and it gave the events at once.
  run staleOpenedTest = toRound2(false).then(Refresh)
    .expect(Safe and (d.held.length()==2)==(FAULT!="stale_opened"))
    .then(if(FAULT=="stale_opened") Emit else YieldStart(0))
    .expect(ChildAfterParentOpen==(FAULT!="stale_opened"))
  // The adapter announces that call again. The old adapter had one
  // `tool_call` for each id of a prompt, so the nested call of the second
  // round had no open parent call at the client.
  run promptAnnounceTest = toRound2(false).then(YieldStart(0)).then(Take)
    .expect(calls(false,0)==(if(FAULT=="prompt_announce") 1 else 2))
    .then(Refresh).then(Emit).then(Take)
    .expect(ParentAnnouncedFirst==(FAULT!="prompt_announce") and calls(true,5)==1 and calls(true,0)==1)
  // The complete second round: each call of the model has two `tool_call`
  // messages and two final updates, and the answer comes one time.
  run secondRoundTest = toRound2(false).then(YieldStart(0)).then(YieldStart(1)).then(Refresh).then(Emit).then(Emit)
    .then(take(4)).then(K(cm::Finish(0,"return"))).then(K(cm::Finish(1,"return")))
    .then(K(cm::Return(0))).then(K(cm::Return(1)))
    .then(Refresh).then(Emit).then(Emit).then(YieldEnd(0)).then(YieldEnd(1)).then(take(4))
    .expect(Safe and aRespond and not(aRound) and states(5)==["pending","skipped"]
      and calls(false,0)==2 and calls(false,1)==2 and d.out.length()==16)
    .then(Respond).expect(Safe and responded and d.out.length()==17 and not(aPrompt))
  // A nested call of the second run has the id of a nested call of the
  // first run. The adapter announces it, and its parent call, before the
  // question. The old replay of a session had one `tool_call` for each id
  // of the session.
  run sessionAnnounceTest = toRun2(false).then(toQuestion(0)).then(toQuestion(1)).then(asks)
    .expect(AnnounceBeforeAsk==(FAULT!="session_announce" or POLICY!="host")
      and (POLICY!="host" or (calls(true,0)==(if(FAULT=="session_announce") 1 else 2)
        and calls(false,0)==(if(FAULT=="session_announce") 1 else 2))))
}
// END PROTOCOL
// ACP mode with host approval: the host policy.
module code_mode_display { import code_mode_display_protocol(POLICY="host", FAULT="none", PLACES=2).* }
// Print mode and interactive mode: the native policy.
module code_mode_display_native { import code_mode_display_protocol(POLICY="native", FAULT="none", PLACES=2).* }
