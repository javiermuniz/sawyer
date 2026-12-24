# Sawyer, Pi and Codex on GPT-6.3 Astra

Status: the [offline checks](README.md) cover four client configurations, synthetic grants, isolated edits, grading and report replay. The [pilot](pilot.json) pins eight task images. The 32 pilot trials require separate authorization. There are no paid results.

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
- Use the same metered OpenAI account, HTTP Responses API, default service tier and `gpt-6.3-astra` model for every configuration. Require explicit `medium` reasoning on every call. Check the actual tool definitions in an isolated mock test. Record the returned model and run window. Do not claim a dated snapshot without evidence. Stop on model drift, unsupported settings or silent fallback. Do not mix subscriptions and metered API calls.

## Execution plan

### 1. Build and test offline

Create a locked runner, adapters, usage collector, grading export and report generator. Run synthetic tasks against a loopback fixture without credentials. Exercise successful runs, wrong answers, timeouts, out-of-memory errors, missing usage, streaming retries, compaction and child cleanup.

Use Sawyer's noninteractive `--mode json --no-session --no-context-files --no-skills --no-code-mode --thinking medium` with an explicit `--tools` list. Pass the task unchanged through the adapter. Keep the native system prompts. Record all effective options, including turn limits, sandbox settings, context limits and compaction policies. Disable optional plugins, personal settings, external integrations and unrelated network tools. Check that no configuration can access the grader or another trial.

Use fresh isolated Linux workers with identical hardware and resource limits. Preinstall the clients outside the timed interval. Start with one active trial per worker. Keep the billing collector, Harbor and grader outside the measured group. Do not expose provider keys to tools. Use a restricted inference relay with trial-scoped access, no response cache and no prompt rewriting. Test that it preserves streaming, cache controls and usage fields. Keep credentials outside task images and logs.

### Gateway and receipt checks before the pilot

The benchmark coordinator owns a dedicated Lattis instance and private data directory. Never use a shared desktop session. Use a metered API account without model rewrites, alternative providers or account fallback. Keep the gateway outside the client cgroup. Restrict worker access to its trial endpoint only. A loopback address alone does not isolate workers.

1. Create a workload for the pinned account. Issue a separate inference grant for each scheduled trial. Map its opaque trial ID to the task, repetition, agent version and configuration. Use distinct configuration IDs for both Sawyer arms.
2. Keep grants out of arguments, logs, client events, manifests and container metadata. Use a private per-worker endpoint. Check the captured artifacts for synthetic grant markers before authorizing real credentials.
3. Use stateless HTTP Responses from the first request, with `store: false` and client-side tools. Disable WebSockets, hosted search, background processing and server-side conversation history. Preserve native prompts and cache keys. Check compaction behavior on long mock tasks.
4. Revoke the grant on success, failure, timeout or cancellation. Acknowledge outstanding dispatches separately. Recheck pending receipts after revocation. A lost control response, expired grant or gateway restart does not prove completion.
5. Check the final export against the scheduled IDs, versions and configurations. Require a complete set of finalized trials. Reject truncated records, duplicate dispatch IDs, rejected routes and mismatched counts. Preserve incomplete runs as evidence.
6. Check requested and effective model and effort for every dispatch. Check the effective provider, API and billing type. Record upstream evidence separately. A complete token record does not prove a matching route. Stop on contradictions or insufficient evidence for the comparison.
7. Freeze the rate source, effective date, currency, unit, thresholds and rates before scoring. Price each dispatch separately with integer arithmetic. Select the tier from the full input, including cache reads and writes. Round only after aggregation. Check both sides of each threshold.

A grant limits access and duration, not dollars. Enforce the approved spending cap independently, including outstanding requests. Split long campaigns into workloads that fit the gateway lifetime. Never extend one task by silently issuing a second grant.

### 2. Run a separately approved pilot

Select eight representative tasks by category and expected duration before the run. Run each configuration once per task: **32 pilot attempts**. Set a hard dollar limit, token limit and stop criteria before live access. Keep pilot scores out of the main report. Use fresh trials for any pilot tasks in the final set.

Check model parity, memory attribution, usage coverage, termination, grader isolation and cache behavior. Compare client counters with gateway receipts, including retries and summaries. Reconcile actual charges separately if available. Estimate total dollars, worker hours and disk space by category. Present those estimates and the proposed cap for approval before the main run. If any measurement fails, repair it before scoring.

### 3. Run paired trials

Use five independent attempts per eligible task and configuration. For `N` tasks, schedule `20 × N` scored attempts. Freeze the manifest, order, seed and analysis code first. Give each task and repetition a block containing all four configurations. Rotate their order with a seeded balanced schedule across blocks. Balance worker assignment and time of day. Use the same task prompt, image, grader, limits and timeout within each block.

Keep normal provider caching enabled. Use equivalent isolated cache namespaces where supported. Start each agent with a fresh home and task environment. A fresh container does not guarantee a cold provider cache. Record observed cache hits. Separate controlled cold and repeat-use results if both are measured. Never reprice cached tokens at the uncached rate.

Keep failures and timeouts in the trial ledger. Do not retry low scores. Log infrastructure exceptions, interrupted requests and any replacement attempts separately. Preserve all spend. Do not publish a partial run as complete. Stop on budget exhaustion, model drift, credential exposure or broken measurement.

## Measurements

| Metric | Definition |
| --- | --- |
| Overall score | Average each task's grader reward over five attempts, then average across tasks. Multiply by 100. For binary tasks this is mean single-attempt success, not best-of-five. Report counts and failure types. Agent errors, timeouts and out-of-memory failures score zero. |
| Estimated API USD per solve | Divide the sum of separately priced dispatches by successful task attempts. Include failures, retries, summaries and timeouts. Zero solves means undefined. If usage or rates are incomplete, report coverage and a known subtotal only. |
| Billed USD per solve | Report separately only when actual charges reconcile to the configuration. Include all attempts. Missing charges mean unavailable, not zero. Never add reported and estimated costs together. |
| Token spend | Count each upstream attempt once by `attempt_id`. Group retries by `request_id` without discarding them. Input is uncached input plus cache reads and writes. Output includes reasoning. Report total tokens, tokens per task attempt and tokens per solve. Include compaction and helper calls, even when their purpose is unknown. |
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
| `requests.jsonl`, `memory.csv` | Pseudonymous trial, request and dispatch IDs, usage quality, route evidence, cache details, timestamps and resource samples. |
| `raw/` (private) | Harbor jobs, grader outputs, trajectories, client events, diagnostic logs and billing reconciliation. Exclude credentials at collection. Do not upload automatically. |
| `summary.json`, `results.csv`, `report.md`, `SHA256SUMS` | Machine-readable aggregates, per-task results, comparisons, confidence intervals, limitations and checksums. |

### Rebuild published results offline

From a clean checkout, regenerate every published number, table and chart from the reviewed numeric export. Include the frozen rates, analysis settings, seeds and checksums. Require no Lattis installation, private ledger, provider account, network access or inference. Check the regenerated results against the repository and website reports.

### Repeat the measurement procedure

Document the Lattis version, isolated setup, client pins, grant lifecycle and receipt export used for the measurements. A fresh run requires Lattis, a separately authorized metered account and an approved budget. No alternative live runner is required. Expect live scores to vary. Check that aggregate counts, costs and denominators reconcile with the ledger.

Before publication, review licenses and remove secrets, account identifiers, private paths, task solutions and restricted content. Publish the runner and reviewed data through a repository PR. Generate the website tables from the same versioned `summary.json`. Link the site to the methodology, raw numeric export, checksums and exact repository revision. Do not publish raw conversations or submit results to an external leaderboard automatically.
