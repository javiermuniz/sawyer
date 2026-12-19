// Separate entry point keeps Quint verification JSON below its serialization limit.
// All policies share store_protocol.qnt; fixed and fault expectations are unchanged.
module sawyer_store_fixed {
  import store_protocol(COMPACTION_CADENCE=true,CREATE_OVER_IMAGE=false,EARLY_CLEANUP=false,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,WRONG_SOURCE=false,KEEP_RETURN_PERMIT=false,KEEP_RELOAD_PERMIT=false,KEEP_ERROR_PERMIT=false,CLEAN_PREFIX=false,REPEAT_IMPORT_CLEANUP=false,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"

  // The block-form fixture keeps the projected header equal across the clear.
  action StageEligiblePreserve = stagePreserveWith("append")
  // Enable exactly one action at each step. Reload is available only after a fence or acknowledgment.
  action preserveTrace(frameShape:str):bool = {
    nondet actor=Set(1).oneOf()
    nondet shape=Set(frameShape).oneOf()
    nondet outcome=Set(if(k.kind!="" or k.mode=="fenced" or k.memory.revision==5) 1 else -1).oneOf()
    any {Acquire(actor), Open, StageEligiblePreserve, WriteAppend(shape), FlushAppend(outcome), AcknowledgeAppend, Reload(outcome)}
  }
  action preserveGoodStep = preserveTrace("good")
  action preserveTornStep = preserveTrace("short")
  run preserveAppendRecoveredTest = initTailLarge.then(Acquire(1)).then(Open)
    .then(StageEligiblePreserve).then(WriteAppend("good")).then(FlushAppend(1)).then(AcknowledgeAppend).then(Reload(1))
    .expect(Safe and k.memory==FOURTH.with("revision",5).with("active",Set()) and k.physical.visible.frames.length()==4)
  run preserveAppendTornTest = initTailLarge.then(Acquire(1)).then(Open)
    .then(StageEligiblePreserve).then(WriteAppend("short")).expect(k.mode=="fenced").then(Reload(1))
    .expect(Safe and k.memory==FOURTH and k.physical.visible.frames.length()==3)

  run cadenceLargeAppendTest = initTailLarge.then(Acquire(1)).then(Open).then(StageAppend(0))
    .expect(Safe and k.physical.method=="append")
  run cadenceCompactionTest = initLiveDirty.then(Acquire(1)).then(Open).then(StageCompact)
    .expect(k.physical.method=="replace").then(Commit(1)).then(StageAppend(0))
    .expect(Safe and k.physical.method=="append")

  // Reachable permit-live start. Only cleanup and return history are removed
  // from the already pinned leftover seed; no shared transition changes.
  pure val IMPORT_READY_STATE = LEFTOVER_STATE.with("call",LEFTOVER_CALL)
  pure val IMPORT_READY_GHOST = LEFTOVER_GHOST.with("cleanup",[]).with("sourceCleanupCalls",[])
  action initImportReady = all {k'=IMPORT_READY_STATE,g'=IMPORT_READY_GHOST}
  run sourceImportReadySeedReachableTest = initSources.then(Acquire(1)).then(Open)
    .then(StageImport).then(Commit(1))
    .expect(k==IMPORT_READY_STATE and g==IMPORT_READY_GHOST and Safe)

  run sourceCompleteImportTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1))
    .then(Cleanup(false,1)).then(EndImport).expect(Safe and not(k.sources.get(1).exists) and k.sources.get(2).payload==Set(2))
  run sourcePrefixImportTest = initPrefixSource.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1))
    .then(EndImport).expect(Safe and k.disk.payload==Set(1) and k.sources.get(1).payload==Set(1,99) and g.sourceCleanupCalls.length()==0)
  run sourcePrefixCleanupRefusedTest = initPrefixSource.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1)).then(Cleanup(false,1)).fail()
  run sourceLaterSelectionTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1))
    .then(EndImport).then(Release).then(SelectSource(2)).then(Acquire(2)).then(Open)
    .expect(Safe and k.mode=="live" and k.sources.get(1).payload==Set(1) and k.sources.get(2).payload==Set(2) and not(k.call.eligible))
  run sourceLaterCleanupRefusedTest = initImageLaterSource.then(Acquire(1)).then(Open).then(Cleanup(false,1)).fail()
  run sourceStableLeftoverTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1))
    .then(Cleanup(false,0)).then(EndImport).expect(Safe and k.sources.get(1).payload==Set(1) and k.sources.get(1).stablePayload==Set(1))
    .then(StageWrite).then(Commit(1)).then(StagePreserve).then(Commit(1)).then(Release)
    .then(SelectSource(2)).then(Acquire(2)).then(Open).then(Crash(false)).then(Acquire(1)).then(Open).then(Reload(1))
    .expect(Safe and g.sourceCleanupCalls.length()==1 and k.sources.get(1).payload==Set(1) and k.sources.get(1).stablePayload==Set(1) and k.sources.get(2).payload==Set(2))
  run sourceCrashAfterInstallTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1))
    .then(Crash(false)).then(SelectSource(2)).then(Acquire(2)).then(Open)
    .expect(Safe and k.mode=="live" and not(k.call.eligible) and k.sources.get(1).payload==Set(1) and k.sources.get(2).payload==Set(2))
  run sourceLostAnswerRetainedTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(2)).then(Reload(1))
    .expect(Safe and k.mode=="live" and not(k.call.eligible) and k.sources.get(1).payload==Set(1))
  run sourceFailedInstallTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(0))
    .expect(Safe and k.mode=="fenced" and not(k.call.eligible) and k.sources.get(1).payload==Set(1))
  run sourceSingleAttemptTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1))
    .then(Cleanup(false,0)).then(Cleanup(false,1)).fail()
  run sourceNoEraseTest = initImageLaterSource.then(Acquire(1)).then(Open).then(StageErase(false)).fail()
  run sourceNoDeleteTest = initImageLaterSource.then(Acquire(1)).then(Open).then(StageErase(true)).fail()
  run sourceNoBrokenDeleteTest = initInvalidLegacy.then(Acquire(1)).then(Open).then(StageBrokenDelete).fail()
  run sourceLeftoverSeedReachableTest = initSources.then(Acquire(1)).then(Open)
    .then(StageImport).then(Commit(1)).then(Cleanup(false,0)).then(EndImport)
    .expect(k==LEFTOVER_STATE and g==LEFTOVER_GHOST and Safe)
  run sourceCorruptWinsTest = initCorrupt.then(Acquire(1)).then(Open)
    .expect(Safe and k.mode=="corrupt" and k.sources.get(1).payload==Set(1))
  run sourceCorruptLaterWinsTest = initCorruptLaterSource.then(Acquire(1)).then(Open)
    .expect(Safe and k.mode=="corrupt" and k.selected==2 and k.sources.get(2).payload==Set(2))
    .then(StageImport).fail()
  run sourceUncertainSeedReachableTest = initSources.then(Acquire(1)).then(Open)
    .then(StageImport).then(Commit(1)).then(Cleanup(false,2)).then(EndImport)
    .expect(k==UNCERTAIN_STATE and g==LEFTOVER_GHOST and Safe)
  run sourceUncertainRestoredTest = initUncertainSource
    .then(Crash(false)).then(Acquire(2)).then(Open)
    .expect(Safe and k.mode=="live" and k.memory==LIVE and k.sources.get(1).payload==Set(1) and k.sources.get(1).stablePayload==Set(1)
      and k.sources.get(2).payload==Set(2) and g.imports.length()==1
      and g.sourceCleanupCalls.length()==1 and not(k.call.eligible))
  run sourceIndependentOldImageRestoredTest = initUncertainSource
    .then(StageWrite).then(Commit(2)).then(Crash(false)).then(Acquire(2)).then(Open)
    .expect(Safe and k.mode=="live" and k.memory==LIVE and k.sources.get(1).payload==Set(1) and k.sources.get(1).stablePayload==Set(1)
      and k.sources.get(2).payload==Set(2) and g.imports.length()==1
      and g.sourceCleanupCalls.length()==1 and not(k.call.eligible))
  run sourceIndependentNewImageRestoredTest = initUncertainSource
    .then(StageWrite).then(Commit(2)).then(Crash(true)).then(Acquire(2)).then(Open)
    .expect(Safe and k.mode=="live" and k.memory==SECOND and k.sources.get(1).payload==Set(1) and k.sources.get(1).stablePayload==Set(1)
      and k.sources.get(2).payload==Set(2) and g.imports.length()==1
      and g.sourceCleanupCalls.length()==1 and not(k.call.eligible))
  run sourceUncertainRemovedTest = initUncertainSource
    .then(CrashKeepSourceRemoval(false)).then(Acquire(2)).then(Open)
    .expect(Safe and k.mode=="live" and k.memory==LIVE and not(k.sources.get(1).exists) and not(k.sources.get(1).stableExists)
      and k.sources.get(2).payload==Set(2) and g.imports.length()==1
      and g.sourceCleanupCalls.length()==1 and not(k.call.eligible))
  run sourceIndependentOldImageRemovedTest = initUncertainSource
    .then(StageWrite).then(Commit(2)).then(CrashKeepSourceRemoval(false)).then(Acquire(2)).then(Open)
    .expect(Safe and k.mode=="live" and k.memory==LIVE and not(k.sources.get(1).exists) and not(k.sources.get(1).stableExists)
      and k.sources.get(2).payload==Set(2) and g.imports.length()==1
      and g.sourceCleanupCalls.length()==1 and not(k.call.eligible))
  run sourceIndependentNewImageRemovedTest = initUncertainSource
    .then(StageWrite).then(Commit(2)).then(CrashKeepSourceRemoval(true)).then(Acquire(2)).then(Open)
    .expect(Safe and k.mode=="live" and k.memory==SECOND and not(k.sources.get(1).exists) and not(k.sources.get(1).stableExists)
      and k.sources.get(2).payload==Set(2) and g.imports.length()==1
      and g.sourceCleanupCalls.length()==1 and not(k.call.eligible))

}
