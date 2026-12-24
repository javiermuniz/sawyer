# Terminal-Bench harness: offline validation

This directory contains the offline stage of the [comparison plan](PLAN.md). It does not run Terminal-Bench tasks or contact a model provider. Its synthetic results do not measure agent quality or Astra performance. Do not publish them as benchmark results.

## Prepare a Linux x64 worker

Use a dedicated Linux x64 machine with local Docker, Docker Compose, cgroup v2, `memory.peak` and a private PID namespace. The monitor needs `pidfd_open`. Install Git, `cc` with static libc, `uv`, npm, curl and GNU coreutils. Run the following commands from `benchmarks/terminal-bench`.

Preparation downloads public dependencies. It does not need provider credentials. Use a clean environment without API keys or profile mounts. Do not use a remote Docker daemon. The worker mounts the local Python installation and pinned clients read-only.

```sh
set -eu
mkdir -p .local
uv venv --managed-python --python 3.13.14 .venv
uv pip sync --python .venv/bin/python requirements.txt
npm ci --ignore-scripts --no-audit --no-fund
docker pull ubuntu@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391
curl -fsSL https://github.com/javiermuniz/sawyer/releases/download/v0.2.1/sawyer-x86_64-unknown-linux-musl.tar.gz -o .local/sawyer.tar.gz
echo '3db65e9532023b958b54ffedc0703ab25a63bef87246976cf758cc9a2779a0e9  .local/sawyer.tar.gz' | sha256sum -c -
tar -xzf .local/sawyer.tar.gz -C .local sawyer
cc -std=c11 -Wall -Wextra -Werror -O2 -static measure.c -o .local/measure
```

The lockfiles pin Harbor 0.30.0, Pi 1.10.0, Codex CLI 0.179.0 and Node 24.18.1. The runner checks the native executable digests. The npm lock also checks package integrity. The run manifest records the installed versions, file hashes and host details.

## Check the harness offline

```sh
CHECK_DOCKER=1 .venv/bin/python -m unittest -v test_benchmark
.venv/bin/python run.py --seed 63 --repeat 1 --out runs/offline-01
```

Use a new directory for every run. The runner refuses to overwrite an earlier run. For four balanced rotations, use `--repeat 4`. An interrupted run remains incomplete. Keep its files and restart in another directory. Never combine partial runs with completed runs.

The Docker tests allocate memory in short-lived containers. One test deliberately exceeds a 96 MiB container limit. Another starts a detached child that retains the output descriptors. The tests check the timeout, memory charge and container removal. Without `CHECK_DOCKER=1`, the unit tests skip those three checks.

Harbor creates a local trial for each configuration. Its agent factory loads the custom adapter. The adapter invokes the real client in a separate worker and transfers the final answer to the task container. Harbor runs the synthetic grader there without network access. The runner records the grader reward separately from the protocol and measurement checks. No account, real API key or external model is involved.

Each attempt starts a fresh, network-disabled fixture container. The worker joins only that container's loopback network. It does not mount the Docker socket or a user profile. Each client gets a fresh temporary home and workspace. The fixture supplies the same model name, reasoning effort and two synthetic usage receipts. It simulates streaming Responses events and waits 65 ms per response to exercise RSS sampling.

The grader checks the returned tool result, final answer, usage, client status and model settings. Sawyer and Pi use shell arithmetic. Codex uses its native JavaScript tool. This tests protocol compatibility, not parity on filesystem tasks. The two Sawyer variants must expose exactly the tools in the plan.

## Reproduce the report without Docker or model access

```sh
(cd runs/offline-01 && sha256sum -c SHA256SUMS)
python3 -B runs/offline-01/source/report.py runs/offline-01 runs/rebuilt-offline-01
diff -ru runs/offline-01/report runs/rebuilt-offline-01
```

The report uses only the Python standard library. It checks input digests before rebuilding. The output directory must not exist. For reruns, use the captured source and lockfiles with the preparation steps above. A new run can have different timing and memory measurements.

| File | Contents |
| --- | --- |
| `manifest.json`, `source/` | Host details, pins, isolation settings, source snapshot and dependency files. |
| `schedule.csv`, `tasks.jsonl` | Seeded order, configuration, repetition, fixture prompt and expected answer. |
| `trials.jsonl` | Outcome, failure, exit status, elapsed nanoseconds, OOM count, memory peaks and native usage. |
| `requests.jsonl` | Trial-local request IDs, model, reasoning effort, tool names, schema sizes, usage and result checks. |
| `memory.csv` | Direct client RSS in bytes with monotonic offsets in nanoseconds. |
| `arithmetic/` | Synthetic Harbor task, prompt and grader. |
| `raw/` | Private Harbor trials, arguments, client events, diagnostics, context and grader output. |
| `report/` | Joined `results.csv`, `summary.json` and `report.md`. Blank CSV values and JSON nulls mean unavailable. |
| `SHA256SUMS` | Checksums for the complete run, excluding this file. |

The runner records provider-style input totals inclusive of cached input. Reasoning is part of output. Missing actual charges remain unknown. It never treats synthetic usage or client price estimates as billed cost. Unit tests exercise missing usage, retries and compaction with distinct synthetic receipts. They do not establish live billing coverage.

The monitor runs as PID 1. It measures elapsed time from immediately before the client fork to process exit or enforced timeout. It samples direct client RSS every 50 ms. Very short processes can have no sample. The group peak includes client descendants, charged file cache and small container startup costs. The initial group peak is recorded separately. The fixture and grader run outside the measured group. Shared file mappings can make RSS larger than the cgroup charge. Do not subtract the initial peak or add the two measures.

## Before any live pilot

- Use an isolated worker compatible with Codex's native shell sandbox. The local Docker worker rejected a nested namespace during the file-read probe. Keep the isolation controls. Repeat a real file read and edit with all clients on a compatible worker.
- The synthetic grader only needs an answer file. Real tasks need an isolated shared workspace and the original task graders. Test a benign workspace change before selecting live tasks. Freeze the eligible dataset and disclose exclusions.
- Do not replace the fixture URL with a secret grant. The fixture saves commands, diagnostics and events that contain endpoint URLs. Use isolated endpoints and test redaction before live access.
- The fixture uses one request ID per receipt. Real gateway retries can share a request ID. Use a separate importer that counts each dispatch by its unique attempt ID. See the [gateway and receipt checks](PLAN.md#gateway-and-receipt-checks-before-the-pilot).
- Check every pinned client against the same mock gateway. Test model and reasoning parity, cache treatment, retries, cancellation and compaction. Require an independent spending cap and explicit approval before live inference.
- Keep `runs/` private. Review logs, licenses and numeric exports before publishing. Regenerate website tables from the same reviewed data. No upload or leaderboard submission is part of this runner.
