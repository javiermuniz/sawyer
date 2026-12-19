// Separate entry point keeps Quint verification JSON below its serialization limit.
// All policies share store_protocol.qnt; fixed and fault expectations are unchanged.
module sawyer_store_wrong_source {
  import store_protocol(CREATE_OVER_IMAGE=false,EARLY_CLEANUP=false,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,COMPACTION_CADENCE=true,WRONG_SOURCE=true,KEEP_RETURN_PERMIT=false,KEEP_RELOAD_PERMIT=false,KEEP_ERROR_PERMIT=false,CLEAN_PREFIX=false,REPEAT_IMPORT_CLEANUP=false,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"

  run counterexampleTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1)).then(Cleanup(false,1))
    .expect(not(SourceRemovalMatchesImport) and not(UnboundSourcesIntact) and SourceRemovalInCall)
}


module sawyer_store_retry_selected {
  import store_protocol(CREATE_OVER_IMAGE=false,EARLY_CLEANUP=false,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,COMPACTION_CADENCE=true,RETRY_SELECTED_SOURCE=true,WRONG_SOURCE=false,KEEP_RETURN_PERMIT=false,KEEP_RELOAD_PERMIT=false,KEEP_ERROR_PERMIT=false,CLEAN_PREFIX=false,REPEAT_IMPORT_CLEANUP=false,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"

  run counterexampleTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1)).then(EndImport)
    .then(Release).then(SelectSource(2)).then(Acquire(2)).then(Open).then(Cleanup(false,1))
    .expect(not(SourceRemovalMatchesImport) and not(UnboundSourcesIntact))
  run counterexampleTestFromLeftover = initSourceLeftover.then(Release)
    .then(SelectSource(2)).then(Acquire(2)).then(Open).then(Cleanup(false,1))
    .expect(not(UnboundSourcesIntact) and k.sources.get(1).payload==Set(1)
      and not(k.sources.get(2).exists) and not(k.sources.get(2).stableExists))

}


module sawyer_store_keep_return {
  import store_protocol(CREATE_OVER_IMAGE=false,EARLY_CLEANUP=false,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,WRONG_SOURCE=false,COMPACTION_CADENCE=true,KEEP_RETURN_PERMIT=true,KEEP_RELOAD_PERMIT=false,KEEP_ERROR_PERMIT=false,CLEAN_PREFIX=false,REPEAT_IMPORT_CLEANUP=false,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"

  run counterexampleTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1)).then(EndImport).then(Cleanup(false,1))
    .expect(SourceRemovalMatchesImport and not(SourceRemovalInCall))
}


module sawyer_store_keep_reload {
  import store_protocol(CREATE_OVER_IMAGE=false,EARLY_CLEANUP=false,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,WRONG_SOURCE=false,KEEP_RETURN_PERMIT=false,COMPACTION_CADENCE=true,KEEP_RELOAD_PERMIT=true,KEEP_ERROR_PERMIT=false,CLEAN_PREFIX=false,REPEAT_IMPORT_CLEANUP=false,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"

  run counterexampleTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1)).then(Reload(1)).then(Cleanup(false,1))
    .expect(SourceRemovalMatchesImport and not(SourceRemovalInCall))
}


module sawyer_store_keep_error {
  import store_protocol(CREATE_OVER_IMAGE=false,EARLY_CLEANUP=false,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,WRONG_SOURCE=false,KEEP_RETURN_PERMIT=false,KEEP_RELOAD_PERMIT=false,COMPACTION_CADENCE=true,KEEP_ERROR_PERMIT=true,CLEAN_PREFIX=false,REPEAT_IMPORT_CLEANUP=false,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"

  run counterexampleTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(0)).then(Cleanup(false,1))
    .expect(SourceRemovalMatchesImport and not(SourceRemovalInCall))
}


module sawyer_store_clean_prefix {
  import store_protocol(CREATE_OVER_IMAGE=false,EARLY_CLEANUP=false,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,WRONG_SOURCE=false,KEEP_RETURN_PERMIT=false,KEEP_RELOAD_PERMIT=false,KEEP_ERROR_PERMIT=false,COMPACTION_CADENCE=true,CLEAN_PREFIX=true,REPEAT_IMPORT_CLEANUP=false,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"

  run counterexampleTest = initPrefixSource.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1)).then(Cleanup(false,1))
    .expect(SourceRemovalMatchesImport and not(SourceRemovalInCall))
}


module sawyer_store_early_cleanup {
  import store_protocol(CREATE_OVER_IMAGE=false,COMPACTION_CADENCE=true,EARLY_CLEANUP=true,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,WRONG_SOURCE=false,KEEP_RETURN_PERMIT=false,KEEP_RELOAD_PERMIT=false,KEEP_ERROR_PERMIT=false,CLEAN_PREFIX=false,REPEAT_IMPORT_CLEANUP=false,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"

  run counterexampleTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(2)).then(Cleanup(false,1))
    .then(Crash(false)).expect(not(SourceRemovalInCall) and k.disk==ABSENT and k.stable==ABSENT
      and not(k.sources.get(1).exists) and not(k.sources.get(1).stableExists) and k.sources.get(2).payload==Set(2))
}


module sawyer_store_repeat_cleanup {
  import store_protocol(CREATE_OVER_IMAGE=false,EARLY_CLEANUP=false,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,WRONG_SOURCE=false,KEEP_RETURN_PERMIT=false,KEEP_RELOAD_PERMIT=false,KEEP_ERROR_PERMIT=false,CLEAN_PREFIX=false,COMPACTION_CADENCE=true,REPEAT_IMPORT_CLEANUP=true,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"
  run counterexampleTest = initSources.then(Acquire(1)).then(Open).then(StageImport).then(Commit(1))
    .then(Cleanup(false,0)).then(Cleanup(false,1))
    .expect(SourceRemovalMatchesImport and SourceRemovalInCall and not(ImportCleanupOnce))
}

module sawyer_store_fallback_legacy {
  import store_protocol(CREATE_OVER_IMAGE=false,EARLY_CLEANUP=false,COMPACTION_CADENCE=true,FALLBACK_LEGACY=true,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,WRONG_SOURCE=false,KEEP_RETURN_PERMIT=false,KEEP_RELOAD_PERMIT=false,KEEP_ERROR_PERMIT=false,CLEAN_PREFIX=false,REPEAT_IMPORT_CLEANUP=false,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"
  run counterexampleTest = initCorruptLaterSource.then(Acquire(1)).then(Open)
    .then(StageImport).then(Commit(1))
    .expect(not(PrefixReadCorrect) and k.disk.payload==Set(2) and k.selected==2)
}

module sawyer_store_empty_replace_failed_unlink {
  import store_protocol(CREATE_OVER_IMAGE=false,EARLY_CLEANUP=false,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,WRONG_SOURCE=false,KEEP_RETURN_PERMIT=false,KEEP_RELOAD_PERMIT=false,KEEP_ERROR_PERMIT=false,CLEAN_PREFIX=false,REPEAT_IMPORT_CLEANUP=false,COMPACTION_CADENCE=true,EMPTY_REPLACE_FAILED_UNLINK=true).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"
  run counterexampleTest = initSources.then(Acquire(1)).then(Open).then(StageImport)
    .then(Commit(1)).then(Cleanup(false,1))
    .expect(not(RetainedSourcesUnchanged) and not(SourcePresenceMatchesPayload)
      and SourceRemovalMatchesImport and SourceRemovalInCall
      and k.sources.get(1).exists and k.sources.get(1).stableExists
      and k.sources.get(1).payload==Set() and k.sources.get(1).stablePayload==Set()
      and k.sources.get(2)==inputFile(Set(2),true))
}

module sawyer_store_create_over_image {
  import store_protocol(COMPACTION_CADENCE=true,CREATE_OVER_IMAGE=true,EARLY_CLEANUP=false,FALLBACK_LEGACY=false,CONTINUE_FAILED=false,ERASE_DIRTY=false,VOLATILE_CLEANUP=false,DOUBLE_LEASE=false,SKIP_IMPORT_CHECK=false,DROP_TOMBSTONE=false,ACK_BEFORE_DURABLE=false,EMPTY_DELETE_DIRTY=false,WRITE_OVER_LEGACY=false,ERASE_ABSENT=false,ACK_BROKEN_EARLY=false,OLD_SLOT_WRITES=false,RELOAD_UNSYNCED=false,REJECT_TORN=false,SKIP_DAMAGED=false,APPEND_ACK_EARLY=false,STALE_SNAPSHOT=false,APPEND_ERASE=false,UNBOUNDED_TAIL=false,PRESERVE_AS_ERASE=false,RETRY_SOURCE_CLEANUP=false,ALLOW_ERASE=false,RETRY_SELECTED_SOURCE=false,WRONG_SOURCE=false,KEEP_RETURN_PERMIT=false,KEEP_RELOAD_PERMIT=false,KEEP_ERROR_PERMIT=false,CLEAN_PREFIX=false,REPEAT_IMPORT_CLEANUP=false,EMPTY_REPLACE_FAILED_UNLINK=false).* from "../../../shared/agent-runtime/specs/kernel/store_protocol"
  run counterexampleTest = initLiveDirty.then(Acquire(1)).then(Open).then(StageCreate).then(Commit(1))
    .expect(not(NoCreateOverExistingImage))
  run corruptCounterexampleTest = initCorrupt.then(Acquire(1)).then(Open).then(StageCreate).then(Commit(1))
    .expect(not(NoCreateOverExistingImage))
  run lostReplyCounterexampleTest = initLiveDirty.then(Acquire(1)).then(Open).then(StageCreate).then(Commit(2))
    .expect(not(NoCreateOverExistingImage))
  run deletedCounterexampleTest = initDeletedDirty.then(Acquire(1)).then(Open).then(StageCreate).then(Commit(1))
    .expect(not(NoCreateOverExistingImage))
}
