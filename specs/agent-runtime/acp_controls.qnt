// Idle and live ACP admission at the U5 composition port. One command, two successive
// run tickets. Finish is the terminal commit; Release drains the public stream.
// Acknowledged describes successful return to the caller, before it writes stdio.
//
// "steer_current" is a steer for the run in work only. The port refuses it
// with no store write and no fence when that run cannot apply it: after its
// terminal commit, after a cancel request ("cancelling"), and when idle. Its
// record never moves to the next run. The other kinds are not submitted in
// "cancelling": the cancel request is the lane's own, outside the one command.
module acp_controls_protocol {
  const fault: str
  var lane: { runId: int, phase: str }
  var command: { kind: str, ticket: int }
  var handled: { runId: int, phase: str, result: str }
  var record: { runId: int, closed: bool }
  var signalled: int
  var acknowledged: bool
  // A store error fences this process. The original ACP command is never
  // resubmitted by the recovery path, even when its record reached disk.
  var recovery: { phase: str, held: bool, attempts: int, copies: int }

  action init = all {
    recovery'= {phase:"ready", held:false, attempts:0, copies:0},
    lane' = { runId: 1, phase: "running" }, command' = { kind: "", ticket: 0 },
    handled' = { runId: 0, phase: "", result: "" }, record' = { runId: 0, closed: false },
    signalled' = 0, acknowledged' = false,
  }
  action Capture(kind: str): bool = all {
    recovery.phase == "ready", recovery' = recovery, command.kind == "",
    command' = { kind: kind, ticket: if (lane.phase == "released") 0 else lane.runId },
    lane' = lane, handled' = handled, record' = record,
    signalled' = signalled, acknowledged' = acknowledged,
  }
  action Move(destination: str): bool = all {
    recovery.phase == "ready", recovery' = recovery,
    any {
      all { lane.phase == "running", destination == "cancelling" },
      all { lane.phase == "cancelling", destination == "terminal" },
      all { lane.phase == "running", destination == "terminal" },
      all { lane.phase == "terminal", destination == "released" },
      all { lane.phase == "released", destination == "running", lane.runId < 2 },
    },
    // Only an explicit next start installs a new ticket.
    lane' = { runId: if (destination == "running") lane.runId + 1 else lane.runId, phase: destination },
    command' = command, handled' = handled, record' = record,
    signalled' = signalled, acknowledged' = acknowledged,
  }
  action Submit(outcome: str): bool = all {
    command.kind != "", handled.result == "", recovery.phase == "ready",
    val idle = command.ticket == 0
    val eligible = if (idle) lane.phase == "released" else lane.phase != "released" and command.ticket == lane.runId
    val attempt = eligible or fault == "stale"
    val late = lane.phase != "running"
    val abort = command.kind == "abort"
    val current = command.kind == "steer_current"
    val noWrite = eligible and idle and abort
    // The run of a current steer cannot apply it: refused before the store.
    val ended = eligible and current and late
    val quiet = noWrite or ended
    val saved = attempt and (not(quiet) or fault == "idle_write" or (ended and fault == "bound_write")) and outcome != "refused"
    val success = attempt and outcome == "ok" and not(ended)
    all {
      lane.phase != "cancelling" or current,
      not(quiet) or outcome == "ok",
      recovery' = {
        phase: if (attempt and outcome != "ok") "fenced" else "ready",
        held:false, attempts:if (attempt and not(quiet)) 1 else 0, copies:if (saved) 1 else 0
      },
      handled' = { runId: lane.runId, phase: lane.phase, result: if (noWrite) "idle_abort" else if (ended) "ended" else if (attempt) outcome else "stale" },
      record' = if (saved) {
        runId: if (late and not(abort) and fault != "late") lane.runId + 1 else lane.runId,
        closed: late and abort
      } else record,
      acknowledged' = (success or (attempt and fault == "early")),
      signalled' = if (success and abort and (not(late) or fault == "closed")) lane.runId else 0,
      lane' = lane, command' = command,
    }
  }
  // A second command while fenced cannot reach the store. An owning reopen
  // settles the lane and lists saved user inputs for an explicit choice.
  action RetryFenced = all {
    recovery.phase == "fenced", recovery.attempts == 1,
    recovery' = if (fault == "fenced_write") recovery.with("attempts", 2).with("copies", recovery.copies + 1) else recovery,
    lane' = lane, command' = command, handled' = handled, record' = record,
    signalled' = signalled, acknowledged' = acknowledged,
  }
  action Reopen = all {
    recovery.phase == "fenced",
    // The reopen cancels the run in work, which closes a current steer: it is not held.
    recovery' = {phase:"reopened", held:record.runId > 0 and command.kind != "abort" and command.kind != "steer_current",
                 attempts:recovery.attempts + (if (fault == "replay_lost") 1 else 0),
                 copies:recovery.copies + (if (fault == "replay_lost") 1 else 0)},
    lane' = lane.with("phase", "released"), command' = command, handled' = handled, record' = record,
    signalled' = signalled, acknowledged' = acknowledged,
  }
  action step = any {
    RetryFenced, Reopen,
    nondet kind = Set("steer", "steer_current", "follow_up", "abort").oneOf()
    Capture(kind),
    nondet destination = Set("cancelling", "terminal", "released", "running").oneOf()
    Move(destination),
    // An unacknowledged write may have reached disk.
    nondet outcome = Set("ok", "refused", "lost_ack").oneOf()
    Submit(outcome),
    all { (handled.result != "" or (lane.runId == 2 and lane.phase == "released" and command.kind == "")),
          lane' = lane, command' = command, handled' = handled,
          record' = record, signalled' = signalled, acknowledged' = acknowledged, recovery' = recovery },
  }
  val MatchingTicket = record.runId == 0 or
    (if (command.ticket == 0) handled.phase == "released" else handled.runId == command.ticket and handled.phase != "released")
  val ReceiptBeforeAck = acknowledged ==
    ((handled.result == "ok" and record.runId > 0) or
      (handled.result == "idle_abort" and command.kind == "abort" and handled.phase == "released" and record.runId == 0))
  val Routed = record.runId == 0 or
    (record.runId == handled.runId + (if (handled.phase != "running" and command.kind != "abort") 1 else 0)
     and record.closed == (handled.phase == "terminal" and command.kind == "abort"))
  val CancelSignal = signalled ==
    (if (acknowledged and command.kind == "abort" and handled.phase == "running") command.ticket else 0)
  val FailedAdmissionFenced = recovery.attempts <= 1 and recovery.copies == (if (record.runId == 0) 0 else 1) and
    (recovery.phase == "ready" or
      (Set("refused", "lost_ack").contains(handled.result) and not(acknowledged) and signalled == 0 and
       recovery.held == (recovery.phase == "reopened" and handled.result == "lost_ack" and
         command.kind != "abort" and command.kind != "steer_current")))
  // A current steer has a record only on the run that was in work at admission.
  val BoundStaysOnRun = command.kind != "steer_current" or record.runId == 0 or
    (record.runId == handled.runId and handled.phase == "running")
  // Its refusal is quiet: no record, no acknowledgement, no store attempt, no fence.
  val EndedIsQuiet = handled.result != "ended" or
    (command.kind == "steer_current" and handled.phase != "running" and record.runId == 0 and
     not(acknowledged) and signalled == 0 and recovery.phase == "ready" and recovery.attempts == 0)
  val Safe = FailedAdmissionFenced and MatchingTicket and ReceiptBeforeAck and Routed and CancelSignal and
    BoundStaysOnRun and EndedIsQuiet
}

module acp_controls {
  import acp_controls_protocol(fault="none").*
  run idleFollowTest = init.then(Move("terminal")).then(Move("released")).then(Capture("follow_up")).then(Submit("ok"))
    .expect(Safe and acknowledged and record.runId == 2 and lane.phase == "released")
  run idleAbortTest = init.then(Move("terminal")).then(Move("released")).then(Capture("abort")).then(Submit("ok"))
    .expect(Safe and acknowledged and record.runId == 0 and signalled == 0)
  run busyIdleTest = init.then(Move("terminal")).then(Move("released")).then(Capture("steer")).then(Move("running")).then(Submit("ok"))
    .expect(Safe and not(acknowledged) and record.runId == 0)
  run lateSteerTest = init.then(Capture("steer")).then(Move("terminal")).then(Submit("ok"))
    .expect(Safe and acknowledged and record.runId == 2)
  run lateFollowTest = init.then(Move("terminal")).then(Capture("follow_up")).then(Submit("ok"))
    .expect(Safe and acknowledged and record.runId == 2)
  run lateAbortTest = init.then(Capture("abort")).then(Move("terminal")).then(Submit("ok"))
    .expect(Safe and acknowledged and record.closed and signalled == 0)
  run liveAbortTest = init.then(Capture("abort")).then(Submit("ok"))
    .expect(Safe and acknowledged and signalled == 1)
  run staleTargetTest = init.then(Capture("abort")).then(Move("terminal")).then(Move("released"))
    .then(Move("running")).then(Submit("ok")).expect(Safe and handled.result == "stale" and record.runId == 0)
  run failedWriteTest = init.then(Capture("abort")).then(Submit("refused"))
    .expect(Safe and not(acknowledged) and record.runId == 0 and signalled == 0)
  run reopenSavedFollowTest = init.then(Capture("follow_up")).then(Submit("lost_ack"))
    .then(RetryFenced).then(Reopen).expect(Safe and recovery.held and not(acknowledged))
  run reopenMissingSteerTest = init.then(Capture("steer")).then(Submit("refused"))
    .then(RetryFenced).then(Reopen).expect(Safe and not(recovery.held) and record.runId == 0)
  run ambiguousWriteTest = init.then(Capture("abort")).then(Submit("lost_ack"))
    .expect(Safe and not(acknowledged) and record.runId == 1 and signalled == 0)
  run currentSteerTest = init.then(Capture("steer_current")).then(Submit("ok"))
    .expect(Safe and acknowledged and record.runId == 1 and not(record.closed))
  run currentTerminalTest = init.then(Capture("steer_current")).then(Move("terminal")).then(Submit("ok"))
    .expect(Safe and handled.result == "ended" and not(acknowledged) and record.runId == 0 and recovery.phase == "ready")
  run currentCancellingTest = init.then(Capture("steer_current")).then(Move("cancelling")).then(Submit("ok"))
    .expect(Safe and handled.result == "ended" and not(acknowledged) and record.runId == 0 and recovery.phase == "ready")
  run currentIdleTest = init.then(Move("terminal")).then(Move("released")).then(Capture("steer_current")).then(Submit("ok"))
    .expect(Safe and handled.result == "ended" and not(acknowledged) and record.runId == 0 and recovery.phase == "ready")
  run currentStaleTest = init.then(Capture("steer_current")).then(Move("terminal")).then(Move("released"))
    .then(Move("running")).then(Submit("ok")).expect(Safe and handled.result == "stale" and record.runId == 0)
  run reopenSavedCurrentTest = init.then(Capture("steer_current")).then(Submit("lost_ack"))
    .then(RetryFenced).then(Reopen).expect(Safe and not(recovery.held) and not(acknowledged) and record.runId == 1)
}
module acp_controls_fenced_write {
  import acp_controls_protocol(fault="fenced_write").*
  run fenceTest = init.then(Capture("follow_up")).then(Submit("refused"))
    .then(RetryFenced).expect(not(FailedAdmissionFenced))
}
module acp_controls_replay_lost {
  import acp_controls_protocol(fault="replay_lost").*
  run repeatedSaveTest = init.then(Capture("steer")).then(Submit("lost_ack"))
    .then(Reopen).expect(not(FailedAdmissionFenced))
}
module acp_controls_closed {
  import acp_controls_protocol(fault="closed").*
  run closedSignalTest = init.then(Capture("abort")).then(Move("terminal")).then(Submit("ok")).expect(not(CancelSignal))
}
module acp_controls_early {
  import acp_controls_protocol(fault="early").*
  run earlyAckTest = init.then(Capture("steer")).then(Submit("lost_ack")).expect(not(ReceiptBeforeAck))
}
module acp_controls_stale {
  import acp_controls_protocol(fault="stale").*
  run staleWriteTest = init.then(Capture("steer")).then(Move("terminal")).then(Move("released"))
    .then(Move("running")).then(Submit("ok")).expect(not(MatchingTicket))
}
module acp_controls_late {
  import acp_controls_protocol(fault="late").*
  run wrongRunTest = init.then(Capture("follow_up")).then(Move("terminal")).then(Submit("ok")).expect(not(Routed))
}

// The refusal of a current steer writes it as a late steer of the next run.
module acp_controls_bound_write {
  import acp_controls_protocol(fault="bound_write").*
  run strandedSteerTest = init.then(Capture("steer_current")).then(Move("terminal")).then(Submit("ok"))
    .expect(not(BoundStaysOnRun) and not(EndedIsQuiet))
  run cancelledSteerTest = init.then(Capture("steer_current")).then(Move("cancelling")).then(Submit("ok"))
    .expect(not(BoundStaysOnRun) and not(EndedIsQuiet))
}

module acp_controls_idle_write {
  import acp_controls_protocol(fault="idle_write").*
  run phantomCancelTest = init.then(Move("terminal")).then(Move("released")).then(Capture("abort")).then(Submit("ok"))
    .expect(not(ReceiptBeforeAck))
}

// A live command retains its stream across release. An idle command goes
// through the ready gate. Only the tag below is extra trace instrumentation.
module acp_controls_trace {
  import acp_controls_protocol(fault="none").*
  var taken: {tag:str, value:{argument:str}}
  action Begin = all {init, taken'={tag:"Begin", value:{argument:""}}}
  action Choose(kind: str): bool = all {Capture(kind), taken'={tag:"Choose", value:{argument:kind}}}
  action Advance(phase: str): bool = all {Move(phase), taken'={tag:"Advance", value:{argument:phase}}}
  action Send = all {Submit("ok"), taken'={tag:"Send", value:{argument:""}}}
  run idleFollowTest = Begin.then(Advance("terminal")).then(Advance("released")).then(Choose("follow_up")).then(Send)
  run idleAbortTest = Begin.then(Advance("terminal")).then(Advance("released")).then(Choose("abort")).then(Send)
  run busyIdleTest = Begin.then(Advance("terminal")).then(Advance("released")).then(Choose("steer")).then(Advance("running")).then(Send)
  run steerTest = Begin.then(Choose("steer")).then(Advance("terminal")).then(Send)
  run followTest = Begin.then(Choose("follow_up")).then(Advance("terminal")).then(Send)
  run closedTest = Begin.then(Choose("abort")).then(Advance("terminal")).then(Send)
  run cancelTest = Begin.then(Choose("abort")).then(Send)
  run staleTest = Begin.then(Choose("abort")).then(Advance("terminal")).then(Advance("released"))
    .then(Advance("running")).then(Send)
  run currentSteerTest = Begin.then(Choose("steer_current")).then(Send)
  run currentTerminalTest = Begin.then(Choose("steer_current")).then(Advance("terminal")).then(Send)
  run currentCancellingTest = Begin.then(Choose("steer_current")).then(Advance("cancelling")).then(Send)
  run currentIdleTest = Begin.then(Advance("terminal")).then(Advance("released")).then(Choose("steer_current")).then(Send)
  run currentStaleTest = Begin.then(Choose("steer_current")).then(Advance("terminal")).then(Advance("released"))
    .then(Advance("running")).then(Send)
}

// The ACP reader can enqueue another line as soon as AgentEnd is observable.
// The stream can still own the lane through its final poll and release.
module acp_end_protocol {
  const readDuringDrain: bool
  var s: { phase: str, pending: bool, submitted: bool, handled: str }

  action init = s' = {phase:"stream", pending:false, submitted:false, handled:"none"}
  action End = all { s.phase == "stream", s' = s.with("phase", "drain") }
  action Input = all { not(s.submitted), s' = s.with("pending", true).with("submitted", true) }
  action Read = all {
    s.pending, s.phase != "drain" or readDuringDrain,
    s' = s.with("pending", false).with("handled", s.phase),
  }
  action Release = all { s.phase == "drain", s' = s.with("phase", "idle") }
  action step = any { End, Input, Read, Release }
  val Safe = s.handled != "drain" and (s.submitted == (s.pending or s.handled != "none"))
}
module acp_end {
  import acp_end_protocol(readDuringDrain=false).*
  run afterEndTest = init.then(End).then(Input).then(Release).then(Read)
    .expect(s.handled == "idle" and Safe)
  run beforeEndTest = init.then(Input).then(Read).then(End).then(Release)
    .expect(s.handled == "stream" and Safe)
}
module acp_end_early_read {
  import acp_end_protocol(readDuringDrain=true).*
  run counterexampleTest = init.then(End).then(Input).then(Read).expect(not(Safe))
}
