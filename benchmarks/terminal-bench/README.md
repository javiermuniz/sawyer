# Terminal-Bench comparison harness

This separate project implements the offline checks and the eight-task pilot in the [comparison plan](PLAN.md). It uses published clients without changes. No product command requires these files. Use a Git checkout because product archives omit this directory.

`pilot.py` checks local inputs by default. Only `pilot.py --execute` starts live inference. `run.py` runs synthetic trials. Neither synthetic checks nor pilot scores count toward the main comparison.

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

The lockfiles pin Harbor 0.30.0, Pi 1.11.0, Codex CLI 0.180.0 and Node 24.18.1. The runner checks the native executable digests and the Pi CLI bundle. See the [release cutoff](PLAN.md#freeze-the-comparison-before-scoring) for the shared version policy. The npm lock also checks package integrity. The run manifest records the installed versions, file hashes and host details.

## Check the harness offline

Changes confined to `benchmarks/` run benchmark CI instead of the product suites. Mixed changes retain the applicable product checks. The required PR gates reject a failed benchmark job. A benchmark-only push to `main` cannot qualify a release.

Benchmark CI fetches locked npm packages without install scripts. It checks the client versions and file hashes without running the clients. It compiles the Python files and `measure.c`. It runs `python -B -m unittest -v test_pins test_budget test_receipts test_gateway` with Python 3.13. The tests need no Docker, Harbor, credentials or inference. Use the prepared worker for the full suite below.

```sh
export HARBOR_TELEMETRY=0 LITELLM_LOCAL_MODEL_COST_MAP=True
CHECK_DOCKER=1 .venv/bin/python -B -m unittest discover -v
.venv/bin/python run.py --seed 63 --repeat 1 --out runs/offline-01
```

Use a new directory for every run. The runner refuses to overwrite an earlier run. For four balanced rotations, use `--repeat 4`. An interrupted run remains incomplete. Keep its files and restart in another directory. Never combine partial runs with completed runs.

The Docker tests allocate memory in short-lived containers. One test deliberately exceeds a 96 MiB container limit. Another starts a detached child that retains the output descriptors. The tests check the timeout, memory charge and container removal. Without `CHECK_DOCKER=1`, the unit tests skip these and the other container checks.

`test_pilot.py` uses a local substitute for the daemon and exporter. All four real client configurations use the trial relay to write and read a file through native tools. A separate Harbor verifier checks the result. The test checks the request headers, receipt counts, credential isolation, interrupted recording and byte-exact report replay. It does not start Lattis or contact a provider.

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

The runner records input totals inclusive of cached input. Reasoning is part of output. Unit tests exercise missing usage, retries and compaction with distinct synthetic receipts.

The monitor runs as PID 1. It measures elapsed time from immediately before the client fork to process exit or enforced timeout. It samples direct client RSS every 50 ms. Very short processes can have no sample. The group peak includes client descendants, charged file cache and small container startup costs. The initial group peak is recorded separately. The fixture and grader run outside the measured group. Shared file mappings can make RSS larger than the cgroup charge. Do not subtract the initial peak or add the two measures.

## Prepare the pilot without inference

The eight tasks in [pilot.json](pilot.json) cover shell, text processing, programming, typesetting, SQL and Git. They support an offline filesystem handoff. This is a selected subset, not a leaderboard entry. See [TASKS.md](TASKS.md) for restrictions. Review the source and image licenses before use.

Install `jq` and `pip` for preparation. Use the managed Python installation from the first step. Do not add packages to its base environment.

```sh
set -eu
export HARBOR_TELEMETRY=0 LITELLM_LOCAL_MODEL_COST_MAP=True
git clone --no-checkout https://github.com/harbor-framework/terminal-bench-2-1.git .local/tasks-src
rev=$(jq -r .revision pilot.json)
for name in $(jq -r '.tasks | keys[]' pilot.json); do
  git -C .local/tasks-src checkout "$rev" -- "tasks/$name"
  docker pull "$(jq -r --arg n "$name" '.tasks[$n].image' pilot.json)"
done
python3 -m pip download --require-hashes --only-binary=:all: --no-deps -r grader-requirements.txt -d .local/grader/wheels
.venv/bin/python -B prepare.py --wheels .local/grader/wheels --out .local/graders.json
.venv/bin/python -B pilot.py --tasks .local/tasks-src/tasks --graders .local/graders.json
```

The worker uses the original image. Each separate grader uses that image with staged Python, uv and pinned wheels. The original scripts still try online installation. Those commands can fail offline. Check that the original pytest tests run and produce CTRF evidence. A provisioning failure is not a score. Check an untouched workspace for each task before accepting the grader images.

Use a dedicated machine with local disk limits. Task workers use a writable container layer and the task image user, usually root. They use Docker's default capabilities without writable host mounts or provider credentials. Tasks that permit internet access use a fresh rootless Docker bridge. Use a dedicated host without access to private services. Other tasks and synthetic fixtures keep their isolated loopback network. The outer Docker boundary applies to every client. For task trials only, Codex uses `sandbox_mode = "danger-full-access"` and `approval_policy = "never"` **inside that boundary**. The nested sandbox could not create namespaces here. Never run that configuration directly on the host.

## Before live inference

Lattis handles routing. The benchmark specifies the model, reasoning effort and provider, then records usage and measures performance. Before live use, repeat the [gateway checks](PLAN.md#gateway-and-receipt-checks-before-the-pilot) with all four clients and a mock provider.

Use the updated local Lattis. The runner checks `lattisd 0.4.47` at revision `3bc1455` and compares `/health` with the exporter build. The version number alone does not identify a compatible build. If the local update uses another revision, repeat the offline checks before changing the pin.

- Put the matching `lattisd` on `PATH`. Set `BENCH_CONTROL` to the local `http://127.0.0.1:<port>` listener. Set `BENCH_DATA_DIR` to the data directory of that daemon. Keep the directory outside worker mounts. The host exports only the benchmark workload and its trials.
- If the listener requires authentication, set `BENCH_TOKEN_FILE` to an owner-only file outside the checkout. Supply the daemon token on one line. Never pass it to a worker or put it in command arguments.
- The host creates an empty workload and one recording interval per scheduled attempt. It attaches the three pins and `X-Lattis-Trial` only to `POST /v1/responses`. Each worker sees only the selected catalog entry and a fixed loopback address.
- After the worker exits, the relay stops new requests and drains active requests before closing the trial. The runner compares each trial export with the final workload export. If recording fails, keep the incomplete run for review. Never combine partial campaigns.

Check [astra-rates.json](astra-rates.json) against the [provider rates](https://platform.openai.com/docs/models/gpt-6.3-astra.md) before execution. Each tier lists uncached input, cache reads, 30-minute cache writes and output in USD nanodollars per token. Above 272,000 input tokens, apply the long tier to the entire dispatch. If cache retention is unknown, do not assume a write price. Apply the same rates to all four configurations.

### Authorized pilot only

Before execution, check the release cutoff, campaign limits and external controls for outstanding sends. The runner checks available headroom between requests. It cannot limit retries inside Lattis. `--external-caps-active` records the operator's check. It does not configure external limits.

Set `MAX_NANOS` and `MAX_TOKENS` to the approved campaign ceilings. Use a new private `PILOT_OUT` directory outside the checkout. This command starts live inference:

```sh
umask 077
.venv/bin/python -B pilot.py --tasks .local/tasks-src/tasks --graders .local/graders.json \
  --rates astra-rates.json --max-nanos "$MAX_NANOS" --max-tokens "$MAX_TOKENS" --out "$PILOT_OUT" \
  --execute --external-caps-active
```

## Rebuild pilot numbers offline

Use the reader from the exact Git revision that produced the reviewed numeric files. The current reader checks the routing pins and JSONL v1 receipts. This command needs only Python 3.13 and no network, account, Docker or Lattis installation.

```sh
python3 -B pilot_report.py "$NUMERIC_EXPORT" "$REBUILT_REPORT"
diff -ru "$REFERENCE_REPORT" "$REBUILT_REPORT"
```

`checksums.json` covers `manifest.json`, `trials.jsonl`, `receipts.jsonl` and `memory.csv`. Check the trusted export checksum separately. The reader checks pairings, samples, rewards, usage, rates and limits. It generates `results.csv`, `summary.json` and `report.md`. Keep raw outputs private. Review the numeric export before publication. No command uploads results.

## Sources and licenses

- The original synthetic prompts, arithmetic tasks and mock events are in this project under AGPL-3.0-only. The tests generate them locally.
- [Sawyer](https://github.com/javiermuniz/sawyer/releases/tag/v0.2.1) is AGPL-3.0-only. [Harbor](https://github.com/harbor-framework/harbor/tree/v0.30.0) and [Terminal-Bench 2.1](https://github.com/harbor-framework/terminal-bench-2-1/tree/12b7565679ce5006230b820666353673a133db93) use Apache-2.0. Task contents and image packages can have separate terms.
- `package-lock.json` pins npm packages and integrity hashes. Pi and Node use MIT. Codex uses Apache-2.0. See [PLAN.md](PLAN.md) for upstream versions.
- `requirements.txt` pins the PyPI environment. `grader-requirements.txt` pins wheel hashes for pytest, pytest-json-ctrf, iniconfig and pluggy (MIT), packaging (Apache-2.0 or BSD-2-Clause), uv (Apache-2.0 or MIT), and Pygments (BSD-2-Clause). Python uses the PSF license.
- The [Ubuntu base](https://hub.docker.com/_/ubuntu) and task images retain their package licenses. The external coordinator is separately supplied software. The repository does not redistribute these tools, images, datasets or accounts.
