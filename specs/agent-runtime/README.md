# Sawyer-owned runtime policies

From the Sawyer repository root, run the complete gate with the runtime revision from `Cargo.lock`:

```sh
SAWYER_RUNTIME_DIR=/path/to/sawyer-runtime bash specs/agent-runtime/check.sh all
```

The gate stages the specifications in a temporary directory so Quint can resolve relative runtime imports. Rust tests use the original workspace.
Without the environment variable, the gate expects `../shared/agent-runtime`.
The `standalone` target typechecks every `.qnt` file and checks the steering and repository models.
The repository prototype remains a design candidate, not a production guarantee.
For `initImportReady`, Apalache checks `Safe` after it combines the successors at each step. The depth remains six.

Branch-binding traces are in agent/src/runtime_binding_trace.rs. Import
traces in agent/tests/quint_session_store.rs use the production profile and
real import scope. Archive edit/store traces use the shared models with typed
fixtures. Those assistant fixtures currently make Text and ToolCall blocks;
an added block kind must deliberately extend their typed conversion. No
fixture reads the expected model state to construct the production input.
`cadenceLargeAppendTest` checks that ordinary Sawyer commits still append past the default byte threshold.
`cadenceCompactionTest` checks that a successful compaction installs a snapshot and the next ordinary commit appends.
The Rust trace passes a certified position for both actions. The manual path advances the durable cut without a `ContextResult` event.
Native tests also check that an accepted automatic result installs a snapshot.

Two deterministic traces pass a certified position to `StageEligiblePreserve`. Both start with three committed frames and an unchanged header.
After a complete append and reload, the fourth frame retains the archive and the active history is empty.
After a torn append and reload, the file has its original three frames and active history.
`StagePreserve` still covers replacement. The native text-preview fixture checks replacement when the header changes.

The store model tracks imported content, not its backing file. On native reopen, Sawyer reads the validated prefix from a pinned range.
`native_profile_import_preserve_reopen_and_invalid_commit_leave_equal_bytes` checks that a preserving clear retains those bytes after source removal.
`platform_open_rejects_changed_pinned_legacy_with_equal_seed_facts` checks that valid JSONL with an unchanged seed cannot hide damage to the range.

The archive store uses runtime store_fixed, equal to the former chat
configuration at extraction, without a dependency on chat's entry file.

Print, JSON, ACP, interactive mode and subagents use the shared controller.
The sections on earlier candidates below describe their state at review time.

U3b Create specification candidate: the shared model adds explicit Create
and refusal actions, including refusal in InvalidImage and Fenced modes.
The Sawyer check adds Absent/Deleted starts and the CREATE_OVER_IMAGE negative
row at its existing 20,000 x40 budget/seed. Deleted is a conservative input,
not a new Sawyer deletion operation. Real service/driver mapping and its full
gate remain owed after spec review; no production service changed here.

U3b preview mapping (Reviews139/140): every fixture user in the Sawyer
import/store corpus is block-form, so all Sawyer store traces run with
Preview::Empty and preview_message: None in every state. The numeric payload
projection is unchanged; the real production Profile and import converter
still run. The fixture must keep list metadata unchanged for StageAppend.
The guard's text-form positive control must change metadata. Preview::Text,
Some seed ordinals and their changes are covered separately by the session
preview properties, seeded goldens and native first-user, preserve-then-user,
wrong/missing-ordinal and required-preview fixtures. No trace step substitutes
expected preview state from the model.

U5.3 session composition model:
`session_composition.qnt` governs admission, the captured held-input set,
execution reservation, durable cancellation, release and status publication.
The V8 check protocol is recorded in the local
`composition-model/V8_DECLARATION.json`. The Rust action drivers live
under `sawyer/crates/agent/src/composition`.
The integration fixtures build and check the initial images.

Environment assumption: `InternalUnknown` requires `pending == Set()`.
The new successor clears the old tool list (`Checkpoint::start_successor`),
and new tool records come from an assistant result (`Checkpoint::model_result`).
The new prompt is a Steer. Send releases captured Steer and FollowUp inputs
in their original order before the prompt. Drop removes the captured set.
Poll consumes the released inputs before a new tool result can be unknown.
The fixed `mixedReleaseTest` checks the observed order. The real fixture
`held_send_claims_without_application_and_then_sends_in_order` asserts zero
provider calls and an empty tool list before polling. The retained
`unknown-before-poll-red` probe shows that V6 allowed the unrealizable order.
This is an environment assumption, not a composition decision or a new fault.
`sibling` represents a durable unsettled tool record, including after a crash,
not just a live future. Completing that record and advancing the checkpoint are
one owner transaction. V8's Cooperate and LateSiblingResult therefore reach a
terminal cancelled checkpoint together when the active Cancel is committed;
without Cancel they keep the running stage. The real unknown-result driver
observes that committed boundary and does not manufacture an intermediate image.

`bash specs/agent-runtime/check.sh composition` from the repository root selects
the permanent owner protocol. `check-composition.py --list` lists its 119 Quint
commands. The U5.4a name extension retains the fixed and seed setup
runs, one exhaustive TLC run, eleven bounded queries and simulations, and 31
fault witnesses with targeted controls. Every query keeps a 900-second ceiling.
Only the reviewed SIGNAL_WRONG_TICKET random miss is permitted, and only with
its constructive and targeted exhaustive negative evidence; it is printed as a
miss, never relabeled as a passing simulation. The owner verdict tests pin this
exception and reject other misses, missing proof verdicts and solver crashes.
The exception comes from the control hit at sample 19,891 of 20,000 in V6 and
its miss in V7 and V8 with the same batch seed (Reviews 379 and 388). A missing
targeted proof or a changed predicate fails before any command runs. The exhaustive composition check reached depth 49 on Linux. TLC found 54,164,218 distinct states in 591 seconds and left none queued.
Both `all` and `composition` run this check. The plan map
also names it for future hosted runs. Hosted Quint remains paused.

The Ready-only WriteName operation shares the admission gate with BeginStart.
Its observation checks whether a transaction was attempted, what changed in
the protocol state, and whether a store failure fenced the gate. The retained
model state holds the three verdicts. Fixed runs check the actual attempt in
each of three ready and three refused cases. The three added faults bypass
Ready, leave a failed write ready, or mutate state on a metadata refusal.
The content of SessionInfo is checked against the actual Sawyer archive.

The interactive queue-only start is checked with
`bash specs/agent-runtime/check.sh interactive_queue`. Its model covers a
second caller, an empty queue and a reopen before polling the returned stream.
The Rust trace tests use a leased native session. They compare its owner bit,
saved and pending follow-ups, captured held set and successful starts after
every action. The ordinary composition protocol covers the shared claim and
release implementation. The control tests separately exercise the ordering of
two steers and two follow-ups after a Stop against the provider requests.

In `child_delivery.qnt`, `OnlyTerminalReadsConsume` requires a child to be terminal before a paired inline read can consume its notification. A status poll followed by a crash leaves its eventual completion available at reopen. Repeated terminal reads suppress the same notification. The `consume_poll` counterexample reaches the former failure immediately after registration. The subagent fixture `child_status_poll_keeps_delivery_and_reopen_consumes_only_a_terminal_read` exercises both orders through a real tool call, smart grouping and two opens of the persisted parent.

Run `bash specs/agent-runtime/check.sh manual_compaction` from the repository root to check publication of a manual summary. Two callers can each capture an image and wait for a provider. A successful edit, admission, run, or competing summary publishes a fresh image. A failed commit can fence the existing image. Publication requires the same image and a ready composition. The model explores three image changes, including a run that finishes while a summary is outstanding. Removing either check has a fixed counterexample. The Rust test `manual_summary_cannot_replace_a_checkpoint_changed_during_its_request` schedules a clear or an admission inside the real summary callback and checks the resulting history, context and pending input. The provider callback clears history or admits a follow-up on a clone of the same composition while the summary request is outstanding. Both paths return through the production `compact_idle` commit check.


## ACP coverage

Run the focused gate from the repository root:

```sh
SAWYER_RUNTIME_DIR=/path/to/sawyer-runtime bash specs/agent-runtime/check.sh acp_boundaries
```

Use the runtime revision from `Cargo.lock`. The default path is `../shared/agent-runtime`. The gate requires Quint, Java, Cargo, and Python 3. The admission and worker drivers also require Unix.

| Model | Bounds and properties | Connected observations |
|---|---|---|
| [`acp_callbacks.qnt`](acp_callbacks.qnt) | Two workers, three waits, and one unrelated ID. A reply resolves its original live wait at most once. Cancellation, closure, and abandonment prevent later acceptance. Reopening cannot transfer an old reply. | [`callback_trace.rs`](../../crates/cli/src/modes/acp/callback_trace.rs) reads emitted frames, callback membership, session state, and native future outcomes after every action. It runs the same traces against tool permissions, question forms, and the permissions of code mode script calls. |
| [`acp_admission.qnt`](acp_admission.qnt) | Sequential requests, one source, and one fork. Logout blocks admission. A mixed trust list or read-only policy prevents stdio startup. Fork preserves the source. | [`quint_acp_admission.rs`](../../crates/cli/tests/quint_acp_admission.rs) checks real stdio replies, live sessions, stored sessions, and MCP process starts. It checks for late starts after shutdown. |
| [`acp_workers.qnt`](acp_workers.qnt) | Two worker slots and four typed request IDs. A reply consumes one matching obligation. Exit resolves all remaining requests and close waiters. Retired worker frames cannot reach a successor. | [`workers_trace.rs`](../../crates/cli/src/modes/acp/workers_trace.rs) checks router output, pending IDs, and normal or failed process exit. |
| [`acp_runs.qnt`](acp_runs.qnt) | Two successive runs reuse numeric request ID `7`. A standard prompt with string ID `"7"` joins an active run. Both responses wait for the final verdict. | [`quint_acp_runs.rs`](../../crates/cli/tests/quint_acp_runs.rs) checks emitted tokens, rejected steers, success, cancellation, and failure through real stdio. |
| [`acp_history.qnt`](acp_history.qnt) | A fork captures one source version. A pending input and a later follow-up have different dispositions. Load replays before its response. Resume does not replay. | [`quint_acp_history.rs`](../../crates/cli/tests/quint_acp_history.rs) checks canonical fork operations, file bytes, wire output, and ordered provider requests. |
| [`acp_settings.qnt`](acp_settings.qnt) | Two sessions have independent settings. Thinking changes require an idle session. A mode change affects future runs, not a provider request in the current run. | [`quint_acp_settings.rs`](../../crates/cli/tests/quint_acp_settings.rs) checks replies, mode updates, persisted settings, and the tools on both provider requests. |

Each negative model must produce a deterministic witness and a TLC invariant violation. A timeout or tool failure does not count as a witness.

The callback model treats tickets as fresh. The worker uses a UUID for each registration. A provider call ID or client prompt ID is not a ticket. Registration and publication are separate actions, so cancellation can occur between them. The driver uses the production router and worker methods in memory. It does not model pipe scheduling, UUID collisions, or process crashes. The admission driver does not require a provider request. It checks persisted identities again after reauthentication because logout blocks listing.

The gate runs 32 Rust traces with `quint-connect`. Ordinary workspace tests do not run these ignored tests.
The six models check safety within their stated bounds. They do not establish progress for a stalled peer or a full pipe.
Request correlation assumes distinct outstanding client IDs. Clients may reuse an ID after its response.
The run model treats native release as one action. `acp_end` separately checks the terminal drain, and `session_composition` checks failed release.
The fork model does not inject disk failures. `sawyer_store` and the real write-failure fixture cover that boundary.
Tool permissions, forms, and the permissions of code mode script calls share the callback model. The editor fixture checks the chat fallback.
Use process tests for sandboxing, credential filtering, and MCP startup. Use editor acceptance tests for rendering and interaction.

## ACP runtime controls

This model checks the native controls below the ACP worker, not the public method list.
It includes ordinary `steer` to distinguish its recovery behavior from `steer_current`.
ACP exposes only `steer_current`. See the [host migration matrix](../../docs/ACP.md#rpc-migration-matrix).

The ACP control model checks both outcomes of a failed admission. The old handle
is fenced, so a second command makes no store attempt. Reopening exposes a
follow-up exactly once if its write reached disk. The Rust fixture
`failed_acp_follow_up_fences_the_next_command_and_reopens_without_replay`
counts store attempts for live and idle ACP controls, drops the old handles and
reads the held inputs from the persisted checkpoint. The model has separate
counterexamples for a write through the fence and automatic replay on reopen.

In `acp_controls.qnt`, `Safe` requires `MatchingTicket`, `ReceiptBeforeAck`, `Routed`, `CancelSignal`, `FailedAdmissionFenced`, `BoundStaysOnRun` and `EndedIsQuiet`. Successful commands acknowledge the receipt on the matching run. After an ambiguous save, the old handle is fenced, and the next open keeps exactly the persisted inputs without replay.

The command `steer_current` is a steer for the run in work only. `BoundStaysOnRun` keeps its record on the run that admitted it, and only while that run is in work. `EndedIsQuiet` covers its refusal after the terminal commit, after a cancel request (the lane phase `cancelling`), and when idle: no record, no acknowledgement, no store attempt and no fence, so the next command still reaches the store. The `bound_write` counterexample writes the refused steer as a late steer of the next run. A reopen does not hold a saved `steer_current`: settlement cancels the run in work, which closes it. The traces `quint_sawyer_acp_current_*` replay the accepted steer and each refusal on the real composition. The unit tests `current_steer_after_a_cancel_request_is_refused_with_no_write_and_no_fence` and `reopen_closes_a_pending_current_steer_and_keeps_the_ordinary_one` cover the cancel request and the reopen. `steering.qnt` follows the accepted steer to Stop or application.

In `child_delivery.qnt`, `Safe` also checks lane ownership, unique delivery, preservation of pending input, permission to wake, and application at most once.

The child-delivery owner also checks `child_resume.qnt`. Its `Safe` invariant requires one manager reservation at a time, an available file lease for a decisive parent scan, and a report only for a finished original invocation. A process crash releases the lease and loses its local reservation. The stored end of the original invocation survives subsequent resumes. The model covers a failed open and two callers competing to resume one child. The real manager fixture `opaque_canonical_parent_survives_child_reopen_and_stored_resume` blocks one resume at the provider, checks a competing resume and repository open, then checks the first caller’s result and stored history. Parent recovery of a killed original and a busy child is covered separately by the real store and process fixtures.

The ACP owner also checks `acp_end_protocol` for final-drain ordering. A line may arrive before or after the published AgentEnd. Its
invariant requires the reader to leave the line queued through the final drain,
and accounts for each submitted line as queued or handled. Enabling a read in
that interval gives a counterexample. The real ACP select loop is exercised by
`platform_command_after_agent_end_waits_for_prompt_release`.

## Background commands

[`background_jobs.qnt`](background_jobs.qnt) models one session job and a waiter. `detach` changes the wait, not the process. `release` models an interrupted wait. A completed wait and a notification compete for one result. `stop` prevents a later notice from waking the session. `retire` ends local supervision. It does not prove that an operating system stopped a process after a crash.

The `standalone` gate runs the example traces and checks `Safe` with TLC. The model abstracts output, authorization, limits, and the process tree. The Rust tests in `crates/tools/src/jobs/tests.rs` exercise native handoff and cancellation. `crates/agent/src/composition/control_tests.rs` checks duplicate events, branch changes, and recovery. The terminal and ACP fixtures check a real session with a local provider.

A shell job uses its own registration and observation principal. Only the terminal installs a live continuation capability for jobs. As with a child, the runtime admits the observation and consumes the registration together. Reopening a session never restores permission to wake it.

## Code mode calls

Run the focused gate from the repository root:

```sh
SAWYER_RUNTIME_DIR=/path/to/sawyer-runtime bash specs/agent-runtime/check.sh code_mode_calls
```

A code mode script calls tools. Each call is a nested call of one `exec` call: the runtime sends it through the authorization of the run, a committed grant, dispatch, and a committed receipt.

[`code_mode_calls.qnt`](code_mode_calls.qnt) does not describe the rules of a nested call. It imports the sawyer-runtime model `specs/kernel/nested.qnt`, and that model imports the model of the round. The grant before each start, the order of the calls, the barriers of cancel and steer, the limit of the runtime, the abort request at the end of a tool, and recovery have one definition, in the runtime. The search of this model covers the script, the adapter, and the kernel rules together.

The model adds the parts of Sawyer:

- The script. It makes calls, runs code, waits, and ends. It ends with a return, an exception, the time limit, the call limit, or a cancellation.
- The clock of the script. It stops only while the script only waits for a decision: the script runs no code, and no tool of the script runs.
- `exec`. It gives the runtime only a call of the script API, and no call after the abort signal of the run.
- The places of `exec`. Only a limited number of calls of one script run at the same time (`parallelCalls` in the settings). A call above that number waits for a place in `exec`, and the runtime does not have it. A script can stop during that wait. Then the call does not go to the runtime: `exec` reads the abort signal and the clock again after the wait.
- The failure report of `exec`. A script that fails can have effects already, so the result of `exec` lists the calls of the script for the model. `exec` keeps no record of the calls. After the script stops, it asks the runtime for the list (`NestedCalls::close` of sawyer-runtime, `CloseAnswer` in the runtime model). The runtime ends each call of the script, and then it gives the list. The result of `exec` comes after that answer.
- The policy of the run. `code_mode_calls_native` is print mode and interactive mode: the policy decides at once. `code_mode_calls` is ACP mode: the adapter sends a question to the client, and the policy holds its answer to the runtime. The runtime gets no answer during that time, so the call stays in its authorization (`authorizing`). The runtime has one more answer, with which a host tells it that a call waits for a person (`waiting`). No policy of Sawyer gives that answer.
- The ACP adapter at a cancel request or a disconnect. It takes no answer of the client, it denies each question that waits, it denies each new question, and then it sends the abort.
- The kind of the tool of each call. `read` is a read-only tool of Sawyer. `write` is `write` or `edit`: an exclusive tool. `exec` does not tell the runtime the mode of a call. The runtime reads it from the tool, and it starts an exclusive nested call only when that call can run alone. `remote` is a tool of a configured MCP server.
- The effect of a `write`, and its end. The tool has an effect after it opens its file. An error after that open is an unknown result. Each other error is a known result. The tool does not read its abort signal, so an abort request does not end it.
- The stop of a run at an unknown result. Sawyer stops a run when a call of the model has an unknown result: the reader of the events sends the cancel request of the runtime and the abort signal (`stop_unknown` in `crates/agent/src/composition/run.rs`). A call of a script with an unknown result gives its `exec` call an unknown result at the end of that call, so the stop comes after that end.

Each of the two calls of the model is an `exec` call or a direct tool call. Thus the model has two scripts at the same time, and a script beside a direct tool call. A second prompt during a script is the steer of the round.

`Safe` requires the invariants of the runtime model and these properties. Each one reads a history list or the state of the runtime, not a flag that one action sets:

| Invariant | Meaning | Old rule (fault module) |
| --- | --- | --- |
| `PolicyDecides` | Each tool of a script starts with an Allow decision of the policy of the run. In ACP mode, that decision is an answer of the client. | `code_mode_calls_skip` |
| `NoQuestionAfterCancel` | After a cancel request, the client gets no question. | `code_mode_calls_no_auto_deny` |
| `NoAllowAfterCancel` | After a cancel request, no answer of the client or the adapter is an Allow. | `code_mode_calls_late_allow` |
| `NoWaitingAnswer` | No policy of Sawyer gives the runtime a waiting answer. It reads each answer that the runtime accepted. Thus the status `waiting` of the runtime model is a path that Sawyer does not use. | `code_mode_calls_waiting_answer` |
| `NoWaitAtSignal` | The abort signal of the adapter finds no question that waits for the client. The stop at an unknown result is not a step of the adapter: its cancel request ends a call that waits. | `code_mode_calls_leak` |
| `ScriptApiOnly` | The runtime gets only a call of the script API. | `code_mode_calls_api` |
| `NoCallAfterSignal` | The runtime gets no call after the abort signal. | `code_mode_calls_late_call` |
| `CallLimit` | A script makes a limited number of calls. | The runtime fault `nested_no_nest_limit` |
| `WaitIsNotCounted` | The time limit ends a script only after that much time outside a wait for a decision. | `code_mode_calls_count_wait` |
| `RunTimeIsCounted` | The clock counts all the time in which the script does not only wait. A tool of the script that runs beside a waiting call uses the time. | `code_mode_calls_stop_beside_tool` |
| `NoCallAfterTimeLimit` | A script at its time limit makes no call. | `code_mode_calls_over_time` |
| `NoSuccessAtTimeLimit` | A script at its time limit cannot succeed. During the MCP wait, the last tick replaces the saved outcome with a timeout before close. | `code_mode_calls_late_success` |
| `WaitHasQuestion` | Progress, as enabledness. Each answer that the policy holds has a question that the client can answer. | `code_mode_calls_lost_question` |
| `EndedScriptCloses` | After the script ends, the parent can scan, wait for an MCP receipt, or close. Approval alone cannot delay close. | The runtime fault `nested_close_waits` |
| `NoRemoteAbortAtScriptEnd` | Only the time limit and cancellation can abort an MCP call that could already have entered its tool. | `immediate_close`, `calls_immediate_close`, `early_scan` |
| `NoEffectStartsAfterScriptEnd` | No tool can enter on a dispatch after the seal. | `late_entry` |
| `LimitEndsWait` | The time limit or cancellation enables close during the wait. | `ignore_limit` |
| `QueueMoves` | Progress, as enabledness. A script that runs, with a call that waits for a place and no call in a place, can send that call. | `code_mode_calls_queue_leak` |
| `NoQueueWithPlaces` | A model with one place for each call of the call limit has no call that waits for a place. Thus the queue adds no state to the modules with 2 places: `code_mode_calls`, the display modules, and the trace modules. The TLC search of each of these modules proves it. | The modules with 1 place do not have the rule: the fixed runs `Queued` have a call that waits. |
| `ReportIsKernelList` | The failure report of a script agrees with the list of the runtime: the records while the run is live, and the list in the result message after it. The rule is `isResultList` of the runtime model, so the two models have one definition. Thus a `write` that waited for its turn at the end of the script has the end of a call that did not start. | `code_mode_calls_report_at_stop`, `code_mode_calls_waiting_as_failed` |
| `ResultComes` | Progress, as enabledness. A script that ended, with no call that runs, can get its report or give its result. | `code_mode_calls_report_from_message` |
| `WriteRunsAlone` | The tool of a `write` call runs alone: no other nested call runs. `ExclusiveAlone` of the runtime model has the calls of the model that run beside it. | `code_mode_calls_write_parallel` |
| `ErrorAfterEffectIsUnknown` | An error of a `write` after its effect is an unknown result. The run stops, and the user checks the file. | `code_mode_calls_error_is_known` |
| `ErrorBeforeEffectIsKnown` | Progress. An error of a `write` before its effect is a known result, and each result is known. Thus a wrong path does not stop the run. | `code_mode_calls_early_unknown` |
| `EffectIsOfACall` | Each effect is the effect of a nested call. `exec` makes no effect by itself: the runtime cannot see such an effect. | `code_mode_calls_own_effect` |
| `ScriptIsParallel` | An `exec` call that runs has a parallel grant. Thus two scripts run at the same time. | `code_mode_calls_exclusive_script` |
| `AbortEndsCall` | Progress, as enabledness. A tool with an abort request can end, with no input. The tool of a `write` call that runs is the exception: it ends with its own steps. A `write` call with no first poll of the tool adapter can have that poll, and the call ends at it. Thus the answer of a close does not wait for the time limit of a tool. | `code_mode_calls_abort_ignored` |
| `AbortAtStartHasNoEffect` | A `write` call with an abort at the first poll of the tool adapter has no effect: the adapter reads the abort signal one time before it starts a tool, and it does not start that tool. The call ends with a known error. Thus a `write` that the runtime starts after an unknown result changes no file, if the stop of the run comes before that poll. | `code_mode_calls_start_after_abort` |

`NoCallAfterSignal` and `NoCallAfterTimeLimit` also cover a call that waited for a place: the faults `code_mode_calls_queue_after_signal` and `code_mode_calls_queue_over_time` send such a call after the stop.

Each cause that stops a script, and the rule that starts no call after it:

| Cause | Where a call stops | Rule |
|---|---|---|
| The time limit | The engine refuses a call at the limit (`Calls::begin`). `exec` refuses a call that waited for a place (`Host::call`). `exec` reads the clock after the result of each engine, and a script at its limit has no result (`ExecTool::run_script`). | `NoCallAfterTimeLimit`, `NoSuccessAtTimeLimit` |
| The call limit | The engine refuses the next call. The host waits for running MCP calls. | `CallLimit`, `NoRemoteAbortAtScriptEnd` |
| A cancel of the run | `exec` refuses a call after the abort signal, also after the wait for a place. The runtime refuses each call behind the barrier of the cancel. | `NoCallAfterSignal`, and the barrier rules of the runtime model |
| An exception, the memory limit, or an engine failure | The model uses `exception` for all three outcomes. The host waits for running MCP calls. | `EndedScriptCloses`, and `ParentEnded` of the runtime model |
| The end of the `exec` call | The runtime refuses each later call of that call. | The rule of the runtime model for a parent that ended |

The fixed runs `reportAfterUnknownTest` and `reportUnknownSiblingTest` are the report after a tool result that is not known. The list has the call with the unknown result, and a call that the runtime had with no start has the end `suppressed`. A call that the script makes after the unknown result is not in the list: the runtime refuses it and records nothing. The text of `exec` names the call with the unknown result as the cause of the other two.

The fixed runs of `write` and of a tool of an MCP server:

- `writersTest`: two scripts each call `write`. One tool runs at a time. The second one starts after the end of the first script, because that script works again after its `write`. [Runtime issue 18](https://github.com/javiermuniz/sawyer-runtime/issues/18) is the issue.
- `writeWaitsForScriptTest`: a `write` of a script waits while a different script works, also if that script only reads.
- `writeWaitsTest`: a `write` waits for its turn until the time limit of its script. A script that only waits does not use its time, so the script reaches the limit only while it also runs code or a tool. The close ends the call with no start, and the report says so.
- `writeAtAbortTest`: an abort request does not end the tool of a `write` that runs. `readAtAbortTest`: a read-only tool ends with a known result. `effectNeedsStartTest`: a `write` has no effect before the first poll of the tool adapter (`Begins`).
- `errorBeforeEffectTest` and `errorAfterEffectTest`: the two ends of a `write` with an error.
- The `write` of the first script has an unknown result. That script ends, its `exec` call gets an unknown result, and Sawyer stops the run. Before the stop, the runtime starts the `write` of the second script: the first script ended, so the call can run alone. [Runtime issue 23](https://github.com/javiermuniz/sawyer-runtime/issues/23) is the issue for a rule of the runtime that holds each later start. Three runs have the three orders of that start, of the first poll of the tool adapter, and of the stop:
  - `abortAtStartTest`: the stop comes before the first poll. The adapter finds the abort and does not start the tool. The call ends with a known error, and its file has no change. This is the order of the code of today.
  - `unknownWriterTest`: the first poll comes before the stop. The tool runs, the stop does not end it, and it changes its file. The runtime permits this order, and each rule of the model holds for it. This is the limit in [runtime issue 23](https://github.com/javiermuniz/sawyer-runtime/issues/23).
  - `stopBeforeWriterTest`: the stop comes before the start. The cancel request of the runtime ends the call with no start.
- `remoteTimeLimitTest`: a script reaches its time limit while a call to an MCP server runs. The tool gets its abort request and ends with an unknown result, and Sawyer stops the run.
- `remoteAtExceptionTest` and `callsImmediateCloseTest`: `Finish` and `CallOf` use `StopScript` to save the outcome, drop the queue, and seal tool entry. `Scan` reads dispatch notices without waiting. `Close` follows the last MCP receipt. With no outstanding MCP request, `StopScript` includes the empty scan and close.
- `earlyScanTest` and `lateEntryTest`: dispatch can precede or follow the seal. The host sends the notice before it checks the gate. Thus the scan includes every MCP call that could have entered. A later dispatch gets a known refusal. The model conservatively treats all dispatches before the seal as possible entries.
- `waitLimitTest`: the wait uses the remaining script time. `approvalOnlyTest`: the scan does not wait for a grant.
- `restartBeforeScanTest`, `restartDuringWaitTest`, `restartAtWaitLimitTest`, `restartAtCallLimitTest`, and `restartAtCallWaitLimitTest`: a restart clears the gate. Neither the parent nor the dispatched MCP call has a known result.
- `ownEffectTest` and `scriptsTogetherTest`: the two rules of `exec` beside an exclusive call.

The fixed run `lateSuccessTest` is an answer at the time limit: the tool of a call ends when the clock of the script is at the limit, and the script returns. Its only end is the cause `time`, with the report. `lateReturnRefusedTest` shows that a return is not enabled then. The review of the code found this case: the QuickJS engine stops code that runs, but a script that got an answer at its limit could return a result before the next check of the engine. The model had the rule in `Finish`, and no invariant and no test of the real code had it.

The two report faults show why the report waits for the answer of the runtime. `report_at_stop` writes the report when the script stops: a call that still runs has no end in it. `report_from_message` reads the list from the result message: that message does not exist before the result of `exec`, so the script never gives its result.

The gate runs each fixed run, a simulation from `init` and from two seed states, a TLC search of the correct model from each seed, and for each fault a fixed run and a TLC search that must find a counterexample. The modules `code_mode_calls_queue` and `code_mode_calls_queue_native` have one place, so a call of a script can wait for a place. The gate runs their fixed runs, a simulation from each seed, and a TLC search from the seed `Queue`, in which a call waits for a place. [`code_mode_cases.tsv`](code_mode_cases.tsv) lists the faults.

The seed `Writers` has three calls with a grant, and no tool runs: one script called a tool of an MCP server and then `write`, and the other script called `write`. It is the seed `Beside` of the runtime model. The state of Sawyer for it has the decisions of the policy, which are different for each policy. Thus a search from `Writers` starts at `Start`, the start of a run with two scripts, and it takes the steps of `toWriters` first. `Start` is also the seed for the fault `exclusive_script`, which changes the start of a run.

The seed `Question` has a question at the client. The runtime model has no seed with a held answer, because no host of the runtime model holds one. Thus a search from `Question` starts at the seed `Beside`, and it takes the steps of `toQuestion` first. [`prefixed.py`](prefixed.py) writes the module of that search. Each step is a real action, so each visited state is reachable.

### The replay on a real run

[`code_mode_calls_trace.qnt`](code_mode_calls_trace.qnt) and [`quint_code_mode_calls.rs`](../../crates/codemode/tests/quint_code_mode_calls.rs) replay the model on a real run: a real session, the runtime controller, the kernel, the policy objects `native_authorization` and `host_approval`, the real `exec` tool, and the adapter for native tools.

A real run does not wait for the test between its own steps. Thus the model names the steps that a run takes by itself (`Automatic`), and the trace takes an input only when no such step is enabled. The trace marks that state `quiet`. In each quiet state, the test lets the run do all that it can do, and it compares the run with the model. A test that compared no state fails.

The state of each call comes from the kernel. The test compares two things:

- While the run is live: the records of the kernel, with the names that the kernel has for the states (`ToolState::name`, `NestedState::name`). These are the two calls of the model, and each nested call with its parent call, in the order of the records.
- After the end of the run: the result message of each call of the model, with the list of its nested calls and the end of each one. The model has that list from the `Pair` step of the runtime model (`n.results`).
- After the end of the run: the failure report in the result of each script that failed. The test makes the text of the report again from the list of the kernel in the same result message, with the function that `exec` uses (`NestedToolCall::report`). The two texts must be equal. Then the test compares the calls of the report with the report of the model (`c.report`).

The reason for the second part: a real run does not stop after the last result of its tools. It pairs the results, it takes the last answer of the model, and it ends. At its end, the kernel removes the records of each closed round. Only the result messages keep the calls. Thus `Automatic` has the pair of the results (`aPair`), and the model calls the state after it `ended`. The model has no step for the last answer of the model.

The test parts give only what the kernel does not record: each call of each script, each question that the host policy sent, each answer of the client, and the end of each script.

An error of the replay names the step of the trace, and it shows the state of the model at that step.

The first version of this replay did not read the kernel. It made the status of a call from the facts of the test: a call with a question had the name `waiting`, and each other call with no start had the name `prepared`. Thus it did not show two differences. The model had the status `waiting` for a call that the kernel has in `authorizing`: the replay of the display stream found that one. The model had no end of the run: the first replay that read the kernel found that one.

The trace module imports [`code_mode_display.qnt`](code_mode_display.qnt), and that model imports the calls model. Thus one trace has the calls, the display stream, and the messages of the ACP adapter. The test reads the display stream of the run. In each quiet state, it also compares the start of each call and the last state that the stream showed for each recorded call of a script. The order of the events before that state is free in the model. The test checks the order rules on the real stream: an event of a call of a script comes after the start of its `exec` call, before the end of that call, and with a higher state.

Two fixed traces have a second part: see [More than one round](#more-than-one-round). In `replayRoundTest`, the model provider gives the two calls again with the same call ids, and the real run starts its second round by itself. In `replayPromptTest`, the session gets a second prompt after the end of the first run. In the second part, the model has only the calls of that part. Thus the test compares the records of the last round of the kernel, the second result message of each call id, and the events of the stream after the ends of the first round.

A cancel request of the client has an order in the trace. The calls model has three steps of the adapter after that request: the denial of each question that waits (`Refuse`), the abort signal (`AbortSignal`), and the cancel request of the runtime (`AbortRun`). In the search of the calls model, a step of the run can come between them. Thus a call that has its grant, and that waits for the call before it, can start between the denial and the cancel request of the runtime. A real run does not start that call. The adapter does the three steps in one handler with no wait point, the run is one future that only the adapter polls, and the kernel raises the epoch when it admits the cancel. The replay found this difference in a random trace: the model had the result `done` for the call, and the kernel had `suppressed`. The code was correct, and the trace was too wide. Thus the calls model names the three steps (`aCancelPart`, `CancelPart`), and the trace takes them before each other automatic step. `replayCancelOrderTest` is the fixed trace for this case: with the host policy, the second call of a script has its grant, the first question waits, and the cancel ends both calls with no start. `platform_acp_cancel_starts_no_call_that_has_its_answer` in `crates/cli/tests/code_mode_acp.rs` checks the same case on the real binary.

The replay runs the fixed traces and 200 random traces for each policy. `replayReportTest` is the fixed trace for the failure report: a script fails after a call that ran, while a second call is open.

`replayLateAnswerTest` is the fixed trace for the clock of a script. It has two inputs that no random trace has. `Tick` is time that passes: the test gives the time of one tick to the real clock of the script (`ScriptClock::advance`), with no real wait, and the real clock decides if it counts the time. `Late` is a script that returns when its clock is at the time limit. The trace has these steps:

- With the host policy, a tick while the first call waits for the client. The real clock must not count it: `WaitIsNotCounted`.
- A tick while the tool of the first call runs, and then a second call. The real `exec` must still send that call. It does not, if the real clock counted the wait.
- A tick while the tool runs and the second call waits for the client. The real clock must count it: `RunTimeIsCounted`. The clock is at the limit now.
- The first tool ends, so its answer comes at the limit.
- The direct call of the model ends. The run gives the end event of a call only when each call of the round has its end, and the test reads the result of `exec` from that event. Thus the direct call ends before the script returns.
- The script returns. The test engine returns a result then, and it does not read the clock.

The test reads the cause of the end of that script from the real result of `exec` in the end event of the call: the failure of the time limit. If `exec` gives a result, the cause of the test has the name of the step, which is no cause of the model, and the comparison fails. The report and the list of the kernel are compared as in `replayReportTest`. Two deliberate faults make it fail: `exec` with no check of the script API, and a controller that sends no abort request at the end of a tool.

A call of a script in a trace is a call of one of three tools of the test. The first one is a read-only tool. The second one has the mode and the two ends of `write`: it does not read its abort signal, the trace tells it when it opens its file (`Opens`) and when it ends (`WriteEnd`), and an error after the open is an unknown result. It goes through the tool adapter of Sawyer, so a call with an abort at the first poll of the adapter does not start it. The third one is a tool of the runtime with the abort of a tool of an MCP server: an abort gives an unknown result. A random trace has each of them.

The fixed traces for these tools are:

- `replayWritersTest`: two scripts each call `write`, and one tool runs at a time.
- `replayUnknownWriterTest`: the first `write` has an unknown result. The runtime starts the second `write`, and then Sawyer stops the run. The tool adapter finds the abort at its first poll, so the tool does not run: the call ends with a known error, and its file has no change.
- `replayWriteErrorTest`: an error of a `write` before its effect is a known result, and the run continues.
- `replayRemoteLimitTest`: a script reaches its time limit while a call to an MCP server runs.
- `replayRemoteReturnTest` and `replayRemoteExceptionTest`: the engine exits before the MCP receipt. The receipt is known and the run continues.
- `replayRemoteCallLimitTest`: the third attempt stops the script. The report includes both receipts, and the run continues.
- `replayRemoteCancelTest`: cancellation interrupts the wait. The MCP result is unknown.
- `replayRemoteWaitLimitTest`: the saved return becomes a timeout. The driver advances the script clock and the paused Tokio timer during the wait.
- `replayWriteWaitsTest`: a `write` waits for its turn until the time limit of its script.

The stop at an unknown result has an order in the trace. The reader of the events of the run makes the stop, and the run takes each step that the commit of the unknown result enables before that. Thus the runtime starts a `write` that waited for the end of the first script before the stop. The first poll of the tool of that `write` (`Begins`) comes after the stop: the runner of the runtime gives the events of a pass before it schedules the tool of that pass, and the run takes no step during the stop. This order is an observation of the code of today, and not a contract of the runtime. The search of the calls model keeps each order. The view of the test has the `write` calls whose tool started, so a different poll order of a later runtime fails the replay.

A run that Sawyer stopped has no pair of the results, and the kernel keeps the records of its calls. The model calls that state `halted`, and the test compares the records of the kernel there.

Limits of the replay:

- The test engine enforces the call limit of two. Only fixed traces advance the clock. The host checks the deadline after the engine exits. The engine tests in `crates/codemode` check both limits in QuickJS.
- The client side of the host policy is a test part. At a cancel it does what the ACP adapter does. The real adapter is in `crates/cli`, and `crates/cli/tests/code_mode_acp.rs` runs it with the real binary.
- It has no pause, no policy change, and no restart.
- The three tools of a script are test parts. The tests of `crates/tools` check the two ends of the real `write` and `edit`, and the tests of `crates/cli` check the abort of a real MCP call for each transport.
- It has one place check only: the trace modules have 2 places, and a script of a trace does not stop while a call waits for a place. The unit test `a_call_that_waited_for_a_place_does_not_start_in_a_stopped_script` in `crates/codemode/src/tool.rs` checks that case on the real host side of `exec`. The test `platform_a_call_that_waited_for_a_place_has_no_record_after_the_time_limit` in `crates/cli/src/tools_script_failure.rs` checks it on the list of the real kernel. That test has a script engine under its control, so it does not depend on the short time between the time limit and the end of a script.
- A random trace has one round. Only the two fixed traces have a second part.
- The order of the cancel steps is a rule of the trace model only. The search of the calls model and of the display model keeps the wider behavior, in which a call can start between the denial and the cancel request of the runtime. Those models have no invariant "no call starts after the cancel request of the client", and no fault module for it.

### The replay on the real ACP adapter

The same traces run on the real ACP adapter. See [Code mode display](#code-mode-display).

### A script call with an unknown result

A call of a script can have an unknown result: the tool started, and no result came. The runtime keeps the identity of that call through each edit of the session. Its model is `specs/kernel/edits.qnt` in sawyer-runtime. [`quint_archive_edits.rs`](../../crates/agent/tests/quint_archive_edits.rs) replays that model with the real archive code of Sawyer, from two states that the edit driver of the runtime makes with real calls: a closed run with an unknown script call, and the same after a later run archived it. A sealed branch must name the script call, and Retract and Clear must keep it. The old seal code, which read the calls of the model only, makes this test fail.

Limits of the model: the ACP tickets of the questions are in `acp_callbacks.qnt`, and this model does not import it. The time is a small number of ticks.

## Code mode display

Run the focused gate from the repository root:

```sh
SAWYER_RUNTIME_DIR=/path/to/sawyer-runtime bash specs/agent-runtime/check.sh code_mode_display
```

Each mode shows the calls of a script: a child row in the TUI, a `tool_call` in ACP mode, and a `nested_tool_call` event in JSON mode. [`code_mode_display.qnt`](code_mode_display.qnt) describes the order of these events and messages. It does not describe a script or a nested call. It imports `code_mode_calls.qnt`, and that model imports the runtime model of a nested call. Thus the search covers the script, the kernel rules, the display stream, and the adapter together.

The model adds three parts of Sawyer:

- The display stream of a run. A feed reads the states of the nested calls from the kernel. The run gives one event for each higher state that the feed read. It holds an event of a nested call until the first event of its parent call. It gives each event of the nested calls of a call before the end of that call.
- The ACP adapter. The events of the stream and the approval requests of the host policy come on two channels, and each one can be the first to name a call. The adapter writes one `tool_call` for a call, before each other message for that call and after the `tool_call` of the parent call. It closes each call with one final `tool_call_update`. A call is open from its `tool_call` to its final update. A later call with the same id gets a `tool_call` of its own.
- The script API of one run, from [`plan_mode_api.qnt`](plan_mode_api.qnt). A call that the API refuses does not reach the runtime. A tool of a configured MCP server is in each list: the read-only view keeps each such tool.
- The final update of a call with an unknown result. It has a text of its own: the call possibly had an effect, and the reader must check the state. A nested call gets it when the stream gives the state `unknown`. A call of the model gets it at the end of the turn: the adapter writes nothing at the recovery event of the call, because an event of a nested call can come after it, and a nested call closes before its parent call.
- The end of a run that Sawyer stopped at an unknown result. The runtime does not pair the results of such a round. The controller gives the end of each call that has one, and no end for the call with the unknown result.

`Safe` requires the invariants of the calls model and these properties. Each one reads the history of the events of the stream, of the messages of the adapter, or of the calls of the scripts:

| Invariant | Meaning | Old rule (fault module) |
| --- | --- | --- |
| `ChildAfterParentOpen` | An event of a nested call comes after the first event of its parent call, with no end of that parent between the two. | `code_mode_display_early_child`, `code_mode_display_stale_opened` |
| `StatesRise` | The states of one nested call rise. Thus a call has one final state, and no event after it. | `code_mode_display_each_read` |
| `EndAfterChildren` | Before the end of a call, the stream has the final state of each nested call that the runtime recorded for it. | `code_mode_display_late_child` |
| `HeldIsReleasable` | Progress, as enabledness. The run holds an event only until the first event of its parent call, and the controller can give that event. | `code_mode_display_keep_held` |
| `AnnounceBeforeAsk` | The call of a `session/request_permission` is open at the client: it has its `tool_call`, and no final update after it. | `code_mode_display_ask_first`, `code_mode_display_session_announce` |
| `AnnounceBeforeUpdate` | The client gets the `tool_call` of a call before each `tool_call_update` for it. | `code_mode_display_update_first` |
| `OneAnnounce` | A call that is open gets no second `tool_call`. | `code_mode_display_double_announce` |
| `ParentAnnouncedFirst` | The parent call of a nested call is open at the `tool_call` of the nested call. | `code_mode_display_orphan_child`, `code_mode_display_prompt_announce` |
| `OneClose` | A call has one final `tool_call_update`, and no update after it. | `code_mode_display_close_again` |
| `ResponseClosesAll` | The answer to a prompt is the last message before the next prompt, and each call that the client has got its final update before it. | `code_mode_display_early_response` |
| `OpenCallCanClose` | Progress, as enabledness. While a call of the client has no final update and the nested call ended, a step of the feed, of the run, or of the adapter is enabled. | `code_mode_display_no_close` |
| `UnknownIsTold` | The final update of a call with an unknown result has the text of an unknown result, and no other final update has it. It reads the history of the final updates. | `code_mode_display_unknown_as_ended` |
| `PlanReachesNoWriter` | In plan mode, `exec` gives the runtime no call of a tool that writes. | `plan_mode_api_built_once` and `plan_mode_api_live_mode`, in the plan model |
| `AgentHasFullApi` | Progress. In agent mode, `exec` refuses no tool of the full list. | `plan_mode_api_narrowed_in_place`, in the plan model |

The stream shows the state of the kernel. While the client decides a question, the host policy of Sawyer holds its answer, so the kernel has the call in its authorization, and the stream shows `pending`. The replay on a real run found this: the first version of the calls model had the status `waiting` for that time, and the real stream did not have it. The stream state `waiting` is the waiting answer of a host, which no policy of Sawyer gives (`NoWaitingAnswer`).

The fault modules are in [`code_mode_display_faults.qnt`](code_mode_display_faults.qnt), and [`code_mode_display_cases.tsv`](code_mode_display_cases.tsv) lists them with the invariant that each one breaks. The gate runs each fixed run, a simulation from `init` and from each seed state, a TLC search of the correct model from each seed for both policies, and for each fault a fixed run and a TLC search that must find a counterexample. The seed states `ScriptsShown`, `BesideShown`, and `QuestionShown` have a stream with events: a search with a depth limit does not reach the late rules from an empty stream. A search from `Question` or `QuestionShown` starts at `Beside` or `BesideShown` and takes a prefix of real steps first, as in the calls model. `BesideShown` has one script beside a call that ended, so a search from it reaches the end of the turn. The search for `close_again` starts there.

The seeds `UnknownShown` and `Halted` are for the unknown result of a call of a script. In `UnknownShown`, the client has two scripts and their nested calls, and the tool of one nested call ended with an unknown result. `Halted` is the end of that run: Sawyer stopped it, and the adapter did not take the last four events. A search from each one starts at `ScriptsShown` with fixed steps: see [`prefixed.py`](prefixed.py). The fixed run `unknownTest` is the end of that turn.

### More than one round

A session has more than one round of calls, and the model can use one call id in each of them. The imported model has one round. Thus the display model has the step `Next`. It starts the imported model again, and it keeps the history of the display:

- `round`: the model gives its calls again in the same run. A call of the model has the id of a call of the round before. The kernel keeps the records of the run, so a nested call gets a new id. The stream and the feed stay.
- `run`: the client sends the next prompt after the answer to the one before. The kernel removed the records of the run before, so a nested call can get an id of that run. The run has a new stream and a new feed.

An id can name more than one call, one after the other. Thus each invariant of the adapter reads the messages for an id from the last `tool_call` of that id, and the invariants of the stream read the events from the first event of the parent call with no end after it.

A review found the three old rules of this part in the code, before the model had more than one round:

- `stale_opened`: the feed kept the id of each call of the run. A call of the second round had its first event from the first round, so the run gave the events of its nested calls before its start.
- `prompt_announce`: the adapter wrote one `tool_call` for each id of a prompt. The nested call of the second round had no open parent call at the client.
- `session_announce`: the replay of a stored session wrote one `tool_call` for each id of the session. A nested call of a later run had no `tool_call`.

The seeds `Round2` and `Run2` have the history of a complete first part: `Round2` is the second round of a run with two scripts, and `Run2` is the second run of a session, with a script beside a call that ended. `seedRound2Test` and `seedRun2Test` show that real actions reach them. The gate runs a simulation and a TLC search of the correct model from each one, and the searches for the three faults start there.

A seed with two scripts (`Scripts`, `ScriptsShown`, `Round2`) has two initial states: a run in plan mode, and a run with the full tools. The gate runs one TLC search of the correct model from each of the two states (`...Plan` and `...Full`). The two searches together visit the same states as one search from the seed. One search from the two states is too large for the time limit of the gate when the machine has a high load.

Limits of this part:

- The model has `PARTS = 2` parts: the first one, and one after a `Next` step. A TLC search from each other seed does not reach `Next` at its depth.
- `Next` needs the complete stream of the round before, and an adapter that took each event and each approval request of it. Thus the model has no lag of the adapter across the start of a round. For the events, the code has the same rule: the adapter reads the stream of the run, and the run continues only when the adapter asks for the next event. For the approval requests, the code can differ: a request of the first round can still be in its channel when the second round starts. The run does not wait for that answer then, and the adapter writes no message for it. The model does not have that state.
- The stream of the model reads the state of the kernel at each step. Thus the model has no state where the kernel is in the second round and the stream did not give the end of the first round. The feed counts the ends of each call id for that case, and a unit test of the feed covers it.

### The replay on the real ACP adapter

[`display_trace.rs`](../../crates/cli/src/modes/acp/display_trace.rs) replays the adapter steps of the traces of [`code_mode_calls_trace.qnt`](code_mode_calls_trace.qnt) on a real ACP session object. The trace names each step of the adapter: `Take` with the event of the stream, `Ask` with the approval request, and `Respond`. The two fixed traces with a second part add `Round`, which changes only the ids of the nested calls, and `Prompt`, the next prompt of the client. The test gives the real adapter the same event or the same approval request through the real approval channel, and the answers and the cancel request of the client. After each step it compares the full list of the messages that the adapter wrote with the model: each `tool_call`, each `tool_call_update`, each `session/request_permission`, and the answer to the prompt, in their order.

Limits of the replay:

- The run is a test part here. The replay on a real run is in [The replay on a real run](#the-replay-on-a-real-run), and it uses the same traces.
- The model has three classes of `tool_call_update`: `in_progress`, a final one, and a final one with the text of an unknown result. The test compares the class, and no other part of the text of a final update. `crates/cli/tests/code_mode_acp.rs` checks it with the real binary, and it checks the replay of `session/load`.
- The TUI rows and the JSON events have no model. They show each event of the same stream, and the tests of `crates/cli` check them.

## Plan mode in a live run

Run the focused gate from the repository root:

```sh
SAWYER_RUNTIME_DIR=/path/to/sawyer-runtime bash specs/agent-runtime/check.sh plan_mode_api
```

[`plan_mode_api.qnt`](plan_mode_api.qnt) describes plan mode and agent mode in a live run, and the script API of `exec`. A session has one tool list at a time: the full list in agent mode, and the read-only view in plan mode. A change of the mode changes the list of the session at once, also while a run is live.

The model does not describe that change. It imports the sawyer-runtime model `specs/kernel/tool_list.qnt`, and that model imports the models of the nested calls and of the round. Thus these rules have one definition, in the runtime: the list of each offer, the refusal of a call to a tool that the list withholds, the new authorization of each call after a change, the tool that starts, and the tools and the system text of each model request.

The model adds the parts of Sawyer:

- The mode that the user sees. One step changes the mode and the list. There is one such step for a direct tool call and for a call of a script: Sawyer has no second check of the mode.
- The names of the tools of Sawyer in the runtime model. Each list has `read`. Only the full list has `write`, and the read-only view withholds it. Each list has its own `bash`, and its own `exec`.
- The script API of an `exec` tool has the names of the tools of its list.
- A script has the script API of the `exec` that started it, from its start to its end. Each call of a script is a nested call of the runtime. Thus a call to `write` after plan mode started is refused, and the refusal tells the model that plan mode is active.

The old rule was: a run had the tools of the mode at its start, and a change of the mode changed nothing in that run. With it, a live run writes after plan mode started. The old rule is the fault `run_tools`, and its counterexample is that write.

The user can change the mode at each time. The model has these cases as fixed runs, and the search has each order of the steps:

- `planInRunTest`: plan mode starts while a `write` call of the model waits. The call gets a refusal, and no writer starts.
- `planInScriptTest`: plan mode starts during a script. Its next call to `write` gets a refusal.
- `reservedInPlanTest` and `reservedInScriptTest`: plan mode starts between the dispatch reservation of a `write` call and the start of its tool, for a direct call and for a call of a script. The tool does not start, and the call gets the result "not run".
- `agentInRunTest` and `agentInScriptTest`: agent mode starts during a run and during a script. The next `write` call starts.
- `requestTest`: the next model request has the tools and the system text of the mode at its commit.
- `thereAndBackTest`: the mode changes two times in one run.
- `scriptInPlanTest` and `apiInScriptTest`: the script API of a script.

The module `plan_mode_view` has the tools of a list and its script API. `code_mode_display.qnt` imports it, so the two models have one definition.

Each invariant reads a history: of the runtime model, or of the calls of the scripts.

| Invariant | Meaning | Old rule (fault module) |
| --- | --- | --- |
| `PlanStartsNoWriter` | After plan mode starts, no tool with an effect gets a dispatch reservation: not a direct call that waited, and not a call of a script that runs. | `plan_mode_api_run_tools`, `plan_mode_api_held_tools`, `plan_mode_api_script_list` |
| `NoWriterRunsInPlan` | After plan mode starts, no tool with an effect starts: not a call that got its dispatch reservation before the change. The runtime starts a tool only while its grant binds the session. | `plan_mode_api_reserved_start` |
| `AgentHasFullTools` | Progress. After agent mode starts, the live run has the full tools, and no call gets a refusal of the list. | `plan_mode_api_run_tools` |
| `PlanKeepsReaders` | Progress. In plan mode, the list refuses only a call to `write`. Each tool of the read-only view gets the decision of the policy, also `exec`. | `plan_mode_api_no_script_in_plan` |
| `PlanRefusalTellsMode` | The refusal of the list in plan mode has the cause of a tool that the list withholds. The message of that cause tells the model that plan mode is active. | `plan_mode_api_no_reason` |
| `RequestHasItsMode` | Each model request has the tools and the system text of the mode at its commit. | `plan_mode_api_run_tools` |
| `ShownToolIsInList` | The script API shows only tools of the list of its `exec`. | `plan_mode_api_built_once` |
| `ListToolIsShown` | Progress. The script API shows each tool of the list of its `exec`. Thus a script that starts after agent mode started has the full API. | `plan_mode_api_narrowed_in_place` |
| `OneApiInScript` | A script has one script API, from its start to its end. | `plan_mode_api_live_mode` |

`Safe` requires these invariants and `Safe` of the runtime model.

The old rules:

- `run_tools`: a run had the tools of the mode at its start. This is the rule `OneApiInRun` of the model before this one.
- `built_once`: the process made `exec` one time, from the full list.
- `narrowed_in_place`: the process made `exec` one time, and plan mode removed tools from its script API.
- `no_script_in_plan`: the read-only view had no `exec`.
- `live_mode`: the script API followed the mode during a script.
- `held_tools`: `exec` had the tools of the full list, and a call of a script started them with no call to the runtime.
- `script_list`: a call of a script had the list at the start of its script. This is the old rule `parent_list` of the runtime model: a second check for the calls of a script, with a different result.
- `no_reason`: the refusal of a call in plan mode had the cause of a wrong tool name. This is the old rule `unknown_cause` of the runtime model.
- `reserved_start`: the controller started a call with a dispatch reservation after a change of the list. This is the old rule `stale_start` of the runtime model: a `write` call with a reservation from agent mode started in plan mode.

The model has a limit for the calls and for the changes of the mode, so TLC visits each state to a fixed depth from each seed. The seeds are states of the runtime model that real actions reach: a seed test shows that for each one. The fault modules are in [`plan_mode_api_faults.qnt`](plan_mode_api_faults.qnt). [`plan_mode_api_cases.tsv`](plan_mode_api_cases.tsv) lists each fault with a fixed run, the invariant that TLC must break, and the seed of that search.

The model does not have `present_plan`. Only the read-only view has that tool, so the list of agent mode withholds it, with a reason. The model also does not have the modes with one list for each run: print mode, ACP, and the subagents. Their list does not change during a run.

Each mode of the binary gives its list a label, and it makes its lists from the stored session (`Composition::session_tools`, and `Composition::fixed_tools` for a mode with one list). The labels are `build` (the full tools: agent mode of the terminal, print mode, agent mode of ACP, and a child), `plan` (the read-only view), and `chat` (chat mode of ACP, with no tool). The policy revision of a session is `<policy>#tools:<label>:<serial>`. The serial continues from one process to the next: this is the restart rule of the runtime model `tool_list.qnt`. Thus a session that the terminal wrote continues in print mode, and no revision of the session names two lists. The test `the_serial_of_a_session_continues_from_one_mode_to_the_next` (`crates/agent/src/composition/tool_lists.rs`) has this order on a real `Composition`.

### Replay on a real run

[`plan_mode_api_trace.qnt`](plan_mode_api_trace.qnt) is the trace module. A real run does not wait for the test between its own steps. Thus the trace has automatic steps, which the run takes by itself, and inputs: the user changes the mode, a script calls a tool, a tool ends, or a script ends. The runtime model gives the condition of each automatic step, so the trace module has no copy of a condition.

[`tools_plan_trace.rs`](../../crates/cli/src/tools_plan_trace.rs) replays the traces on a real run of the CLI: the real `RunTools` and `ModeLists`, the real `exec` tool of each list, the real read-only `bash`, and the real controller and kernel of the runtime. The scripts and the tools `read`, `write`, and `bash` of the full list are test doubles that wait for the test. After each step, the test reads the kernel checkpoint and compares it with the model: the label and the serial of the list, the state of each call and of each nested call, the tool that started, each refusal with its text, and the tools and the system text of each model request.

The replay has a smaller scope than the model. It has no cancel, no steer, no denial of the policy, and one round of calls. The search of the model has those. The replay of the runtime has a call that waits with a grant on the real controller.

The replay does not have a change of the mode between a dispatch reservation and the start of the tool. A real run takes those two steps with no stop between them, so the test cannot put an input there. The runtime has that order on its real code: its trace replay gives the controller the session that the runner reads, and one test of the runtime puts a change of the list into that interval of the real runner. The result that the model then gets is: `The tool did not run because the tool list changed before the call started. You can make the call again.` The model makes the call again, and that call gets the refusal of plan mode.

Three tests on the real binary are in `crates/cli/tests/support/interactive_actions.py` (`check_live_modes`): plan mode starts during a run that then calls `write`, agent mode starts during a plan run that then calls `write`, and plan mode starts during a script.
