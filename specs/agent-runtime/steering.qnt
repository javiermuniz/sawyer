// One submitted steer. An ordinary steer may cross a cancellation boundary.
// The chat command binds its pending control to the run that admitted it.
module steering {
  var stage: str
  var scoped: bool
  var current: int
  var target: int
  var disposition: str
  var old: bool

  // Separate initial predicates let TLC check the fixed and faulty systems independently.
  action init = all {
    stage' = "ready", scoped' = false, current' = 1, target' = 0,
    disposition' = "none", old' = false
  }
  action initOld = all {
    stage' = "ready", scoped' = false, current' = 1, target' = 0,
    disposition' = "none", old' = true
  }
  action admit(bound: bool): bool = all {
    stage == "ready", stage' = "waiting", scoped' = bound, current' = current,
    target' = current, disposition' = "pending", old' = old
  }
  action ChatSteer = admit(true)
  action OrdinarySteer = admit(false)
  action Stop = all {
    stage == "waiting", stage' = "ended", scoped' = scoped, current' = current, old' = old,
    if (scoped and not(old)) all { target' = current, disposition' = "closed" }
    else all { target' = current + 1, disposition' = "pending" }
  }
  action Finish = all {
    stage == "waiting", stage' = "ended", scoped' = scoped, current' = current,
    target' = target, disposition' = "applied", old' = old
  }
  action Next = all {
    stage == "ended", stage' = "done", scoped' = scoped, current' = current + 1,
    target' = target, old' = old,
    disposition' = if (disposition == "pending") "applied" else disposition
  }
  action Done = all {
    stage == "done", stage' = stage, scoped' = scoped, current' = current,
    target' = target, disposition' = disposition, old' = old
  }
  action step = any { ChatSteer, OrdinarySteer, Stop, Finish, Next, Done }
  action stopRace = any { ChatSteer, Stop, Next, Done }
  val scopedStaysOnAdmittingRun = not(scoped) or target == 1
  run stopBeforeApplyTest = init.then(ChatSteer).then(Stop).then(Next)
    .expect(disposition == "closed" and scopedStaysOnAdmittingRun)
}
