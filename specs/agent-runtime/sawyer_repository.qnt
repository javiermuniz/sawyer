// Draft for scope/spec review; not yet wired into the area gate.
// One canonical namespace, two callers, two lane images. No path aliases,
// removals, or commits through retained Runtime handles: those handles model
// session-lease lifetime only, not kernel fencing or effect recovery. Native
// tests cover copies/aliases and OS leases. Crash is power loss; process exit
// is DropRepository plus DropHandle (visible unsynced files remain visible).
// Outcomes: 0 no write/error; 1 durable success; 2 visible unsynced/error;
// 3 durable write/lost answer. Inventory certifies an explicit subset on
// failure, including load/sync failure before complete validation. Success
// certifies every lane; only success publishes any handles.
// The backend replaces one lane image. Native conditional-create checks are
// additional defenses; the protocol must be safe using its own inventory.
module sawyer_repository_protocol {
  const EARLY_RELEASE: bool
  const SKIP_INVENTORY: bool
  const SKIP_INVALID: bool
  const CREATE_UNBOUND: bool
  const CONTINUE_FAILED: bool
  const EARLY_ACK: bool
  const RECREATE_MANIFEST: bool
  const OVERWRITE_IMAGE: bool

  pure val CALLERS = Set(0, 1)
  pure val LANES = Set(0, 1)
  type Image = {
    manifest: int, lanes: Set[int], bound: Set[int], invalid: Set[int],
    identities: int -> int, authorities: int -> int
  }
  type State = {
    visible: Image, stable: Image, leases: Set[int], repositories: Set[int],
    acquired: Set[int], unread: Set[int], ready: Set[int], fenced: Set[int], failed: Set[int],
    handles: int -> Set[int], seen: int -> Set[int]
  }
  // Acknowledgments are externally observed facts; identities never repeat,
  // including after a lost answer or restart. Neither field names a fault.
  type History = {acknowledged: Set[(int, int)], nextIdentity: int}
  var k: State
  var h: History
  pure val EMPTY_IMAGE: Image = {
    manifest: 0, lanes: Set(), bound: Set(), invalid: Set(),
    identities: LANES.mapBy(_ => 0), authorities: LANES.mapBy(_ => 0)
  }
  pure val EXISTING = EMPTY_IMAGE.with("manifest", 1).with("lanes", Set(0))
    .with("bound", Set(0)).with("identities", LANES.mapBy(_ => 1))
    .with("authorities", LANES.mapBy(_ => 1))
  pure val EMPTY: State = {
    visible: EMPTY_IMAGE, stable: EMPTY_IMAGE, leases: Set(), repositories: Set(),
    acquired: Set(), unread: Set(), ready: Set(), fenced: Set(), failed: Set(),
    handles: CALLERS.mapBy(_ => Set()), seen: CALLERS.mapBy(_ => Set())
  }
  pure val HISTORY: History = {acknowledged: Set(), nextIdentity: 2}
  pure def users(s: State): Set[int] =
    s.repositories.union(CALLERS.filter(p => s.handles.get(p).size() > 0))
  pure def valid(image: Image): bool =
    image.invalid.size() == 0 and image.lanes.subseteq(image.bound)
      and image.lanes.forall(l => image.authorities.get(l) == image.manifest)
  pure def canUse(s: State, p: int): bool =
    s.repositories.contains(p) and (not(s.fenced.contains(p)) or CONTINUE_FAILED)

  action init = all {k' = EMPTY, h' = HISTORY}
  action initExisting = all {
    k' = EMPTY.with("visible", EXISTING).with("stable", EXISTING),
    h' = HISTORY.with("acknowledged", Set((0, 1)))
  }
  action initInvalid = {
    val image = EXISTING.with("invalid", Set(0))
    all {k' = EMPTY.with("visible", image).with("stable", image),
      h' = HISTORY.with("acknowledged", Set((0, 1)))}
  }
  action initMissingManifest = {
    val image = EXISTING.with("manifest", 0)
    all {k' = EMPTY.with("visible", image).with("stable", image),
      h' = HISTORY.with("acknowledged", Set((0, 1)))}
  }

  // An imported crash image with durable file data but uncertified lane names.
  // No creation has been acknowledged. This seed exercises partial recovery.
  action initUncertified = {
    val image = EXISTING.with("lanes", LANES).with("bound", LANES)
    all {k' = EMPTY.with("visible", image)
      .with("stable", EMPTY_IMAGE.with("manifest", 1)), h' = HISTORY}
  }
  pure def certify(stable: Image, visible: Image, lanes: Set[int]): Image =
    stable.with("lanes", stable.lanes.union(lanes))
      .with("bound", stable.bound.exclude(lanes).union(visible.bound.intersect(lanes)))
      .with("invalid", stable.invalid.exclude(lanes).union(visible.invalid.intersect(lanes)))
      .with("identities", LANES.mapBy(l => if(lanes.contains(l)) visible.identities.get(l) else stable.identities.get(l)))
      .with("authorities", LANES.mapBy(l => if(lanes.contains(l)) visible.authorities.get(l) else stable.authorities.get(l)))

  action Open(p: int): bool = all {
    k.leases.size() == 0, not(k.repositories.contains(p)),
    k' = k.with("leases", Set(p)).with("repositories", k.repositories.union(Set(p)))
      .with("acquired", k.acquired.union(Set(p))).with("seen", k.seen.set(p, Set())),
    h' = h
  }
  action SyncManifest(p: int, outcome: int): bool = {
    val missingWithImages = k.visible.manifest == 0 and k.visible.lanes.size() > 0
    val permitted = not(missingWithImages) or RECREATE_MANIFEST
    val written = permitted and outcome != 0
    val committed = permitted and Set(1, 3).contains(outcome)
    val ok = permitted and outcome == 1
    val authority = if(k.visible.manifest == 0) h.nextIdentity else k.visible.manifest
    all {
      canUse(k, p), k.acquired.contains(p),
      k' = k.with("visible", if(written) k.visible.with("manifest", authority) else k.visible)
        .with("stable", if(committed) k.stable.with("manifest", authority) else k.stable)
        .with("acquired", if(not(ok) and CONTINUE_FAILED) k.acquired else k.acquired.exclude(Set(p)))
        .with("unread", if(ok) k.unread.union(Set(p)) else k.unread)
        .with("fenced", if(ok or CONTINUE_FAILED) k.fenced else k.fenced.union(Set(p)))
        .with("failed", if(ok) k.failed else k.failed.union(Set(p))),
      h' = h.with("nextIdentity", h.nextIdentity + 1)
    }
  }
  action Inventory(p: int, outcome: int, certified: Set[int]): bool = {
    val checked = valid(k.visible)
    val permitted = checked or SKIP_INVALID
    val ok = permitted and outcome == 1
    val found = if(SKIP_INVALID) k.visible.lanes.exclude(k.visible.invalid) else k.visible.lanes
    all {
      canUse(k, p), k.unread.contains(p),
      certified.subseteq(k.visible.lanes),
      Set(1, 3).contains(outcome) implies certified == k.visible.lanes,
      k' = k.with("unread", if(not(ok) and CONTINUE_FAILED) k.unread else k.unread.exclude(Set(p)))
        .with("ready", if(ok) k.ready.union(Set(p)) else k.ready)
        .with("seen", if(ok) k.seen.set(p, found) else k.seen)
        .with("handles", if(ok) k.handles.set(p, found) else k.handles)
        .with("stable", certify(k.stable, k.visible, certified))
        .with("fenced", if(ok or CONTINUE_FAILED) k.fenced else k.fenced.union(Set(p)))
        .with("failed", if(ok) k.failed else k.failed.union(Set(p))),
      h' = h
    }
  }
  action Create(p: int, lane: int, outcome: int): bool = {
    val known = k.seen.get(p).contains(lane)
    val image = k.visible.with("lanes", k.visible.lanes.union(Set(lane)))
      .with("bound", if(CREATE_UNBOUND) k.visible.bound.exclude(Set(lane)) else k.visible.bound.union(Set(lane)))
      .with("invalid", k.visible.invalid.exclude(Set(lane)))
      .with("identities", k.visible.identities.set(lane, h.nextIdentity))
      .with("authorities", k.visible.authorities.set(lane, k.visible.manifest))
    val committed = Set(1, 3).contains(outcome)
    val ack = outcome == 1 or (EARLY_ACK and outcome == 2)
    all {
      canUse(k, p), k.stable.manifest != 0,
      k.ready.contains(p) or (SKIP_INVENTORY and k.unread.contains(p)),
      not(known) or OVERWRITE_IMAGE,
      k' = k.with("unread", k.unread.exclude(Set(p)))
        .with("visible", if(outcome != 0) image else k.visible)
        .with("stable", if(committed) image else k.stable)
        .with("handles", if(ack) k.handles.set(p, k.handles.get(p).union(Set(lane))) else k.handles)
        .with("seen", if(ack) k.seen.set(p, k.seen.get(p).union(Set(lane))) else k.seen)
        .with("ready", if(ack) k.ready.union(Set(p)) else if(CONTINUE_FAILED) k.ready else k.ready.exclude(Set(p)))
        .with("fenced", if(ack or CONTINUE_FAILED) k.fenced else k.fenced.union(Set(p)))
        .with("failed", if(ack) k.failed else k.failed.union(Set(p))),
      h' = h.with("acknowledged", if(ack) h.acknowledged.union(Set((lane, h.nextIdentity))) else h.acknowledged)
        .with("nextIdentity", h.nextIdentity + 1)
    }
  }
  action DropRepository(p: int): bool = all {
    k.repositories.contains(p),
    k' = k.with("repositories", k.repositories.exclude(Set(p)))
      .with("acquired", k.acquired.exclude(Set(p)))
      .with("unread", k.unread.exclude(Set(p)))
      .with("ready", k.ready.exclude(Set(p)))
      .with("fenced", k.fenced.exclude(Set(p)))
      .with("failed", k.failed.exclude(Set(p)))
      .with("leases", if(EARLY_RELEASE or k.handles.get(p).size() == 0) k.leases.exclude(Set(p)) else k.leases),
    h' = h
  }
  action DropHandle(p: int, lane: int): bool = {
    val remaining = k.handles.get(p).exclude(Set(lane))
    all {
      k.handles.get(p).contains(lane),
      k' = k.with("handles", k.handles.set(p, remaining))
        .with("leases", if(not(k.repositories.contains(p)) and remaining.size() == 0) k.leases.exclude(Set(p)) else k.leases),
      h' = h
    }
  }
  action Crash = all {
    users(k).size() > 0,
    k' = EMPTY.with("visible", k.stable).with("stable", k.stable), h' = h
  }
  action step = {
    nondet p = CALLERS.oneOf()
    nondet lane = LANES.oneOf()
    nondet outcome = Set(0, 1, 2, 3).oneOf()
    nondet certified = Set(Set(), Set(0), Set(1), LANES).oneOf()
    any {Open(p), SyncManifest(p, outcome), Inventory(p, outcome, certified),
      Create(p, lane, outcome), DropRepository(p), DropHandle(p, lane), Crash}
  }

  val PhasePartition =
    k.acquired.union(k.unread).union(k.ready).union(k.fenced) == k.repositories
      and k.acquired.intersect(k.unread.union(k.ready).union(k.fenced)) == Set()
      and k.unread.intersect(k.ready.union(k.fenced)) == Set()
      and k.ready.intersect(k.fenced) == Set()
  val OneSessionLease = k.leases.size() <= 1 and users(k).size() <= 1 and users(k).subseteq(k.leases)
  val ReadyInventoryComplete = k.ready.forall(p => k.seen.get(p) == k.visible.lanes)
  val ReadyImagesValid = k.ready.size() == 0 or valid(k.visible)
  val DurableImagesBound = k.stable.lanes.subseteq(k.stable.bound)
  val FailureFenced = k.failed.subseteq(k.fenced) and k.failed.intersect(k.ready) == Set()
  val AckIsDurable = h.acknowledged.forall(pair =>
    k.stable.lanes.contains(pair._1) and k.stable.identities.get(pair._1) == pair._2)
  val ManifestMatchesImages = k.stable.manifest == 0 or
    k.stable.lanes.forall(l => k.stable.authorities.get(l) == k.stable.manifest)
  val Safe = PhasePartition and OneSessionLease and ReadyInventoryComplete and ReadyImagesValid and
    DurableImagesBound and FailureFenced and AckIsDurable and ManifestMatchesImages

  run createAndRestartTest = init.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(Create(0, 0, 1)).then(Crash).then(Open(1)).then(SyncManifest(1, 1)).then(Inventory(1, 1, k.visible.lanes)).expect(Safe and k.seen.get(1) == Set(0))
  run retainedHandleTest = initExisting.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(DropRepository(0)).expect(Safe and k.leases == Set(0))
  run finalHandleReleaseTest = initExisting.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(DropRepository(0)).then(DropHandle(0, 0)).then(Open(1)).then(SyncManifest(1, 1)).expect(Safe and k.leases == Set(1))
  run twoHandlesTest = initExisting.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(Create(0, 1, 1)).then(DropRepository(0)).then(DropHandle(0, 0)).expect(Safe and k.leases == Set(0))
  run unknownCreateTest = init.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(Create(0, 0, 3)).then(Crash).then(Open(1)).then(SyncManifest(1, 1)).then(Inventory(1, 1, k.visible.lanes)).expect(Safe and k.seen.get(1) == Set(0) and h.acknowledged == Set())
  run unknownCreateRetainedHandleTest = initExisting.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(Create(0, 1, 3)).then(DropRepository(0)).then(DropHandle(0, 0)).then(Open(1)).then(SyncManifest(1, 1)).then(Inventory(1, 1, k.visible.lanes)).expect(Safe and k.seen.get(1) == Set(0, 1))
  run lostCreateTest = init.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(Create(0, 0, 2)).then(Crash).then(Open(1)).then(SyncManifest(1, 1)).then(Inventory(1, 1, k.visible.lanes)).expect(Safe and k.seen.get(1) == Set())
  run invalidInventoryTest = initInvalid.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).expect(Safe and k.fenced == Set(0) and k.handles.get(0) == Set())
  run partialCertificationTest = initUncertified.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 0, Set(0))).expect(Safe and k.stable.lanes == Set(0) and k.visible.lanes == LANES and k.fenced == Set(0) and k.handles.get(0) == Set()).then(Crash).then(Open(1)).then(SyncManifest(1, 1)).then(Inventory(1, 1, Set(0))).expect(Safe and k.seen.get(1) == Set(0))
  run manifestDoesNotCertifyLanesTest = initUncertified.then(Open(0)).then(SyncManifest(0, 1)).expect(Safe and k.stable.lanes == Set() and k.unread == Set(0))
  run missingManifestTest = initMissingManifest.then(Open(0)).then(SyncManifest(0, 1)).expect(Safe and k.fenced == Set(0) and k.visible.manifest == 0)
}

module sawyer_repository_fixed { import sawyer_repository_protocol(EARLY_RELEASE=false,SKIP_INVENTORY=false,SKIP_INVALID=false,CREATE_UNBOUND=false,CONTINUE_FAILED=false,EARLY_ACK=false,RECREATE_MANIFEST=false,OVERWRITE_IMAGE=false).* }
module sawyer_repository_early_release {
  import sawyer_repository_protocol(EARLY_RELEASE=true,SKIP_INVENTORY=false,SKIP_INVALID=false,CREATE_UNBOUND=false,CONTINUE_FAILED=false,EARLY_ACK=false,RECREATE_MANIFEST=false,OVERWRITE_IMAGE=false).*
  run counterexampleTest = initExisting.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(DropRepository(0)).then(Open(1)).then(SyncManifest(1, 1)).expect(not(OneSessionLease))
}
module sawyer_repository_skip_inventory {
  import sawyer_repository_protocol(EARLY_RELEASE=false,SKIP_INVENTORY=true,SKIP_INVALID=false,CREATE_UNBOUND=false,CONTINUE_FAILED=false,EARLY_ACK=false,RECREATE_MANIFEST=false,OVERWRITE_IMAGE=false).*
  run counterexampleTest = initExisting.then(Open(0)).then(SyncManifest(0, 1)).then(Create(0, 0, 1)).expect(not(AckIsDurable))
}
module sawyer_repository_skip_invalid {
  import sawyer_repository_protocol(EARLY_RELEASE=false,SKIP_INVENTORY=false,SKIP_INVALID=true,CREATE_UNBOUND=false,CONTINUE_FAILED=false,EARLY_ACK=false,RECREATE_MANIFEST=false,OVERWRITE_IMAGE=false).*
  run counterexampleTest = initInvalid.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(Create(0, 0, 1)).expect(not(AckIsDurable))
}
module sawyer_repository_create_unbound {
  import sawyer_repository_protocol(EARLY_RELEASE=false,SKIP_INVENTORY=false,SKIP_INVALID=false,CREATE_UNBOUND=true,CONTINUE_FAILED=false,EARLY_ACK=false,RECREATE_MANIFEST=false,OVERWRITE_IMAGE=false).*
  run counterexampleTest = init.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(Create(0, 0, 1)).then(Crash).expect(not(DurableImagesBound))
}
module sawyer_repository_continue_failed {
  import sawyer_repository_protocol(EARLY_RELEASE=false,SKIP_INVENTORY=false,SKIP_INVALID=false,CREATE_UNBOUND=false,CONTINUE_FAILED=true,EARLY_ACK=false,RECREATE_MANIFEST=false,OVERWRITE_IMAGE=false).*
  run counterexampleTest = init.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(Create(0, 0, 3)).then(Create(0, 1, 1)).expect(not(FailureFenced))
}
module sawyer_repository_early_ack {
  import sawyer_repository_protocol(EARLY_RELEASE=false,SKIP_INVENTORY=false,SKIP_INVALID=false,CREATE_UNBOUND=false,CONTINUE_FAILED=false,EARLY_ACK=true,RECREATE_MANIFEST=false,OVERWRITE_IMAGE=false).*
  run counterexampleTest = init.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(Create(0, 0, 2)).expect(not(AckIsDurable))
}
module sawyer_repository_recreate_manifest {
  import sawyer_repository_protocol(EARLY_RELEASE=false,SKIP_INVENTORY=false,SKIP_INVALID=false,CREATE_UNBOUND=false,CONTINUE_FAILED=false,EARLY_ACK=false,RECREATE_MANIFEST=true,OVERWRITE_IMAGE=false).*
  run counterexampleTest = initMissingManifest.then(Open(0)).then(SyncManifest(0, 1)).expect(not(ManifestMatchesImages))
}
module sawyer_repository_overwrite {
  import sawyer_repository_protocol(EARLY_RELEASE=false,SKIP_INVENTORY=false,SKIP_INVALID=false,CREATE_UNBOUND=false,CONTINUE_FAILED=false,EARLY_ACK=false,RECREATE_MANIFEST=false,OVERWRITE_IMAGE=true).*
  run counterexampleTest = initExisting.then(Open(0)).then(SyncManifest(0, 1)).then(Inventory(0, 1, k.visible.lanes)).then(Create(0, 0, 1)).expect(not(AckIsDurable))
}
