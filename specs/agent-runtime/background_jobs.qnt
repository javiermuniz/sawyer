// One session job. A handoff changes the waiter, never the process.
module background_jobs {
  type Job = { starts: int, live: bool, detached: bool, waiting: bool,
    stopped: bool, stale: bool, finished: bool, delivered: int, collected: int,
    woke: bool, stoppedAtDelivery: bool }
  var j: Job
  action init = j' = { starts: 0, live: false, detached: false, waiting: false,
    stopped: false, stale: false, finished: false, delivered: 0, collected: 0,
    woke: false, stoppedAtDelivery: false }
  action launch = all { j.starts == 0, not(j.stale), j' = { ...j, starts: 1, live: true } }
  action detach = all { j.live, not(j.stopped), not(j.detached), j' = { ...j, detached: true } }
  action finish = all { j.live, j' = { ...j, live: false, finished: true } }
  action waitForResult = all { j.detached, not(j.stale), not(j.waiting), j.delivered + j.collected == 0,
    j' = { ...j, waiting: true } }
  action release = all { j.waiting, j' = { ...j, waiting: false } }
  action collect = all { j.waiting, j.finished, not(j.stale), j' = { ...j, collected: j.collected + 1, waiting: false } }
  action notify = all { j.detached, j.finished, not(j.stale), not(j.waiting), j.delivered + j.collected == 0,
    j' = { ...j, delivered: j.delivered + 1, woke: not(j.stopped), stoppedAtDelivery: j.stopped } }
  action stop = all { j.starts == 1, j' = { ...j, stopped: true } }
  action retire = j' = { ...j, stale: true, live: false }
  action step = any { launch, detach, finish, waitForResult, release, collect, notify, stop, retire, j' = j }
  val Safe = and {
    j.starts <= 1,
    j.delivered + j.collected <= 1,
    j.collected + j.delivered > 0 implies (j.detached and j.finished),
    j.woke implies (j.delivered == 1 and not(j.stoppedAtDelivery)),
    j.stale implies not(j.live),
  }
  run waitWinsTest = init.then(launch).then(detach).then(waitForResult).then(finish).then(collect)
    .then(all { assert(j.collected == 1 and Safe), j' = j })
  run interruptedWaitTest = init.then(launch).then(detach).then(waitForResult).then(finish).then(release).then(notify)
    .then(all { assert(j.woke and Safe), j' = j })
  run stoppedTest = init.then(launch).then(detach).then(stop).then(finish).then(notify)
    .then(all { assert(not(j.woke) and Safe), j' = j })
}
