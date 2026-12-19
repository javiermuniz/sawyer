// The UI queue-only start first checks the open-time held set under the
// composition gate. Once claimed, the ordinary composition protocol drives
// its owner and release. Two existing follow-ups suffice to distinguish
// resend from a new admission and a competing start from a second owner.
module interactive_queue_protocol {
  const fault: str
  var state: { phase: str, saved: int, pending: int, held: int, claims: int }
  var attempt: { seen: bool, priorSaved: int, eligible: bool, started: bool }
  action init = all {
    state' = {phase:"ready",saved:0,pending:0,held:0,claims:0},
    attempt' = {seen:false,priorSaved:0,eligible:false,started:false},
  }
  action Admit = all {
    state.phase == "ready", state.saved < 2,
    state' = state.with("saved",state.saved+1).with("pending",state.pending+1),
    attempt' = attempt.with("seen",false),
  }
  action Reopen = all {
    state' = state.with("phase","ready").with("held",state.pending),
    attempt' = attempt.with("seen",false),
  }
  action StartPending(sendHeld) = {
    val ready = state.phase == "ready" and state.pending > 0
    val eligible = ready and (if(sendHeld) state.held > 0 else state.held == 0)
    val start = eligible or (ready and fault == "send_held")
    all {
      state' = if (start) state.with("phase","running").with("claims",if(state.claims < 2) state.claims+1 else 2)
        .with("saved",state.saved + (if (fault == "new_receipt") 1 else 0)) else state,
      attempt' = {seen:true,priorSaved:state.saved,eligible:eligible,started:start},
    }
  }
  action Resume = StartPending(false)
  action Send = StartPending(true)
  action Drop = all {
    state.phase=="ready", state.held > 0,
    state'=state.with("pending",state.pending-state.held).with("held",0),
    attempt'=attempt.with("seen",false),
  }
  action Finish = all {
    state.phase == "running",
    state' = state.with("phase","ready").with("pending",0).with("held",0),
    attempt' = attempt.with("seen",false),
  }
  action step = any { Admit, Resume, Send, Drop, Reopen, Finish }
  val HeldRequiresChoice = not(attempt.seen) or attempt.started == attempt.eligible
  val NoNewReceipt = not(attempt.seen) or state.saved == attempt.priorSaved
  val Safe = HeldRequiresChoice and NoNewReceipt
}
module interactive_queue {
  import interactive_queue_protocol(fault="none").*
  run sendSavedTest = init.then(Admit).then(Admit).then(Reopen).then(Send)
    .expect(Safe and state.phase=="running" and state.saved==2).then(Reopen).then(Resume)
    .expect(Safe and state.phase=="ready" and state.held==2).then(Send).then(Finish)
    .expect(Safe and state.pending==0 and state.held==0 and state.saved==2)
  run dropOnlyCapturedTest = init.then(Admit).then(Reopen).then(Admit).then(Drop)
    .expect(Safe and state.pending==1 and state.saved==2 and state.claims==0 and state.phase=="ready")
  run existingOnlyTest = init.then(Admit).then(Admit).then(Resume)
    .expect(Safe and state.phase == "running" and state.saved == 2)
    .then(Resume).expect(Safe and state.claims == 1).then(Finish).then(Resume)
    .expect(Safe and state.phase == "ready" and state.pending == 0)
  run reopenBeforePollTest = init.then(Admit).then(Resume).then(Reopen).then(Resume)
    .expect(Safe and state.held == 1 and state.claims == 1 and state.phase == "ready")
}
module interactive_queue_send_held {
  import interactive_queue_protocol(fault="send_held").*
  run releasedOldTest = init.then(Admit).then(Reopen).then(Resume).expect(not(HeldRequiresChoice))
}
module interactive_queue_new_receipt {
  import interactive_queue_protocol(fault="new_receipt").*
  run newReceiptTest = init.then(Admit).then(Resume).expect(not(NoNewReceipt))
}

module interactive_queue_trace {
  import interactive_queue_protocol(fault="none").*
  var taken: {tag:str, value:{argument:str}}
  action Begin = all {init, taken'={tag:"Begin",value:{argument:""}}}
  action Queue = all {Admit, taken'={tag:"Queue",value:{argument:""}}}
  action Start = all {Resume, taken'={tag:"Start",value:{argument:""}}}
  action CloseOpen = all {Reopen, taken'={tag:"CloseOpen",value:{argument:""}}}
  action SendSaved = all {Send, taken'={tag:"SendSaved",value:{argument:""}}}
  action DropSaved = all {Drop, taken'={tag:"DropSaved",value:{argument:""}}}
  action Drain = all {Finish, taken'={tag:"Drain",value:{argument:""}}}
  run dialogDropTest = Begin.then(Queue).then(CloseOpen).then(Queue).then(DropSaved)
  run dialogSendTest = Begin.then(Queue).then(Queue).then(CloseOpen).then(SendSaved)
    .then(CloseOpen).then(Start).then(SendSaved).then(Drain)
  run explicitTest = Begin.then(Queue).then(Queue).then(Start).then(Start).then(Drain).then(Start)
  run interruptedTest = Begin.then(Queue).then(Start).then(CloseOpen).then(Start)
}
