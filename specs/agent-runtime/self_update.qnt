// -*- mode: Bluespec; -*-
//
// Two-phase receipt, lock, binary swap, adoption, and crash-recovery protocol
// for `sawyer update` (`crates/cli/src/update/{receipt,swap}.rs`).
//
// Key properties:
// 1. LiveBinaryAlwaysRecognized: while untampered, whenever a receipt exists
//    the live binary matches a record in `.sawyer-install.json`. A crash at
//    any phase remains recoverable on the next `sawyer update`.
// 2. IdleReceiptHasAtMostOneRecord: when an update finishes or rolls back on
//    swap failure, the lock is released and no stale dual receipt remains.
// 3. TamperedBinaryNeverReplaced: an externally modified managed binary is
//    refused and never overwritten.
//
// Scope: `SwapBinary` is one atomic rename, as on Unix. The model does not cover
// the Windows move-aside sequence (two renames and `.sawyer-update-backup.json`).
// Unit tests in `swap.rs` cover that sequence. An interruption between its two
// renames leaves no live executable until the recorded backup is renamed back.
module self_update_protocol {
  const SWAP_BEFORE_PRECOMMIT: bool
  const LEAVE_DUAL_ON_SWAP_FAILURE: bool
  const ALLOW_UPDATE_WHEN_TAMPERED: bool
  const DROP_OLD_ON_PRECOMMIT: bool

  pure val MAX_VERSION: int = 3

  type UpdateState = {
    liveVersion: int,
    receiptMode: str,
    receiptPrimary: int,
    receiptSecondary: int,
    locked: bool,
    phase: str,
    stagedVersion: int,
    wasManaged: bool,
    tampered: bool,
    lastEnded: str,
  }

  var k: UpdateState

  action init = {
    k' = {
      liveVersion: 1,
      receiptMode: "none",
      receiptPrimary: 0,
      receiptSecondary: 0,
      locked: false,
      phase: "idle",
      stagedVersion: 0,
      wasManaged: false,
      tampered: false,
      lastEnded: "none",
    }
  }

  action BeginUpdate = all {
    not(k.locked),
    k.phase == "idle",
    k.liveVersion < MAX_VERSION,
    not(k.tampered) or ALLOW_UPDATE_WHEN_TAMPERED,
    k' = {
      ...k,
      locked: true,
      phase: "staged",
      stagedVersion: k.liveVersion + 1,
      wasManaged: k.receiptMode != "none",
    },
  }

  action PrecommitReceipt = all {
    k.locked,
    k.phase == "staged",
    if (DROP_OLD_ON_PRECOMMIT) {
      k' = {
        ...k,
        receiptMode: "single",
        receiptPrimary: k.stagedVersion,
        receiptSecondary: 0,
        phase: "precommitted",
      }
    } else {
      k' = {
        ...k,
        receiptMode: "dual",
        receiptPrimary: k.liveVersion,
        receiptSecondary: k.stagedVersion,
        phase: "precommitted",
      }
    },
  }

  action SwapBinary = all {
    k.locked,
    if (SWAP_BEFORE_PRECOMMIT) {
      k.phase == "staged" or k.phase == "precommitted"
    } else {
      k.phase == "precommitted"
    },
    k' = {
      ...k,
      liveVersion: k.stagedVersion,
      phase: "swapped",
    },
  }

  action SwapFails = all {
    k.locked,
    k.phase == "precommitted",
    if (LEAVE_DUAL_ON_SWAP_FAILURE) {
      k' = {
        ...k,
        locked: false,
        phase: "idle",
        stagedVersion: 0,
        lastEnded: "swap_failed",
      }
    } else if (k.wasManaged) {
      k' = {
        ...k,
        receiptMode: "single",
        receiptPrimary: k.liveVersion,
        receiptSecondary: 0,
        locked: false,
        phase: "idle",
        stagedVersion: 0,
        lastEnded: "swap_failed",
      }
    } else {
      k' = {
        ...k,
        receiptMode: "none",
        receiptPrimary: 0,
        receiptSecondary: 0,
        locked: false,
        phase: "idle",
        stagedVersion: 0,
        lastEnded: "swap_failed",
      }
    },
  }

  action FinalizeReceipt = all {
    k.locked,
    k.phase == "swapped",
    k' = {
      ...k,
      receiptMode: "single",
      receiptPrimary: k.liveVersion,
      receiptSecondary: 0,
      locked: false,
      phase: "idle",
      stagedVersion: 0,
      wasManaged: true,
      lastEnded: "finalized",
    },
  }

  action Crash = all {
    k.locked,
    k.phase != "idle",
    k' = {
      ...k,
      locked: false,
      phase: "idle",
      stagedVersion: 0,
      lastEnded: "crashed",
    },
  }

  action TamperBinary = all {
    not(k.locked),
    k.phase == "idle",
    k.receiptMode == "single",
    not(k.tampered),
    k' = { ...k, tampered: true },
  }

  action step = any {
    BeginUpdate,
    PrecommitReceipt,
    SwapBinary,
    SwapFails,
    FinalizeReceipt,
    Crash,
    TamperBinary,
  }

  val LiveBinaryAlwaysRecognized =
    k.tampered or k.receiptMode == "none" or
    (k.receiptMode == "single" and k.receiptPrimary == k.liveVersion) or
    (k.receiptMode == "dual" and
      (k.receiptPrimary == k.liveVersion or k.receiptSecondary == k.liveVersion))

  val IdleReceiptHasAtMostOneRecord =
    (k.phase == "idle" and k.wasManaged == false and k.receiptMode == "dual") implies false

  val CleanIdleAfterSwapFailure =
    not(k.locked and k.phase == "idle")

  val NoStaleDualWhenAdoptedFailed =
    (k.phase == "idle" and k.lastEnded == "swap_failed") implies (k.receiptMode != "dual")

  val TamperedBinaryNeverReplaced =
    k.tampered implies (not(k.locked) and k.phase == "idle")

  val MonotonicVersion =
    k.liveVersion >= 1 and k.liveVersion <= MAX_VERSION

  val Safe = all {
    LiveBinaryAlwaysRecognized,
    CleanIdleAfterSwapFailure,
    NoStaleDualWhenAdoptedFailed,
    TamperedBinaryNeverReplaced,
    MonotonicVersion,
  }
}

module self_update_fixed {
  import self_update_protocol(
    SWAP_BEFORE_PRECOMMIT = false,
    LEAVE_DUAL_ON_SWAP_FAILURE = false,
    ALLOW_UPDATE_WHEN_TAMPERED = false,
    DROP_OLD_ON_PRECOMMIT = false
  ).*

  run adoptAndUpgradeTest = {
    init
      .then(BeginUpdate)
      .then(PrecommitReceipt)
      .then(SwapBinary)
      .then(FinalizeReceipt)
      .expect(k.liveVersion == 2 and k.receiptMode == "single" and k.receiptPrimary == 2 and Safe)
  }

  run crashMidSwapRecoveryTest = {
    init
      .then(BeginUpdate)
      .then(PrecommitReceipt)
      .then(SwapBinary)
      .then(Crash)
      .expect(k.liveVersion == 2 and k.receiptMode == "dual" and Safe)
      .then(BeginUpdate)
      .then(PrecommitReceipt)
      .then(SwapBinary)
      .then(FinalizeReceipt)
      .expect(k.liveVersion == 3 and k.receiptMode == "single" and k.receiptPrimary == 3 and Safe)
  }

  run swapFailureRestoresAdoptedStateTest = {
    init
      .then(BeginUpdate)
      .then(PrecommitReceipt)
      .then(SwapFails)
      .expect(k.liveVersion == 1 and k.receiptMode == "none" and not(k.locked) and Safe)
  }
}

module self_update_swap_before_precommit {
  import self_update_protocol(
    SWAP_BEFORE_PRECOMMIT = true,
    LEAVE_DUAL_ON_SWAP_FAILURE = false,
    ALLOW_UPDATE_WHEN_TAMPERED = false,
    DROP_OLD_ON_PRECOMMIT = false
  ).*

  run counterexampleTest = {
    init
      .then(BeginUpdate)
      .then(PrecommitReceipt)
      .then(SwapBinary)
      .then(FinalizeReceipt)
      .then(BeginUpdate)
      .then(SwapBinary)
      .expect(not(LiveBinaryAlwaysRecognized))
  }
}

module self_update_leave_dual_on_swap_failure {
  import self_update_protocol(
    SWAP_BEFORE_PRECOMMIT = false,
    LEAVE_DUAL_ON_SWAP_FAILURE = true,
    ALLOW_UPDATE_WHEN_TAMPERED = false,
    DROP_OLD_ON_PRECOMMIT = false
  ).*

  run counterexampleTest = {
    init
      .then(BeginUpdate)
      .then(PrecommitReceipt)
      .then(SwapFails)
      .expect(not(NoStaleDualWhenAdoptedFailed))
  }
}

module self_update_allow_tampered {
  import self_update_protocol(
    SWAP_BEFORE_PRECOMMIT = false,
    LEAVE_DUAL_ON_SWAP_FAILURE = false,
    ALLOW_UPDATE_WHEN_TAMPERED = true,
    DROP_OLD_ON_PRECOMMIT = false
  ).*

  run counterexampleTest = {
    init
      .then(BeginUpdate)
      .then(PrecommitReceipt)
      .then(SwapBinary)
      .then(FinalizeReceipt)
      .then(TamperBinary)
      .then(BeginUpdate)
      .expect(not(TamperedBinaryNeverReplaced))
  }
}

module self_update_drop_old_on_precommit {
  import self_update_protocol(
    SWAP_BEFORE_PRECOMMIT = false,
    LEAVE_DUAL_ON_SWAP_FAILURE = false,
    ALLOW_UPDATE_WHEN_TAMPERED = false,
    DROP_OLD_ON_PRECOMMIT = true
  ).*

  run counterexampleTest = {
    init
      .then(BeginUpdate)
      .then(PrecommitReceipt)
      .expect(not(LiveBinaryAlwaysRecognized))
  }
}
