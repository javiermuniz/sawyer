# Sawyer, Pi and Codex on GPT-6.3 Astra

**Pilot paused.** The [pilot](pilot.json) pins eight task images for 32 attempts. The current runner still expects the retired grant protocol. Previous [offline checks](README.md) do not validate the normal inference routes. There are no live results.

## Benchmark boundary

Sawyer is a published executable under test. Lattis is the external tool for measurement and coordination. Apply the same measurement procedure to all four configurations.

- Keep the coordinator, receipt importer, pricing code, dependencies and tests under `benchmarks/`. Use separate setup commands and lockfiles. Do not add them to the product workspace, builds, tests, installers or release packages.
- Use each published client's existing configuration interface. Do not change Sawyer or add provider preferences, host detection, special flags or runtime dependencies.
- Limit references to Lattis to benchmark measurement, coordination and reproduction. Outside those contexts, keep the name out of Sawyer source, documentation, examples, release materials and website content.
- Before publication, check that Sawyer still builds and runs without the benchmark directory. Check that the product has no references to the coordinator. The benchmark page consumes reviewed static results only.

## Questions

1. With the same model, which agent solves more tasks? What is the estimated API cost per solve, including failed attempts?
2. How do the agents compare on tokens, elapsed time and peak memory?
3. In Sawyer, do `ls`, `find` and `grep` save enough work to justify their additional tool definitions?

Use Harbor with the original task graders. Do not compare scores from different leaderboards. Sawyer's `codebench` tests a different question with its own fixtures.

## Freeze the comparison before scoring

Use the latest stable public release of each agent at one UTC cutoff. Exclude prereleases and development builds. The current cutoff is `2026-12-24T20:21:00Z`.

Before the pilot and again before scoring, check all three upstream release pages together. Check Pi and Codex against the npm `latest` tags. If a version changed, update the cutoff and pins before starting. Repeat the offline checks. If a new release is incompatible, pause and disclose the issue. Do not silently select an older version.

Freeze every client for the entire campaign. Record the cutoff, versions and hashes in the manifest. Do not change versions after seeing scores. Report the cutoff alongside each comparison.

| Configuration | Stable pin | Model-visible tools |
| --- | --- | --- |
| Sawyer local | [v0.2.1](https://github.com/javiermuniz/sawyer/releases/tag/v0.2.1) | `read,bash,edit,write,ls,find,grep` |
| Pi | [v1.11.0](https://github.com/earendil-works/pi/releases/tag/v1.11.0) | Upstream coding tools. Check the actual list. |
| Codex CLI | [rust-v0.180.0](https://github.com/openai/codex/releases/tag/rust-v0.180.0) | Native noninteractive tools within the same task boundary. |
| Sawyer minimal | Same v0.2.1 executable | `read,bash,edit,write` |

Use the first three configurations for the main comparison. Compare the two Sawyer configurations separately. Reuse the Sawyer local trials. Do not choose the better Sawyer configuration after scoring. Do not substitute a synthetic agent for Pi.

- Use the published Linux x64 musl archive `sawyer-x86_64-unknown-linux-musl.tar.gz`. Its SHA-256 is `3db65e9532023b958b54ffedc0703ab25a63bef87246976cf758cc9a2779a0e9`. Sawyer commit: `58577ce6b7d2302d2c85b24898211660c558544a`. Runtime: `1e0153cc0d8cde286c610e9cd33b47e2d30715ed`.
- Pin [Harbor v0.30.0](https://github.com/harbor-framework/harbor/tree/v0.30.0) at `90994b2f24c3f680e5e51fa583fbdd9ba691a480`. Use custom adapters for the pinned clients and the same measurement wrapper for all agents.
- Pin Pi at `968e93846beaa5c881d32ed95dd8b7be072e323f` and Codex at `cc8ab2ea5654c15673ca3095fee461c88429a0c3`. Lock their actual packages, executable hashes, dependencies and required runtimes. Check installed versions. Never install `latest` during a trial.
- Use [Terminal-Bench 2.1](https://github.com/harbor-framework/terminal-bench-2-1/blob/12b7565679ce5006230b820666353673a133db93/leaderboard/src/leaderboard/core/hub.py) for a versioned, independently reproducible comparison. Dataset: `terminal-bench/terminal-bench-2-1@sha256:7d7bdc1cbedad549fc1140404bd4dc45e5fd0ea7c4186773687d177ad3a0699a`.
- Review the 89 task descriptions before execution. Select ordinary software engineering, debugging, data and shell tasks suitable for isolated execution. Exclude unsafe tasks, external credentials and unlicensed redistribution. Freeze the included IDs, exclusions and reasons before observing results. Record task revisions, image digests, graders, timeouts and resource limits. Report the exact coverage as a subset, not an official leaderboard score.
- Use identical session permissions and account priorities for every configuration. Require `gpt-6.3-astra`, explicit `medium` reasoning and OpenAI on every HTTP Responses request. Check native tools, service tier and cache settings against a mock provider. Do not assume the daemon sets those options. Record the returned model and run window. Do not claim a dated snapshot without evidence.

## Execution plan

### 1. Build and test offline

Create a locked runner, adapters, usage collector, grading export and report generator. Run synthetic tasks against a loopback fixture without credentials. Exercise successful runs, wrong answers, timeouts, out-of-memory errors, missing usage, streaming retries, compaction and child cleanup.

Use Sawyer's noninteractive `--mode json --no-session --no-context-files --no-skills --no-code-mode --thinking medium` with an explicit `--tools` list. Pass the task unchanged through the adapter. Keep the native system prompts. Record all effective options, including turn limits, sandbox settings, context limits and compaction policies. Disable optional plugins, personal settings, external integrations and unrelated network tools. Check that no configuration can access the grader or another trial.

Use fresh isolated Linux workers with identical hardware and resource limits. Preinstall the clients outside the timed interval. Start with one active trial per worker. Keep the relay, daemon, usage collector, Harbor and grader outside the measured group. Keep credentials outside task images and logs.

### Gateway and receipt checks before the pilot

**Routing and recording are independent.** Use an isolated Lattis instance with private storage, ordinary authentication and the normal model catalog. Never use a shared desktop session. Use the same HTTP `POST /v1/responses` handler as ordinary clients. Do not request a dedicated inference URL or grant.

#### Relay and routing

Update `gateway.py` and `pilot.py` to bind one private worker channel to one scheduled trial. Keep the fixed loopback alias inside each worker. Only the trusted relay may contact the daemon. Block direct provider access, daemon controls, credentials and other worker channels. Reject requests on channels without an active trial.

Strip worker-supplied routing and trial headers. Add these headers once per measured request, including client retries and compaction:

| Header | Value | Purpose |
| --- | --- | --- |
| `X-Lattis-Pin-Model` | `gpt-6.3-astra` | Reject a different requested or routed model. |
| `X-Lattis-Pin-Effort` | `medium` | Reject omitted or changed effort. |
| `X-Lattis-Pin-Provider` | `openai` | Restrict candidates to eligible OpenAI accounts in normal priority order. |
| `X-Lattis-Trial` | Active trial UUID | Attribute sends to the recording interval. This ID grants no access. |

The clients still select the model and effort in their request bodies. Pins check those choices. They do not rewrite prompts or select defaults. Preserve native tools, cache keys, errors and streaming. Check that no private headers reach the provider. Use stateless requests with `store: false` and client-side tools. Disable WebSockets, hosted search, background processing and server-side history. Only HTTP Responses supports trial recording.

#### Recording and reconciliation

1. Send `{}` to `POST /control/workloads`. Do not send an account ID. Create one recording interval per scheduled attempt with `POST /control/workloads/{workload_id}/trials`. Supply the agent, version, configuration and lifetime. Map the returned `trial_id` to the schedule. Distinguish the two Sawyer configurations.
2. Keep each trial within one hour and its workload within 24 hours. Allow time for outstanding sends to finish. On exit, timeout or cancellation, block new worker calls first. Wait for outstanding requests and retries before closing the interval with `DELETE /control/workloads/{workload_id}/trials/{trial_id}`. Expect HTTP 204. Closure stops recording, not inference.
3. Export each trial with `lattisd usage export --workload <uuid> --trial <uuid>`. Compare every attempt with the final workload export. Recheck pending attempts for late completions. After expiry, a restart, a lost write or uncertain closure, stop scheduling and preserve incomplete evidence.
4. Update `receipts.py` and `pilot_report.py` for JSONL v1 without a billing field. Check requested and effective model and effort, effective provider and API, and separate upstream evidence. Never infer account identity, subscription coverage or charges from a route. Keep legacy reports reproducible with their original reader.
5. Reconcile relay admissions, native counters, attempt IDs and the final summary. Count each retry or fallback send separately under its request ID. Do not count credential refresh or local failures before a send as inference. Reject missing or duplicate records, unresolved attempts, rejected requests, route drift and incomplete usage.

Recording errors can leave inference running. The runner must stop new admissions on missing evidence. Receipt completeness alone cannot prove that every send was recorded. Compare the mock provider's send log with the export during offline checks.

#### Subscription and limits

A provider pin permits normal credential refresh, retries and fallback between eligible OpenAI accounts. It does not select a subscription or prevent charges. The pilot requires subscription use only. Restrict ordinary session permissions to the intended subscription. Independently check eligibility, quota behavior and exclusion of metered accounts, purchased credits and paid overages. If those conditions cannot be established, keep the pilot paused.

Replace the fixed six-send assumption in `budget.py`. Each eligible candidate can retry. Bound all possible sends and outstanding requests before admission. Enforce the token and cost limits independently of recording. If a bound is unknown, do not dispatch. Stop on quota exhaustion or eligibility changes.

Freeze the rate source, date, currency, unit, thresholds and rates before scoring. Compute API-equivalent estimates per dispatch in integer nanodollars. Select the tier from full input, including cache reads and writes. Round only after aggregation. Estimates are not subscription charges.

#### Offline acceptance before inference

- Pin a compatible daemon build and exporter. Test ordinary traffic, pins alone, recording alone and both together. Check model rewrites, effort changes, account fallback, quota exhaustion, malformed headers and trial isolation with synthetic accounts.
- Exercise concurrent trials, interrupted streams, late completions, recording failures and expiry during retries. Check that missing evidence blocks the next admission. Check that normal traffic stays unmeasured.
- Run all four pinned client configurations through the migrated relay against a mock provider. Check real tool calls, edits, original grading, memory, timing and cleanup. Rebuild the report byte for byte without the daemon. Synthetic wire scenarios alone do not qualify the clients.

### 2. Run a separately approved pilot

Use the eight pinned tasks. Run each configuration once per task: **32 pilot attempts**. Check the release cutoff, authorization, independent limits and stop criteria before live access. Keep pilot scores out of the main report. Use fresh trials for any pilot tasks in the final set.

Check model parity, memory attribution, usage coverage, termination, grader isolation and cache behavior. Compare client counters with gateway receipts, including retries and summaries. Reconcile actual charges separately if available. Estimate total dollars, worker hours and disk space by category. Present those estimates and the proposed cap for approval before the main run. If any measurement fails, repair it before scoring.

### 3. Run paired trials

Use five independent attempts per eligible task and configuration. For `N` tasks, schedule `20 × N` scored attempts. Freeze the manifest, order, seed and analysis code first. Give each task and repetition a block containing all four configurations. Rotate their order with a seeded balanced schedule across blocks. Balance worker assignment and time of day. Use the same task prompt, image, grader, limits and timeout within each block.

Keep normal provider caching enabled. Use equivalent isolated cache namespaces where supported. Start each agent with a fresh home and task environment. A fresh container does not guarantee a cold provider cache. Record observed cache hits. Separate controlled cold and repeat-use results if both are measured. Never reprice cached tokens at the uncached rate.

Keep failures and timeouts in the trial ledger. Do not retry low scores. Log infrastructure exceptions, interrupted requests and any replacement attempts separately. Preserve all spend. Do not publish a partial run as complete. Stop on budget exhaustion, model drift, credential exposure or broken measurement.

## Measurements

| Metric | Definition |
| --- | --- |
| Overall score | Average each task's grader reward over five attempts, then average across tasks. Multiply by 100. For binary tasks this is mean single-attempt success, not best-of-five. Report counts and failure types. Agent errors, timeouts and out-of-memory failures score zero. |
| API-equivalent USD per solve | Divide the sum of separately priced dispatches by successful task attempts. Include failures, retries, summaries and timeouts. Zero solves means undefined. If usage or rates are incomplete, report coverage and a known subtotal only. |
| Billed USD per solve | Report separately only when actual charges reconcile to the configuration. Include all attempts. Missing charges mean unavailable, not zero. Never add reported and estimated costs together. |
| Token spend | Count each upstream attempt once by `attempt_id`. Group retries and fallback sends by `request_id` without discarding them. Input is uncached input plus cache reads and writes. Output includes reasoning. Report total tokens, tokens per task attempt and tokens per solve. Include compaction and helper calls, even when their purpose is unknown. |
| Elapsed time | Use a monotonic clock from agent launch through exit or enforced timeout. Include startup, inference, tools and retries. Record setup, grading and queue time separately. Report median and p95 over all attempts, timeout rate and total agent seconds per solve. |
| Peak memory | Use a fresh Linux cgroup v2 per attempt. Read `memory.peak` in bytes after agent cleanup and before removing the group. Include all agent descendants and tools. Exclude the grader, worker and pre-existing services. Report MiB, median, p95, maximum and OOM events. |
| Tool overhead | Record actual tools, serialized schema bytes, request count, tool calls, tool result bytes and compactions. Compare paired Sawyer configurations. Schema bytes are diagnostic, not billed tokens. |

The cgroup peak includes charged file cache and kernel memory. It is not agent-only RSS. Also sample the agent process RSS at a fixed interval, such as 50 ms. Identify the real agent process rather than its launcher. Label this value as a sampled lower bound. Do not sum individual peak readings. Report whole-task memory separately from agent RSS. Never describe compiler memory as the agent's own footprint.

Check cgroup delegation and `memory.peak` on a disposable worker. Use a known allocation in both a parent and child process. Test a child that outlives its parent. At timeout, terminate the entire group and check that it is empty. Do not substitute a container-wide high-water mark that includes installation or grading.

Report all-attempt distributions first. Also compare time and memory on jointly solved task blocks, with the sample size. Report paired differences with 95% confidence intervals from 10,000 seeded task-level bootstrap samples. Keep all repetitions and configurations together when resampling tasks. Show failures and incomplete billing explicitly. Do not infer a general product ranking from one model or task subset.

## Reproduction and publication

Keep one immutable run directory per campaign. Store raw files outside the checkout. Generate a separate sanitized export for review.

| Planned file | Contents |
| --- | --- |
| `README.md` and runner lockfiles | Clean machine prerequisites, setup, exact commands, offline checks, pilot, full run, resume, reporting and checksums. |
| `manifest.json`, `tasks.jsonl`, `schedule.csv` | Agent and dependency pins, image digests, host and kernel, CPU/RAM, limits, model settings, pricing date, exclusions, seed and trial order. |
| `trials.jsonl` | One row per attempt: run ID, task, repetition, configuration, timestamps, reward, failure code, elapsed milliseconds, memory bytes, usage, billing completeness and artifact hashes. |
| `receipts.jsonl`, `memory.csv` | Pseudonymous trial, request and dispatch IDs, usage quality, route evidence, cache details, timestamps and resource samples. |
| `raw/` (private) | Harbor jobs, grader outputs, trajectories, client events, diagnostic logs and billing reconciliation. Exclude credentials at collection. Do not upload automatically. |
| `summary.json`, `results.csv`, `report.md`, `SHA256SUMS` | Machine-readable aggregates, per-task results, comparisons, confidence intervals, limitations and checksums. |

### Rebuild published results offline

From a clean checkout, regenerate every published number, table and chart from the reviewed numeric export. Include the frozen rates, analysis settings, seeds and checksums. Require no Lattis installation, private ledger, provider account, network access or inference. Check the regenerated results against the repository and website reports.

### Repeat the measurement procedure

Document the Lattis version, isolated setup, client versions, routing pins, recording intervals and receipt export. A fresh run requires Lattis, authorized provider access and independent limits. No alternative live runner is required. Expect live scores to vary. Check that aggregate counts, costs and denominators reconcile with the ledger.

Before publication, review licenses and remove secrets, account identifiers, private paths, task solutions and restricted content. Publish the runner and reviewed data through a repository PR. Generate the website tables from the same versioned `summary.json`. Link the site to the methodology, raw numeric export, checksums and exact repository revision. Do not publish raw conversations or submit results to an external leaderboard automatically.
