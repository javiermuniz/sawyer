// -*- mode: Bluespec; -*-
//
// Persistent interactive UI lifecycle for foreground and background `ask_user`
// calls in Sawyer. Models `App` (`Mode::Ask`, `Mode::Held`, `pending_asks`)
// coupled with `AskBroker` (`AskEvent::Opened`, `AskEvent::Cancelled`,
// `resolve`, `dismiss_all`).
//
// Key properties:
// 1. Every pending ask in `AskBroker` is either shown in `Mode::Ask` or queued
//    in `pending_asks`. No ask is orphaned when a turn ends or a modal opens.
// 2. When the UI returns to `Mode::Normal`, the oldest queued ask opens next.
// 3. Each ask resolves at most once as answered, dismissed, or cancelled.
module async_ask_protocol {
  const CLOSE_ASK_ON_TURN_END: bool
  const OVERWRITE_ACTIVE_ASK: bool
  const DROP_ASK_ON_MODAL: bool
  const NO_PROMOTE_ON_CLOSE: bool

  pure val MAX_ASKS: int = 3

  type AskUiState = {
    streaming: bool,
    modal: str,
    activeAsk: int,
    queued: List[int],
    pending: Set[int],
    answered: Set[int],
    dismissed: Set[int],
    cancelled: Set[int],
    nextId: int,
  }

  var k: AskUiState

  pure def listToSet(xs: List[int]): Set[int] =
    xs.foldl(Set(), (acc, x) => acc.union(Set(x)))

  pure def removeFromList(xs: List[int], target: int): List[int] =
    xs.foldl(List(), (acc, x) => if (x == target) acc else acc.append(x))

  pure def tailList(xs: List[int]): List[int] =
    if (xs.length() <= 1) List() else xs.slice(1, xs.length())

  pure def prependList(x: int, xs: List[int]): List[int] =
    List(x).concat(xs)

  action init = {
    k' = {
      streaming: false,
      modal: "normal",
      activeAsk: 0,
      queued: List(),
      pending: Set(),
      answered: Set(),
      dismissed: Set(),
      cancelled: Set(),
      nextId: 1,
    }
  }

  action StartTurn = all {
    not(k.streaming),
    k' = { ...k, streaming: true },
  }

  action EndTurn = all {
    k.streaming,
    if (CLOSE_ASK_ON_TURN_END and k.modal == "ask") {
      k' = { ...k, streaming: false, modal: "normal", activeAsk: 0 }
    } else {
      k' = { ...k, streaming: false }
    },
  }

  action OpenAsk = all {
    k.nextId <= MAX_ASKS,
    val id = k.nextId
    val pending2 = k.pending.union(Set(id))
    if (k.modal == "normal") {
      k' = {
        ...k,
        modal: "ask",
        activeAsk: id,
        pending: pending2,
        nextId: id + 1,
      }
    } else if (OVERWRITE_ACTIVE_ASK and k.modal == "ask") {
      k' = {
        ...k,
        activeAsk: id,
        pending: pending2,
        nextId: id + 1,
      }
    } else {
      k' = {
        ...k,
        queued: k.queued.append(id),
        pending: pending2,
        nextId: id + 1,
      }
    },
  }

  action AnswerActive = all {
    k.modal == "ask",
    k.activeAsk != 0,
    val id = k.activeAsk
    val nextModal = if (k.queued.length() > 0) "ask" else "normal"
    val nextActive = if (k.queued.length() > 0) k.queued[0] else 0
    val nextQueued = if (k.queued.length() > 0) tailList(k.queued) else List()
    k' = {
      ...k,
      modal: nextModal,
      activeAsk: nextActive,
      queued: nextQueued,
      pending: k.pending.exclude(Set(id)),
      answered: k.answered.union(Set(id)),
    },
  }

  action DismissActive = all {
    k.modal == "ask",
    k.activeAsk != 0,
    val id = k.activeAsk
    val nextModal = if (k.queued.length() > 0) "ask" else "normal"
    val nextActive = if (k.queued.length() > 0) k.queued[0] else 0
    val nextQueued = if (k.queued.length() > 0) tailList(k.queued) else List()
    k' = {
      ...k,
      modal: nextModal,
      activeAsk: nextActive,
      queued: nextQueued,
      pending: k.pending.exclude(Set(id)),
      dismissed: k.dismissed.union(Set(id)),
    },
  }

  action CancelAsk(id: int): bool = all {
    id.in(k.pending),
    if (k.modal == "ask" and k.activeAsk == id) {
      val nextModal = if (k.queued.length() > 0) "ask" else "normal"
      val nextActive = if (k.queued.length() > 0) k.queued[0] else 0
      val nextQueued = if (k.queued.length() > 0) tailList(k.queued) else List()
      k' = {
        ...k,
        modal: nextModal,
        activeAsk: nextActive,
        queued: nextQueued,
        pending: k.pending.exclude(Set(id)),
        cancelled: k.cancelled.union(Set(id)),
      }
    } else {
      k' = {
        ...k,
        queued: removeFromList(k.queued, id),
        pending: k.pending.exclude(Set(id)),
        cancelled: k.cancelled.union(Set(id)),
      }
    },
  }

  action OpenHeld = all {
    k.modal != "held",
    if (k.modal == "ask" and k.activeAsk != 0) {
      val nextQueued =
        if (DROP_ASK_ON_MODAL) k.queued else prependList(k.activeAsk, k.queued)
      k' = { ...k, modal: "held", activeAsk: 0, queued: nextQueued }
    } else {
      k' = { ...k, modal: "held", activeAsk: 0 }
    },
  }

  action CloseHeld = all {
    k.modal == "held",
    if (NO_PROMOTE_ON_CLOSE or k.queued.length() == 0) {
      k' = { ...k, modal: "normal", activeAsk: 0 }
    } else {
      k' = {
        ...k,
        modal: "ask",
        activeAsk: k.queued[0],
        queued: tailList(k.queued),
      }
    },
  }

  action ClearAsks = all {
    k.pending.size() > 0,
    val nextModal = if (k.modal == "ask") "normal" else k.modal
    k' = {
      ...k,
      modal: nextModal,
      activeAsk: 0,
      queued: List(),
      pending: Set(),
      dismissed: k.dismissed.union(k.pending),
    },
  }

  action step = any {
    StartTurn,
    EndTurn,
    OpenAsk,
    AnswerActive,
    DismissActive,
    nondet cancel_id = k.pending.oneOf()
    CancelAsk(cancel_id),
    OpenHeld,
    CloseHeld,
    ClearAsks,
  }

  val activeSet: Set[int] = if (k.activeAsk == 0) Set() else Set(k.activeAsk)
  val queuedSet: Set[int] = listToSet(k.queued)
  val issuedIds: Set[int] = 1.to(k.nextId - 1)

  val ModalConsistency: bool =
    (k.modal == "ask") == (k.activeAsk != 0)

  val NoDuplicateQueued: bool = and {
    queuedSet.size() == k.queued.length(),
    activeSet.intersect(queuedSet).size() == 0,
  }

  val PendingAsksVisibleOrQueued: bool =
    k.pending == activeSet.union(queuedSet)

  val NormalModeHasNoQueuedAsks: bool =
    k.modal == "normal" implies k.queued.length() == 0

  val DisjointOutcomes: bool = and {
    k.pending.intersect(k.answered).size() == 0,
    k.pending.intersect(k.dismissed).size() == 0,
    k.pending.intersect(k.cancelled).size() == 0,
    k.answered.intersect(k.dismissed).size() == 0,
    k.answered.intersect(k.cancelled).size() == 0,
    k.dismissed.intersect(k.cancelled).size() == 0,
    k.pending.union(k.answered).union(k.dismissed).union(k.cancelled) == issuedIds,
  }

  val Safe: bool = and {
    ModalConsistency,
    NoDuplicateQueued,
    PendingAsksVisibleOrQueued,
    NormalModeHasNoQueuedAsks,
    DisjointOutcomes,
  }

  run survivesTurnEndTest = init
    .then(StartTurn).then(OpenAsk).then(EndTurn).then(AnswerActive)
    .expect(Safe and k.answered == Set(1) and k.modal == "normal")

  run queuesAndPromotesFifoTest = init
    .then(OpenAsk).then(OpenAsk).then(AnswerActive).then(DismissActive)
    .expect(Safe and k.answered == Set(1) and k.dismissed == Set(2) and k.modal == "normal")

  run modalParksAndRestoresAskTest = init
    .then(OpenAsk).then(OpenHeld).then(OpenAsk).then(CloseHeld)
    .expect(Safe and k.modal == "ask" and k.activeAsk == 1 and k.queued == List(2))

  run cancelQueuedLeavesActiveTest = init
    .then(OpenAsk).then(OpenAsk).then(CancelAsk(2)).then(AnswerActive)
    .expect(Safe and k.cancelled == Set(2) and k.answered == Set(1) and k.modal == "normal")

  run clearAsksDismissesAllTest = init
    .then(OpenAsk).then(OpenAsk).then(ClearAsks)
    .expect(Safe and k.dismissed == Set(1, 2) and k.pending == Set() and k.modal == "normal")
}

module async_ask_fixed {
  import async_ask_protocol(
    CLOSE_ASK_ON_TURN_END=false,
    OVERWRITE_ACTIVE_ASK=false,
    DROP_ASK_ON_MODAL=false,
    NO_PROMOTE_ON_CLOSE=false,
  ).*
}

module async_ask_close_on_turn_end {
  import async_ask_protocol(
    CLOSE_ASK_ON_TURN_END=true,
    OVERWRITE_ACTIVE_ASK=false,
    DROP_ASK_ON_MODAL=false,
    NO_PROMOTE_ON_CLOSE=false,
  ).*
  run counterexampleTest = init.then(StartTurn).then(OpenAsk).then(EndTurn)
    .expect(not(PendingAsksVisibleOrQueued))
}

module async_ask_overwrite_active {
  import async_ask_protocol(
    CLOSE_ASK_ON_TURN_END=false,
    OVERWRITE_ACTIVE_ASK=true,
    DROP_ASK_ON_MODAL=false,
    NO_PROMOTE_ON_CLOSE=false,
  ).*
  run counterexampleTest = init.then(OpenAsk).then(OpenAsk)
    .expect(not(PendingAsksVisibleOrQueued))
}

module async_ask_drop_on_modal {
  import async_ask_protocol(
    CLOSE_ASK_ON_TURN_END=false,
    OVERWRITE_ACTIVE_ASK=false,
    DROP_ASK_ON_MODAL=true,
    NO_PROMOTE_ON_CLOSE=false,
  ).*
  run counterexampleTest = init.then(OpenAsk).then(OpenHeld)
    .expect(not(PendingAsksVisibleOrQueued))
}

module async_ask_no_promote_on_close {
  import async_ask_protocol(
    CLOSE_ASK_ON_TURN_END=false,
    OVERWRITE_ACTIVE_ASK=false,
    DROP_ASK_ON_MODAL=false,
    NO_PROMOTE_ON_CLOSE=true,
  ).*
  run counterexampleTest = init.then(OpenHeld).then(OpenAsk).then(CloseHeld)
    .expect(not(NormalModeHasNoQueuedAsks))
}
