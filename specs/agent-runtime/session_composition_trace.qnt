// Trace instrumentation only: each action delegates once to the reviewed model.
module session_composition_trace {
  import session_composition_protocol(FAULT="none").* from "session_composition"
  var taken: { tag:str, value:{ unused:bool } }
  action TinitOpenClean = all {initOpenClean, taken'= {tag:"initOpenClean", value:{unused:false}}}
  action TinitOpenHeld = all {initOpenHeld, taken'= {tag:"initOpenHeld", value:{unused:false}}}
  action TinitOpenMixed = all {initOpenMixed, taken'= {tag:"initOpenMixed", value:{unused:false}}}
  action TinitInterrupted = all {initInterrupted, taken'= {tag:"initInterrupted", value:{unused:false}}}
  action TinitForeignPolicy = all {initForeignPolicy, taken'= {tag:"initForeignPolicy", value:{unused:false}}}
  action TinitChosenReset = all {initChosenReset, taken'= {tag:"initChosenReset", value:{unused:false}}}
  run refine_setupOpenCleanTest = TinitOpenClean.expect(k==clean)
  run refine_setupOpenHeldTest = TinitOpenHeld.expect(k==queued(clean,false))
  run refine_setupOpenMixedTest = TinitOpenMixed.expect(k==queued(clean,true))
  run refine_setupInterruptedTest = TinitInterrupted
    .expect(k==queued(clean,false).with("terminal",false).with("unknown",true))
  run refine_setupForeignPolicyTest = TinitForeignPolicy.expect(k==clean.with("compatible",false))
  run refine_setupChosenResetTest = TinitChosenReset.expect(k==clean.with("terminal",false).with("reset",true))
}

module session_composition_prefix_trace {
  import session_composition_protocol(FAULT="none").* from "session_composition"
  var taken: {tag:str,value:{unused:bool}}
  action TinitReadyUnknown = all {initReadyUnknown,taken'={tag:"initReadyUnknown",value:{unused:false}}}
  action TinitAdmissionCommitted = all {initAdmissionCommitted,taken'={tag:"initAdmissionCommitted",value:{unused:false}}}
  action TinitStreamUnpolled = all {initStreamUnpolled,taken'={tag:"initStreamUnpolled",value:{unused:false}}}
  action TinitFinishedObserved = all {initFinishedObserved,taken'={tag:"initFinishedObserved",value:{unused:false}}}
  action TinitReadyAfterSibling = all {initReadyAfterSibling,taken'={tag:"initReadyAfterSibling",value:{unused:false}}}
  run refine_afterSiblingTest = TinitReadyAfterSibling.expect(k==readyAfterSibling)
  run refine_readyUnknownTest = TinitReadyUnknown.expect(k==readyUnknown)
  run refine_admittedTest = TinitAdmissionCommitted.expect(k==admitted)
  run refine_unpolledTest = TinitStreamUnpolled.expect(k==unpolled)
  run refine_finishedTest = TinitFinishedObserved.expect(k==finished)
}

// Run-only connection. Unlisted open/start/teardown actions remain obligations
// of the other drivers; this subset makes no whole-protocol connection claim.
module session_composition_run_trace {
  import session_composition_protocol(FAULT="none").* from "session_composition"
  var taken: {tag:str,value:{unused:bool}}
  action traceInit = all {initStreamUnpolled,taken'={tag:"initStreamUnpolled",value:{unused:false}}}
  action TPoll = all {Poll,taken'={tag:"Poll",value:{unused:false}}}
  action TFinish = all {Finish,taken'={tag:"Finish",value:{unused:false}}}
  action TSecond = all {SecondCaller,taken'={tag:"SecondCaller",value:{unused:false}}}
  action TRead = all {ReadCompletion,taken'={tag:"ReadCompletion",value:{unused:false}}}
  action TZero = all {SelectConfiguration(0),taken'={tag:"SelectZero",value:{unused:false}}}
  action TOne = all {SelectConfiguration(1),taken'={tag:"SelectOne",value:{unused:false}}}
  action TRelease = all {ReleaseOwner(true),taken'={tag:"ReleaseOwner",value:{unused:false}}}
  action TPublish = all {PublishCompletion,taken'={tag:"PublishCompletion",value:{unused:false}}}
  action TClear = all {ClearMatchingTicket,taken'={tag:"ClearMatchingTicket",value:{unused:false}}}
  action traceStep = any {TPoll,TFinish,TSecond,TRead,TZero,TOne,TRelease,TPublish,TClear}
  run refine_runTest = traceInit.then(TRead).then(TSecond).then(TOne)
    .then(TPoll).then(TRead).then(TZero).then(TSecond).then(TFinish).then(TRead)
    .then(TRelease).then(TRead).then(TPublish).then(TRead).then(TClear).then(TRead)
}

// Successful start and its public pre-admission refusals. Failure outcomes are
// separate obligations, not silently removed from the reviewed source model.
module session_composition_start_trace {
  import session_composition_protocol(FAULT="none").* from "session_composition"
  var taken: {tag:str,value:{unused:bool}}
  action traceInit = all {initReadyUnknown,taken'={tag:"initReadyUnknown",value:{unused:false}}}
  action TNone = all {BeginStart(0,"none"),taken'={tag:"BeginNone",value:{unused:false}}}
  action TDrop = all {BeginStart(0,"drop"),taken'={tag:"BeginDrop",value:{unused:false}}}
  action TSend = all {BeginStart(0,"send"),taken'={tag:"BeginSend",value:{unused:false}}}
  action TCommit = all {CommitAdmission("ack"),taken'={tag:"CommitAdmission",value:{unused:false}}}
  action TReceipt = all {DeliverReceipt,taken'={tag:"DeliverReceipt",value:{unused:false}}}
  action TClaim = all {ClaimStart(true),taken'={tag:"ClaimStart",value:{unused:false}}}
  action TConfigure = all {ConfigureSuccessor,taken'={tag:"ConfigureSuccessor",value:{unused:false}}}
  action TPublish = all {PublishStream,taken'={tag:"PublishStream",value:{unused:false}}}
  action TZero = all {SelectConfiguration(0),taken'={tag:"SelectZero",value:{unused:false}}}
  action TOne = all {SelectConfiguration(1),taken'={tag:"SelectOne",value:{unused:false}}}
  action TNoInput = all {NoInput,taken'={tag:"NoInput",value:{unused:false}}}
  action traceStep = any {TNoInput,TNone,TDrop,TSend,TCommit,TReceipt,TClaim,TConfigure,TPublish,TZero,TOne}
  run refine_startTest = traceInit.then(TNoInput).then(TNone).then(TDrop).then(TOne).then(TSend)
    .then(TZero).then(TCommit).then(TReceipt).then(TClaim).then(TConfigure).then(TPublish)
}

module session_composition_open_trace {
  import session_composition_protocol(FAULT="none").* from "session_composition"
  var taken: {tag:str,value:{unused:bool}}
  action TClean = all {initOpenClean,taken'={tag:"initOpenClean",value:{unused:false}}}
  action THeld = all {initOpenHeld,taken'={tag:"initOpenHeld",value:{unused:false}}}
  action TMixed = all {initOpenMixed,taken'={tag:"initOpenMixed",value:{unused:false}}}
  action TInterrupted = all {initInterrupted,taken'={tag:"initInterrupted",value:{unused:false}}}
  action TPolicy = all {initForeignPolicy,taken'={tag:"initForeignPolicy",value:{unused:false}}}
  action TReset = all {initChosenReset,taken'={tag:"initChosenReset",value:{unused:false}}}
  action TOpen = all {Open,taken'={tag:"Open",value:{unused:false}}}
  action TCapture = all {CaptureHeld,taken'={tag:"CaptureHeld",value:{unused:false}}}
  action TCancel = all {CommitSettleCancel(true),taken'={tag:"CommitSettleCancel",value:{unused:false}}}
  action TClaim = all {ClaimSettle,taken'={tag:"ClaimSettle",value:{unused:false}}}
  action TDrain = all {DrainSettle,taken'={tag:"DrainSettle",value:{unused:false}}}
  action TRelease = all {ReleaseSettle,taken'={tag:"ReleaseSettle",value:{unused:false}}}
  action TReturn = all {ReturnOpen,taken'={tag:"ReturnOpen",value:{unused:false}}}
  run refine_cleanTest = TClean.then(TOpen).then(TCapture).then(TReturn)
  run refine_heldTest = THeld.then(TOpen).then(TCapture).then(TReturn)
  run refine_mixedTest = TMixed.then(TOpen).then(TCapture).then(TReturn)
  run refine_policyTest = TPolicy.then(TOpen)
  run refine_resetTest = TReset.then(TOpen)
  run refine_interruptedTest = TInterrupted.then(TOpen).then(TCapture).then(TCancel)
    .then(TClaim).then(TDrain).then(TRelease).then(TReturn)
}

module session_composition_drop_trace {
  import session_composition_protocol(FAULT="none").* from "session_composition"
  var taken: {tag:str,value:{unused:bool}}
  action TInit = all {initStreamUnpolled,taken'={tag:"initStreamUnpolled",value:{unused:false}}}
  action TDrop = all {DropStream,taken'={tag:"DropStream",value:{unused:false}}}
  action TRead = all {ReadCompletion,taken'={tag:"ReadCompletion",value:{unused:false}}}
  action TRelease = all {ReleaseOwner(true),taken'={tag:"ReleaseOwner",value:{unused:false}}}
  action TPublish = all {PublishCompletion,taken'={tag:"PublishCompletion",value:{unused:false}}}
  action TClear = all {ClearMatchingTicket,taken'={tag:"ClearMatchingTicket",value:{unused:false}}}
  action TReopen = all {Reopen,taken'={tag:"Reopen",value:{unused:false}}}
  action TOpen = all {Open,taken'={tag:"Open",value:{unused:false}}}
  action TCapture = all {CaptureHeld,taken'={tag:"CaptureHeld",value:{unused:false}}}
  action TCancel = all {CommitSettleCancel(true),taken'={tag:"CommitSettleCancel",value:{unused:false}}}
  action TClaim = all {ClaimSettle,taken'={tag:"ClaimSettle",value:{unused:false}}}
  action TDrain = all {DrainSettle,taken'={tag:"DrainSettle",value:{unused:false}}}
  action TSettleRelease = all {ReleaseSettle,taken'={tag:"ReleaseSettle",value:{unused:false}}}
  action TReturn = all {ReturnOpen,taken'={tag:"ReturnOpen",value:{unused:false}}}
  action TBusy = all {BusyStart,taken'={tag:"BusyStart",value:{unused:false}}}
  action TNameRefused = all {WriteNameObserved("ok",Set(false)),taken'={tag:"NameNeedsReopen",value:{unused:false}}}
  run refine_nameNeedsReopenTest = TInit.then(TDrop).then(TRelease).then(TPublish).then(TClear).then(TNameRefused)
  run refine_dropReopenTest = TInit.then(TRead).then(TDrop).then(TRead).then(TRelease)
    .then(TRead).then(TPublish).then(TRead).then(TClear).then(TRead).then(TBusy).then(TReopen)
    .then(TOpen).then(TCapture).then(TCancel).then(TClaim).then(TDrain).then(TSettleRelease).then(TReturn)
}

module session_composition_unknown_trace {
  import session_composition_protocol(FAULT="none").* from "session_composition"
  var taken: {tag:str,value:{unused:bool}}
  action TInit00 = all {initStreamUnpolled,taken'={tag:"Init00",value:{unused:false}}}
  action TInit01 = all {initStreamUnpolled,taken'={tag:"Init01",value:{unused:false}}}
  action TInit10 = all {initStreamUnpolled,taken'={tag:"Init10",value:{unused:false}}}
  action TInit11 = all {initStreamUnpolled,taken'={tag:"Init11",value:{unused:false}}}
  action TPoll = all {Poll,taken'={tag:"Poll",value:{unused:false}}}
  action TUnknown00 = all {InternalUnknown(false,false),taken'={tag:"InternalUnknown",value:{unused:false}}}
  action TUnknown01 = all {InternalUnknown(false,true),taken'={tag:"InternalUnknown",value:{unused:false}}}
  action TUnknown10 = all {InternalUnknown(true,false),taken'={tag:"InternalUnknown",value:{unused:false}}}
  action TUnknown11 = all {InternalUnknown(true,true),taken'={tag:"InternalUnknown",value:{unused:false}}}
  action TCancel = all {CommitInternalCancel(true),taken'={tag:"CommitInternalCancel",value:{unused:false}}}
  action TSignal = all {Signal(0),taken'={tag:"Signal",value:{unused:false}}}
  action TCooperate = all {Cooperate,taken'={tag:"Cooperate",value:{unused:false}}}
  action TLate = all {LateSiblingResult,taken'={tag:"LateSiblingResult",value:{unused:false}}}
  action TWait = all {WaitSibling,taken'={tag:"WaitSibling",value:{unused:false}}}
  action TFinish = all {Finish,taken'={tag:"Finish",value:{unused:false}}}
  run refine_00Test = TInit00.then(TPoll).then(TUnknown00).then(TCancel).then(TSignal).then(TFinish)
  run refine_01Test = TInit01.then(TPoll).then(TUnknown01).then(TCancel).then(TSignal).then(TFinish)
  run refine_10Test = TInit10.then(TPoll).then(TUnknown10).then(TCancel).then(TSignal).then(TWait)
  run refine_lateTest = TInit10.then(TPoll).then(TUnknown10).then(TCancel).then(TSignal).then(TWait).then(TLate)
  run refine_11Test = TInit11.then(TPoll).then(TUnknown11).then(TCancel).then(TSignal).then(TCooperate)
}

// The two prefix fixtures already build these seeds from real kernel calls.
// Each name action exercises the same model transition used in the owner check.
module session_composition_name_trace {
  import session_composition_protocol(FAULT="none").* from "session_composition"
  var taken: {tag:str,value:{unused:bool}}
  action TReady = all {initReadyUnknown, taken'={tag:"Ready",value:{unused:false}}}
  action TRunning = all {initStreamUnpolled, taken'={tag:"Running",value:{unused:false}}}
  action TWrite = all {WriteNameObserved("ok",Set(true)), taken'={tag:"Write",value:{unused:false}}}
  action TFail = all {WriteNameObserved("storage",Set(true)), taken'={tag:"FailWrite",value:{unused:false}}}
  action TRefuse = all {WriteNameObserved("ok",Set(false)), taken'={tag:"RefuseWrite",value:{unused:false}}}
  action TMalformed = all {initReadyUnknown,taken'={tag:"Malformed",value:{unused:false}}}
  action TMetadataRefused = all {WriteNameObserved("refuse",Set(true)),taken'={tag:"MetadataRefused",value:{unused:false}}}
  run refine_nameMetadataRefusedTest = TMalformed.then(TMetadataRefused)
  run refine_nameReadyTest = TReady.then(TWrite).then(TWrite)
  run refine_nameFenceTest = TReady.then(TFail).then(TRefuse)
  run refine_nameBusyTest = TRunning.then(TRefuse)
}
