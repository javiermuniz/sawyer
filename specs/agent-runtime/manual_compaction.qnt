// A manual summary borrows one published image while its provider is running.
// Image numbers represent distinct Arc allocations, including equal-length edits.
module manual_compaction_protocol {
  const fault: str
  pure val callers = Set(0, 1)
  var image: int
  var gate: str
  var captures: int -> int
  var write: { source: int, previous: int, gate: str }

  action init = all {
    image' = 0, gate' = "ready", captures' = callers.mapBy(_ => -1),
    write' = {source: 0, previous: 0, gate: "ready"},
  }
  action Capture(caller: int): bool = all {
    gate == "ready", captures.get(caller) == -1,
    captures' = captures.set(caller, image), image' = image, gate' = gate, write' = write,
  }
  // Each successful competing transaction publishes another image. A failed
  // commit can fence the composition without publishing any new local image.
  action Change(destination: str): bool = all {
    gate == "ready", image < 3,
    gate' = destination, image' = if (destination == "fenced") image else image + 1,
    captures' = captures, write' = write,
  }
  action FinishRun = all {
    gate == "running", image < 3, gate' = "ready", image' = image + 1,
    captures' = captures, write' = write,
  }
  action ReturnSummary(caller: int): bool = {
    val source = captures.get(caller)
    val publish = (gate == "ready" or fault == "ignore_gate")
      and (source == image or fault == "ignore_image")
    all {
      source >= 0, not(publish) or image < 3,
      captures' = captures.set(caller, -1), gate' = gate,
      image' = if (publish) image + 1 else image,
      write' = if (publish) {source: source, previous: image, gate: gate} else write,
    }
  }
  val Safe = write.source == write.previous and write.gate == "ready"
  action step = any {
    nondet caller = callers.oneOf()
    Capture(caller),
    nondet caller = callers.oneOf()
    ReturnSummary(caller),
    nondet destination = Set("ready", "running", "fenced").oneOf()
    Change(destination),
    FinishRun,
    all {image' = image, captures' = captures, gate' = gate, write' = write},
  }
}
module manual_compaction {
  import manual_compaction_protocol(fault="none").*
  run concurrentTest = init.then(Capture(0)).then(Capture(1)).then(ReturnSummary(1))
    .expect(image == 1 and write.previous == 0).then(ReturnSummary(0)).expect(image == 1 and Safe)
  run interveningRunTest = init.then(Capture(0)).then(Change("running")).then(FinishRun)
    .then(ReturnSummary(0)).expect(image == 2 and Safe)
}
module manual_compaction_stale {
  import manual_compaction_protocol(fault="ignore_image").*
  run staleTest = init.then(Capture(0)).then(Change("ready")).then(ReturnSummary(0)).expect(not(Safe))
}
module manual_compaction_fenced {
  import manual_compaction_protocol(fault="ignore_gate").*
  run fencedTest = init.then(Capture(0)).then(Change("fenced")).then(ReturnSummary(0)).expect(not(Safe))
}
