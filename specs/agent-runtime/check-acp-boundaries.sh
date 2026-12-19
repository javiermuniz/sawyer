#!/usr/bin/env bash
# Check the ACP boundaries outside the native runtime.
set -euo pipefail
cd "$(dirname "$0")/../.."
host=${SAWYER_RUNTIME_DIR:-../shared/agent-runtime}/specs/host
if [[ ! -f "$host/tlc_verify.py" ]]; then
  echo 'Set SAWYER_RUNTIME_DIR to the sawyer-runtime checkout pinned by Cargo.lock.' >&2
  exit 2
fi
verify() {
  local verdict=$1 module=$2
  python3 "$host/tlc_verify.py" "$verdict" "$spec" --main="$module" --backend=tlc \
    --apalache-version=0.62.4 --tlc-config="$host/tlc.json" --init=init --invariant=Safe --verbosity=3
}
# A misspelled test filter can exit successfully without running a trace.
require_tests() {
  local pattern=$1 output
  shift
  if ! output=$("$@" 2>&1); then printf '%s\n' "$output" >&2; return 1; fi
  printf '%s\n' "$output"
  if ! grep -Eq "$pattern" <<< "$output"; then echo 'No matching tests passed.' >&2; return 1; fi
}
check() {
  local model=$1 trace=$2
  shift 2
  local spec=specs/agent-runtime/$model.qnt
  quint typecheck "$spec"
  require_tests '^[[:space:]]*[1-9][0-9]* passing' quint test "$spec" --main="$trace" --max-samples=1
  verify positive "$model"
  for mutant in "$@"; do
    require_tests '^[[:space:]]*[1-9][0-9]* passing' quint test "$spec" --main="$mutant" --max-samples=1
    verify negative "$mutant"
  done
}
check acp_callbacks acp_callbacks_trace acp_callbacks_{cross,alias,error,cancel,closed}
check acp_admission acp_admission admission_{auth,policy,trust,early,steal}
check acp_runs acp_runs acp_runs_{reuse,request,leak,early,drop}
check acp_workers acp_workers_trace acp_workers_{alias,cross,flush,retain,repeat,status,stale}
check acp_history acp_history acp_history_{reread,inherit,replay,meta,save,call,later,swap}
check acp_settings acp_settings settings_{cross,busy,snapshot,save,forget,retain}
manifest=${SAWYER_CARGO_MANIFEST:-Cargo.toml}
connected() {
  require_tests '^test result: ok\. [1-9][0-9]* passed;' cargo test --manifest-path "$manifest" -p sawyer-cli --locked "$@" -- --ignored
}
connected --bin sawyer quint_acp_callbacks
connected --bin sawyer quint_acp_workers
for suite in quint_acp_admission quint_acp_runs quint_acp_history quint_acp_settings; do
  connected --test "$suite"
done
