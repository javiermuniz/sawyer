#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
selected=${1:-all}
if [[ "$selected" == acp_boundaries ]]; then
  exec bash specs/agent-runtime/check-acp-boundaries.sh
fi
# One trap removes each temporary file. A second `trap` for the same signal
# replaces the first, so a section does not set a trap of its own. A section
# adds the prefix of its bounded modules to `bounded_prefixes`.
bounded_prefixes=()
cleanup() {
  local prefix
  for prefix in ${bounded_prefixes[@]+"${bounded_prefixes[@]}"}; do rm -f -- "$prefix"-*.qnt; done
  rm -rf -- ${scratch:+"$scratch"}
}
trap cleanup EXIT
# Quint resolves shared imports relative to the source file, not the shell directory.
# Stage only the specifications. Never create links in another worktree.
if [[ -n ${SAWYER_RUNTIME_DIR:-} ]]; then
  runtime=$(cd "$SAWYER_RUNTIME_DIR" && pwd -P)
  export SAWYER_RUNTIME_DIR="$runtime"
  export SAWYER_CARGO_MANIFEST="$PWD/Cargo.toml"
  scratch=$(mktemp -d)
  mkdir -p "$scratch/shared" "$scratch/sawyer"
  ln -s "$runtime" "$scratch/shared/agent-runtime"
  cp -R specs "$scratch/sawyer/"
  cd "$scratch/sawyer"
  # A trace test reads a model that imports a runtime model from here.
  export SAWYER_SPECS_DIR="$scratch/sawyer/specs"
fi
source "../shared/agent-runtime/specs/check-lib.sh"
case "$selected" in all|lane|branch_binding|store|composition|acp_controls|interactive_queue|child_delivery|manual_compaction|code_mode_calls|code_mode_display|plan_mode_api|async_ask|self_update|standalone) ;; *) echo "unknown Sawyer model: $selected" >&2; exit 2;; esac
if [[ "$selected" == all || "$selected" == composition || "$selected" == acp_controls ]]; then
  bash specs/agent-runtime/check-acp-boundaries.sh
fi
# Check native control admission after the connection checks.
if [[ "$selected" == all || "$selected" == composition || "$selected" == acp_controls ]]; then
  acp=specs/agent-runtime/acp_controls.qnt
  quint test "$acp" --main=acp_controls --max-samples=1
  for fault in closed early stale late idle_write bound_write fenced_write replay_lost; do
    quint test "$acp" --main="acp_controls_$fault" --max-samples=1
  done
  python3 ../shared/agent-runtime/specs/host/tlc_verify.py positive "$acp" \
    --main=acp_controls --backend=tlc --apalache-version=0.62.4 \
    --tlc-config=../shared/agent-runtime/specs/host/tlc.json --init=init --invariant=Safe --verbosity=3
  quint test "$acp" --main=acp_end --max-samples=1
  quint test "$acp" --main=acp_end_early_read --max-samples=1
  python3 ../shared/agent-runtime/specs/host/tlc_verify.py positive "$acp" \
    --main=acp_end --backend=tlc --apalache-version=0.62.4 \
    --tlc-config=../shared/agent-runtime/specs/host/tlc.json --init=init --invariant=Safe --verbosity=3
  cargo test --manifest-path "${SAWYER_CARGO_MANIFEST:-Cargo.toml}" -p sawyer-agent --locked --lib quint_sawyer_acp_ -- --ignored |
    awk '{print} /^test result: ok\. [1-9][0-9]* passed;/ {ran=1} END {exit !ran}'
fi
if [[ "$selected" == all || "$selected" == composition || "$selected" == interactive_queue ]]; then
  queue=specs/agent-runtime/interactive_queue.qnt
  for main in interactive_queue interactive_queue_send_held interactive_queue_new_receipt; do
    quint test "$queue" --main="$main" --max-samples=1
  done
  python3 ../shared/agent-runtime/specs/host/tlc_verify.py positive "$queue" \
    --main=interactive_queue --backend=tlc --apalache-version=0.62.4 \
    --tlc-config=../shared/agent-runtime/specs/host/tlc.json --init=init --invariant=Safe --verbosity=3
fi
if [[ "$selected" == all || "$selected" == composition || "$selected" == child_delivery ]]; then
  child=specs/agent-runtime/child_delivery.qnt
  quint test "$child" --main=child_delivery --max-samples=1
  for fault in consume_poll wrong_parent duplicate lost_result recovered_wake wake_held old_receipt mail_wake double_apply; do
    quint test "$child" --main="child_delivery_$fault" --max-samples=1
  done
  python3 ../shared/agent-runtime/specs/host/tlc_verify.py positive "$child" \
    --main=child_delivery --backend=tlc --apalache-version=0.62.4 \
    --tlc-config=../shared/agent-runtime/specs/host/tlc.json --init=init --invariant=Safe --verbosity=3
  resume=specs/agent-runtime/child_resume.qnt
  for main in child_resume child_resume_double child_resume_busy child_resume_interrupted; do
    quint test "$resume" --main="$main" --max-samples=1
  done
  python3 ../shared/agent-runtime/specs/host/tlc_verify.py positive "$resume" \
    --main=child_resume --backend=tlc --apalache-version=0.62.4 \
    --tlc-config=../shared/agent-runtime/specs/host/tlc.json --init=init --invariant=Safe --verbosity=3
fi
if [[ "$selected" == all || "$selected" == composition || "$selected" == manual_compaction ]]; then
  compact=specs/agent-runtime/manual_compaction.qnt
  for main in manual_compaction manual_compaction_stale manual_compaction_fenced; do
    quint test "$compact" --main="$main" --max-samples=1
  done
  python3 ../shared/agent-runtime/specs/host/tlc_verify.py positive "$compact" \
    --main=manual_compaction --backend=tlc --apalache-version=0.62.4 \
    --tlc-config=../shared/agent-runtime/specs/host/tlc.json --init=init --invariant=Safe --verbosity=3
fi
# Write the bounded module of a search from one seed of the calls model or of
# the display model. The seeds `Question` and `QuestionShown` have a question
# at the client. The runtime model has no state for them, so the search takes
# a prefix of real steps from another seed first: see prefixed.py. The seed
# `Writers` has decisions of the policy, which are different for each policy.
# A search from it starts at the start of a run in the same way. The seeds
# `UnknownShown` and `Halted` of the display model have an unknown result of
# a call of a script, and the end of the run that Sawyer stopped for it.
# usage: seed_module <module name> <import line> <depth> <seed>
seed_module() {
  case "$4" in
    Question) python3 specs/agent-runtime/prefixed.py "$1" "$2" "$3" Question Beside toQuestion QUESTION_STEPS ;;
    Writers) python3 specs/agent-runtime/prefixed.py "$1" "$2" "$3" Writers Start toWriters WRITERS_STEPS ;;
    UnknownShown) python3 specs/agent-runtime/prefixed.py "$1" "$2" "$3" UnknownShown ScriptsShown toUnknownShown UNKNOWN_SHOWN_STEPS ;;
    Halted) python3 specs/agent-runtime/prefixed.py "$1" "$2" "$3" Halted ScriptsShown toHalted HALTED_STEPS ;;
    QuestionShown) python3 specs/agent-runtime/prefixed.py "$1" "$2" "$3" QuestionShown BesideShown toQuestionShown QUESTION_SHOWN_STEPS ;;
    *) python3 "$shared/bounded.py" "$1" "$2" "$3" "$4" ;;
  esac
}
# Check the tool calls of a code mode script. The model imports the runtime
# model of nested calls, so the search covers the script, the adapter, and
# the kernel rules together.
if [[ "$selected" == all || "$selected" == code_mode_calls ]]; then
  calls=specs/agent-runtime/code_mode_calls.qnt
  calls_faults=specs/agent-runtime/code_mode_calls_faults.qnt
  trace=specs/agent-runtime/code_mode_calls_trace.qnt
  shared=$(cd ../shared/agent-runtime/specs && pwd)
  # The model gives each fault constant of the runtime model the value false.
  python3 "$shared/kernel/nested_gen.py" --check-import "$calls"
  quint typecheck "$calls"
  quint typecheck "$calls_faults"
  quint typecheck "$trace"
  # The seed `Question` has a question at the client. Only the host policy
  # reaches it, and only a TLC search starts from it. The seed `Writers` has
  # two `write` calls and a call to an MCP server, each with its grant. Only
  # a TLC search starts from it too.
  seeds_of() { if [[ "$1" == host ]]; then echo "Scripts Beside Question Writers"; else echo "Scripts Beside Writers"; fi; }
  for policy in host native; do
    main=code_mode_calls; if [[ "$policy" == native ]]; then main=code_mode_calls_native; fi
    quint test "$calls" --main="$main" --match='Test$' --max-samples=1 | require_quint_tests
    quint run "$calls" --main="$main" --max-samples=5000 --max-steps=40 --seed=0x51a7 --invariant=Safe --verbosity=1
    for seed in Scripts Beside; do
      quint run "$calls" --main="$main" --init="init$seed" --max-samples=5000 --max-steps=40 --seed=0x51a7 --invariant=Safe --verbosity=1
    done
    # The model with one place: a call of a script can wait for a place.
    # The names of its fixed runs end with `Queued`.
    queue=code_mode_calls_queue; if [[ "$policy" == native ]]; then queue=code_mode_calls_queue_native; fi
    quint test "$calls" --main="$queue" --match='Queued$' --max-samples=1 | require_quint_tests
    for init in init initScripts initBeside initQueue; do
      quint run "$calls" --main="$queue" --init="$init" --max-samples=5000 --max-steps=40 --seed=0x51a7 --invariant=Safe --verbosity=1
    done
  done
  for main in code_mode_trace_host code_mode_trace_native; do
    quint test "$trace" --main="$main" --match='replay.*Test' --max-samples=1 | require_quint_tests
    quint run "$trace" --main="$main" --init=traceInit --step=Step --max-samples=2000 --max-steps=150 --seed=0x51a7 --invariant=TraceSafe --verbosity=1
  done
  # TLC visits each state at most a fixed number of steps from a seed: see
  # specs/bounded.py of the runtime. The file of the bounded module is
  # beside the model, so that its imports have the same paths.
  bounded="specs/agent-runtime/.bounded-$$"
  bounded_prefixes+=("$bounded")
  # The seed `Queue` has a call that waits for a place. Only a model with one
  # place reaches it.
  places_of() { if [[ "$1" == Queue ]]; then echo 1; else echo 2; fi; }
  write_bounded() { # name policy fault depth seed
    { sed '/^\/\/ END PROTOCOL$/,$d' "$calls"
      seed_module "$1" "import code_mode_protocol(policy=\"$2\", fault=\"$3\", places=$(places_of "$5")).*" "$4" "$5"
    } > "$bounded-$1.qnt"
  }
  for policy in host native; do
    for seed in $(seeds_of "$policy") Queue; do
      write_bounded "bounded_${policy}_$seed" "$policy" none 6 "$seed"
      tlc_search positive "$bounded-bounded_${policy}_$seed.qnt" "bounded_${policy}_$seed" "bounded$seed" Safe --step=boundedStep
    done
  done
  # Each old rule: a fixed run states the broken invariant, and TLC finds a
  # counterexample for it. The module of each old rule is in the fault file.
  fault() { # name, fixed runs, invariant, seed
    quint_one test "$calls_faults" --main="code_mode_calls_$1" --match="$2" --max-samples=1 | require_quint_tests
    write_bounded "bounded_$1" host "$1" 7 "$4"
    tlc_search negative "$bounded-bounded_$1.qnt" "bounded_$1" "bounded$4" "$3" --step=boundedStep
  }
  tlc_fault_rows specs/agent-runtime/code_mode_cases.tsv fault
  cargo test --manifest-path "${SAWYER_CARGO_MANIFEST:-Cargo.toml}" -p sawyer-codemode --locked --test quint_code_mode_calls -- --ignored | require_tests
  # A script call with an unknown result, through Retract, Preserve, and
  # Clear, with the real archive code of Sawyer. The model is edits.qnt of
  # sawyer-runtime.
  cargo test --manifest-path "${SAWYER_CARGO_MANIFEST:-Cargo.toml}" -p sawyer-agent --locked --test quint_archive_edits nested_unknown -- --ignored | require_tests
fi
# Check the display of the calls of a script, and the script API in plan
# mode. The model imports the model of the calls above, so the search covers
# the run, the adapter, the script, and the kernel rules together.
if [[ "$selected" == all || "$selected" == code_mode_display ]]; then
  display=specs/agent-runtime/code_mode_display.qnt
  display_faults=specs/agent-runtime/code_mode_display_faults.qnt
  shared=$(cd ../shared/agent-runtime/specs && pwd)
  quint typecheck "$display"
  quint typecheck "$display_faults"
  # A seed with a question at the client needs the host policy. Only a TLC
  # search starts from it. The seeds `Round2` and `Run2` are in the second
  # part of a session: a second round of a run, and a second run. The seeds
  # `UnknownShown` and `Halted` start with fixed steps too: see `seed_module`.
  # A seed with two scripts runs as two searches, `...Plan` and `...Full`, one for each of its two initial states.
  # `Round2`, host, depth 6: baseline 23,512,770 states, both modes 41,840,092 (1.78 times, 1.92 times the
  # distinct states), the two parts 19,714,660 and 22,125,432. See javiermuniz/sawyer-runtime#24 for the time limit.
  display_seeds_of() {
    local two="ScriptsPlan ScriptsFull" shown="ScriptsShownPlan ScriptsShownFull" round2="Round2Plan Round2Full"
    if [[ "$1" == host ]]; then echo "$two Beside Question $shown BesideShown QuestionShown $round2 Run2 UnknownShown Halted"
    else echo "$two Beside $shown BesideShown $round2 Run2 UnknownShown Halted"; fi
  }
  for policy in host native; do
    main=code_mode_display; if [[ "$policy" == native ]]; then main=code_mode_display_native; fi
    quint test "$display" --main="$main" --match='Test$' --max-samples=1 | require_quint_tests
    quint run "$display" --main="$main" --max-samples=5000 --max-steps=40 --seed=0x51a7 --invariant=Safe --verbosity=1
    for seed in Scripts Beside ScriptsShown BesideShown Round2 Run2; do
      quint run "$display" --main="$main" --init="init$seed" --max-samples=5000 --max-steps=40 --seed=0x51a7 --invariant=Safe --verbosity=1
    done
  done
  # See the comment on the bounded module of the calls model above.
  display_bounded="specs/agent-runtime/.bounded-display-$$"
  bounded_prefixes+=("$display_bounded")
  # A bounded module has one seed. Two seeds of this model start from the
  # same seed of the calls model, and Quint cannot convert a module that
  # uses one initial action two times.
  write_display_bounded() { # name policy fault depth seed
    { sed '/^\/\/ END PROTOCOL$/,$d' "$display"
      seed_module "$1" "import code_mode_display_protocol(POLICY=\"$2\", FAULT=\"$3\", PLACES=2).*" "$4" "$5"
    } > "$display_bounded-$1.qnt"
  }
  for policy in host native; do
    for seed in $(display_seeds_of "$policy"); do
      write_display_bounded "bounded_${policy}_$seed" "$policy" none "${DISPLAY_DEPTH:-6}" "$seed"
      tlc_search positive "$display_bounded-bounded_${policy}_$seed.qnt" "bounded_${policy}_$seed" "bounded$seed" Safe --step=boundedStep
    done
  done
  # Each old rule: a fixed run states the broken invariant, and TLC finds a
  # counterexample for it.
  display_fault() { # name, fixed runs, invariant, seed
    quint_one test "$display_faults" --main="code_mode_display_$1" --match="$2" --max-samples=1 | require_quint_tests
    write_display_bounded "bounded_$1" host "$1" "${DISPLAY_FAULT_DEPTH:-8}" "$4"
    tlc_search negative "$display_bounded-bounded_$1.qnt" "bounded_$1" "bounded$4" "$3" --step=boundedStep
  }
  tlc_fault_rows specs/agent-runtime/code_mode_display_cases.tsv display_fault
  # The replay of the adapter steps on the real ACP adapter. The replay of
  # the same traces on a real run is in the section of the calls model.
  cargo test --manifest-path "${SAWYER_CARGO_MANIFEST:-Cargo.toml}" -p sawyer-cli --locked --bin sawyer quint_code_mode_display_acp -- --ignored | require_tests
fi
# Check plan mode and agent mode in a live run, and the script API of
# `exec`. The model imports the runtime model of the tool list of a live
# run, so the search covers the mode, the script, the lists, and the kernel
# rules together. The display model above uses its view of the tools.
if [[ "$selected" == all || "$selected" == plan_mode_api ]]; then
  plan=specs/agent-runtime/plan_mode_api.qnt
  plan_faults=specs/agent-runtime/plan_mode_api_faults.qnt
  shared=$(cd ../shared/agent-runtime/specs && pwd)
  quint typecheck "$plan"
  quint typecheck "$plan_faults"
  # Each fixed run, and each seed test: real actions reach each seed.
  quint test "$plan" --main=plan_mode_api --match='Test$' --max-samples=1 | require_quint_tests
  # `Start` is each start of a run. Each other seed is a seed of the
  # runtime model.
  plan_seeds=(Start Queued Script Plan Paired)
  for seed in "${plan_seeds[@]}"; do
    quint run "$plan" --main=plan_mode_api --init="init$seed" --max-samples=5000 --max-steps=40 --seed=0x51a7 --invariant=Safe --verbosity=1
  done
  # See the comment on the bounded module of the calls model above.
  plan_bounded="specs/agent-runtime/.bounded-plan-$$"
  bounded_prefixes+=("$plan_bounded")
  write_plan_bounded() { # name, import line, depth, seed
    { sed '/^\/\/ END PROTOCOL$/,$d' "$plan"
      python3 "$shared/bounded.py" "$1" "$2" "$3" "$4"
    } > "$plan_bounded-$1.qnt"
  }
  for seed in "${plan_seeds[@]}"; do
    depth=${PLAN_DEPTH:-6}; if [[ "$seed" == Start ]]; then depth=${PLAN_START_DEPTH:-7}; fi
    write_plan_bounded "bounded_$seed" 'import plan_mode_api_protocol(FAULT="none",RUNTIME_FAULT="none").*' "$depth" "$seed"
    tlc_search positive "$plan_bounded-bounded_$seed.qnt" "bounded_$seed" "bounded$seed" Safe --step=boundedStep
  done
  # The trace module: its fixed runs, and random traces with the invariant
  # of the model. The Rust test at the end replays this module on a real
  # run.
  plan_trace=specs/agent-runtime/plan_mode_api_trace.qnt
  quint typecheck "$plan_trace"
  quint test "$plan_trace" --main=plan_mode_api_trace --match='replay.*Test' --max-samples=1 | require_quint_tests
  quint run "$plan_trace" --main=plan_mode_api_trace --init=traceInit --step=Step --max-samples=2000 --max-steps=80 --seed=0x51a7 --invariant=TraceSafe --verbosity=1
  # Each old rule: a fixed run states the broken invariant, and TLC finds a
  # counterexample for it. The module of the old rule in the faults file
  # gives the import line of its search.
  plan_fault() { # name, fixed runs, invariant, seed
    local imported
    imported=$(sed -n "s/^module plan_mode_api_$1 { \(import [^ ]*\) from .*/\1/p" "$plan_faults")
    if [[ -z "$imported" ]]; then echo "no module of the old rule $1" >&2; exit 1; fi
    quint_one test "$plan_faults" --main="plan_mode_api_$1" --match="$2" --max-samples=1 | require_quint_tests
    write_plan_bounded "bounded_$1" "$imported" "${PLAN_FAULT_DEPTH:-8}" "$4"
    tlc_search negative "$plan_bounded-bounded_$1.qnt" "bounded_$1" "bounded$4" "$3" --step=boundedStep
  }
  tlc_fault_rows specs/agent-runtime/plan_mode_api_cases.tsv plan_fault
  cargo test --manifest-path "${SAWYER_CARGO_MANIFEST:-Cargo.toml}" -p sawyer-cli --locked --bin sawyer quint_plan_mode_api -- --ignored | require_tests
fi
if [[ "$selected" == all || "$selected" == composition ]]; then
  python3 specs/agent-runtime/check-composition-test.py
  python3 specs/agent-runtime/check-composition.py
fi
if [[ "$selected" == all || "$selected" == branch_binding ]]; then
  for initial in init initFresh; do
    bounded_verify specs/agent-runtime/branch_binding.qnt --main=branch_binding_fixed --init="$initial" --max-steps=6 --invariant=Safe
  done
  quint run specs/agent-runtime/branch_binding.qnt --main=branch_binding_fixed --max-samples=20000 --max-steps=40 --seed=0x51a7 --invariant=Safe
  quint test specs/agent-runtime/branch_binding.qnt --main=branch_binding_fixed --max-samples=1
  quint run specs/agent-runtime/branch_binding.qnt --main=branch_binding_fixed --init=initFresh --max-samples=20000 --max-steps=40 --seed=0x51a7 --invariant=Safe
  while read -r area main test; do
    quint test "specs/agent-runtime/$area.qnt" --main="$main" --max-samples=1 --match="$test"
  done <<'CASES'
branch_binding branch_binding_unsynced lostBranchTest|lostCreateTest|unsyncedReopenTest
branch_binding branch_binding_pending pendingTest
branch_binding branch_binding_unguarded gateTest
branch_binding branch_binding_retarget staleTargetTest
branch_binding branch_binding_drop_source lostRecoverySourceTest
branch_binding branch_binding_ignore_inventory hiddenPendingTest|hiddenUncertainTest
branch_binding branch_binding_early_dismissal earlyDismissalTest
CASES
fi
if [[ "$selected" == all || "$selected" == store ]]; then
    for initial in initAbsent initDeletedDirty initImportReady initSources initPrefixSource initImageLaterSource initInvalidLegacy initUnequalImport initCorrupt initCorruptLaterSource; do
      options=()
      if [[ "$initial" == initImportReady ]]; then
        # Check all successors together. Keep the same transitions, invariant, depth, and deadline.
        options+=(--apalache-config=specs/agent-runtime/store-import-check.json)
      fi
      bounded_verify specs/agent-runtime/sawyer_store.qnt --main=sawyer_store_fixed --init="$initial" --max-steps=6 --invariant=Safe "${options[@]}"
    done
    # Review 56/57: the six-step leftover query exceeded 900 s with both query
    # forms. Five steps reach Release -> SelectSource(2) -> Acquire -> Open ->
    # Cleanup, witnessed by retry_selected::counterexampleTestFromLeftover.
    # This reviewed fallback keeps five; no predicate/transition is weakened.
    bounded_verify specs/agent-runtime/sawyer_store.qnt --main=sawyer_store_fixed --init=initSourceLeftover --max-steps=5 --invariant=Safe
    # Reachable unlink uncertainty: write -> ambiguous commit -> independent
    # image/source crash recovery -> acquire -> open fits five transitions.
    bounded_verify specs/agent-runtime/sawyer_store.qnt --main=sawyer_store_fixed --init=initUncertainSource --max-steps=5 --invariant=Safe
    quint test specs/agent-runtime/sawyer_store.qnt --main=sawyer_store_fixed --match='(source|create|cadence|preserveAppend).*Test' --max-samples=1
    for initial in initAbsent initDeletedDirty initImportReady initSources initPrefixSource initImageLaterSource initInvalidLegacy initUnequalImport initCorrupt initCorruptLaterSource initSourceLeftover initUncertainSource; do
      quint run specs/agent-runtime/sawyer_store.qnt --main=sawyer_store_fixed --init="$initial" --max-samples=20000 --max-steps=40 --seed=0x51a7 --invariant=Safe
    done
    while read -r variant initial invariant; do
      quint test specs/agent-runtime/sawyer_store_faults.qnt --main="sawyer_store_$variant" --match=counterexampleTest --max-samples=1
      if [[ "$variant" == create_over_image ]]; then
        quint test specs/agent-runtime/sawyer_store_faults.qnt --main="sawyer_store_$variant" --match='.*[Cc]ounterexampleTest' --max-samples=1
      fi
      if output=$(quint run specs/agent-runtime/sawyer_store_faults.qnt --main="sawyer_store_$variant" --init="$initial" --invariant="$invariant" --max-samples=20000 --max-steps=40 --seed=0x51a7 2>&1); then
        echo "expected Sawyer store counterexample: $variant" >&2
        exit 1
      fi
      if ! grep -q '^\[violation\]' <<< "$output"; then echo "$output" >&2; exit 1; fi
      # Keep trace/seed statistics so a narrow sampling margin is visible.
      echo "$output"
      echo "Sawyer store counterexample: $variant"
    done <<'SAWYER_STORE_CASES'
wrong_source initSources SourceRemovalMatchesImport
retry_selected initSources UnboundSourcesIntact
keep_return initSources SourceRemovalInCall
keep_reload initSources SourceRemovalInCall
keep_error initSources SourceRemovalInCall
clean_prefix initPrefixSource SourceRemovalInCall
early_cleanup initSources SourceRemovalInCall
repeat_cleanup initSources ImportCleanupOnce
fallback_legacy initCorruptLaterSource PrefixReadCorrect
empty_replace_failed_unlink initSources RetainedSourcesUnchanged
create_over_image initImageLaterSource NoCreateOverExistingImage
SAWYER_STORE_CASES
fi

if [[ "$selected" == all || "$selected" == async_ask || "$selected" == standalone ]]; then
  ask=specs/agent-runtime/async_ask.qnt
  quint typecheck "$ask"
  quint test "$ask" --main=async_ask_fixed --max-samples=1 | require_quint_tests
  quint run "$ask" --main=async_ask_fixed --max-samples=20000 --max-steps=40 --seed=0x51a7 --invariant=Safe
  while read -r variant invariant; do
    quint test "$ask" --main="async_ask_$variant" --match=counterexampleTest --max-samples=1 | require_quint_tests
    if output=$(quint run "$ask" --main="async_ask_$variant" --invariant="$invariant" --max-samples=20000 --max-steps=40 --seed=0x51a7 2>&1); then
      echo "expected async_ask counterexample: $variant" >&2
      exit 1
    fi
    if ! grep -q '^\[violation\]' <<< "$output"; then echo "$output" >&2; exit 1; fi
  done <<'ASYNC_ASK_CASES'
close_on_turn_end PendingAsksVisibleOrQueued
overwrite_active PendingAsksVisibleOrQueued
drop_on_modal PendingAsksVisibleOrQueued
no_promote_on_close NormalModeHasNoQueuedAsks
ASYNC_ASK_CASES
  python3 ../shared/agent-runtime/specs/host/tlc_verify.py positive "$ask" \
    --main=async_ask_fixed --backend=tlc --apalache-version=0.62.4 \
    --tlc-config=../shared/agent-runtime/specs/host/tlc.json --init=init --invariant=Safe --verbosity=3
fi
if [[ "$selected" == all || "$selected" == self_update || "$selected" == standalone ]]; then
  upd=specs/agent-runtime/self_update.qnt
  quint typecheck "$upd"
  quint test "$upd" --main=self_update_fixed --max-samples=1 | require_quint_tests
  quint run "$upd" --main=self_update_fixed --max-samples=20000 --max-steps=40 --seed=0x51a7 --invariant=Safe
  while read -r variant invariant; do
    quint test "$upd" --main="self_update_$variant" --match=counterexampleTest --max-samples=1 | require_quint_tests
    if output=$(quint run "$upd" --main="self_update_$variant" --invariant="$invariant" --max-samples=20000 --max-steps=40 --seed=0x51a7 2>&1); then
      echo "expected self_update counterexample: $variant" >&2
      exit 1
    fi
    if ! grep -q '^\[violation\]' <<< "$output"; then echo "$output" >&2; exit 1; fi
  done <<'SELF_UPDATE_CASES'
swap_before_precommit LiveBinaryAlwaysRecognized
leave_dual_on_swap_failure NoStaleDualWhenAdoptedFailed
allow_tampered TamperedBinaryNeverReplaced
drop_old_on_precommit LiveBinaryAlwaysRecognized
SELF_UPDATE_CASES
  python3 ../shared/agent-runtime/specs/host/tlc_verify.py positive "$upd" \
    --main=self_update_fixed --backend=tlc --apalache-version=0.62.4 \
    --tlc-config=../shared/agent-runtime/specs/host/tlc.json --init=init --invariant=Safe --verbosity=3
fi
if [[ "$selected" == all || "$selected" == standalone ]]; then
  for spec in specs/agent-runtime/*.qnt; do quint typecheck "$spec"; done
  jobs=specs/agent-runtime/background_jobs.qnt
  quint test "$jobs" --main=background_jobs --max-samples=1
  python3 ../shared/agent-runtime/specs/host/tlc_verify.py positive "$jobs" \
    --main=background_jobs --backend=tlc --apalache-version=0.62.4 \
    --tlc-config=../shared/agent-runtime/specs/host/tlc.json --init=init --invariant=Safe --verbosity=3
  steering=specs/agent-runtime/steering.qnt
  quint test "$steering" --main=steering --max-samples=1
  host=../shared/agent-runtime/specs/host
  for verdict in positive negative; do
    initial=init
    if [[ "$verdict" == negative ]]; then initial=initOld; fi
    python3 "$host/tlc_verify.py" "$verdict" "$steering" --main=steering --backend=tlc \
      --apalache-version=0.62.4 --tlc-config="$host/tlc.json" --init="$initial" --invariant=scopedStaysOnAdmittingRun --verbosity=3
  done
  # This design candidate has no production mapping. Keep its witnesses executable.
  repository=specs/agent-runtime/sawyer_repository.qnt
  quint test "$repository" --main=sawyer_repository_fixed --max-samples=1
  for variant in early_release skip_inventory skip_invalid create_unbound continue_failed early_ack recreate_manifest overwrite; do
    quint test "$repository" --main="sawyer_repository_$variant" --match=counterexampleTest --max-samples=1
  done
fi
if [[ "$selected" == all || "$selected" == lane ]]; then
  quint run specs/agent-runtime/sawyer_lane.qnt --main=lane_policy --max-samples=20000 --max-steps=40 --seed=0x51a7 --invariant=Safe
  quint test specs/agent-runtime/sawyer_lane.qnt --main=lane_policy --max-samples=1
fi
