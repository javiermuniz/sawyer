# Reviewed filesystem tasks

Use `tasks.py` only for reviewed, single-container Linux tasks. Graders can use public downloads staged by the coordinator. This adapter uses Harbor 0.30.0 `Task` and `Verifier`. It does not launch a Harbor job, build images, or fetch data.

## Freeze the inputs

1. Review the instruction, tests, image contents, and licenses. Exclude unsafe actions, secrets, external services, and tasks that need files outside the workspace to persist.
2. Record `task_digest(task_dir)` after review. Keep the directory immutable. The digest covers relative paths, file types, file contents, and Git executable bits. A digest does not establish safety.
3. Pin the exact task image by repository and SHA-256 digest. For a tagged `docker_image`, supply `image` separately. A `sha256:…` argument uses the repository from `task.toml`. Never resolve the moving tag at trial time.
4. If necessary, prepare a separate offline grader from that image. Pin `verifier_image` by repository digest or local `sha256:…` image ID. Keep dependencies outside `/app` and `/work`. Check that the original `tests/test.sh` works with all inputs before scoring. The adapter does not patch bootstrap commands.
5. Run `inspect_task(task_dir, digest, image, verifier_image)` before scheduling. This checks the local images and returns `TaskSpec`. It does not execute the task. Freeze all pins separately from the task directory.

The adapter accepts `public`, `no-network` and legacy `allow_internet` settings. Legacy `allow_internet = true` requires an explicit image pin. Record the resolved `internet` flag in each task pin. An isolated grader does not imply an offline worker. Task environment variables, MCP servers, Compose, multiple steps, and artifact collection are unsupported.

## Check the execution path before scoring

An empty workspace can fail before the grader tries to execute a submission. A nonempty test report alone cannot show that execution works. For each new grader, run a small working example through the original tests. Check the reason for each failure.

The pinned `path-tracing` and `path-tracing-reverse` graders run static programs inside `chroot`. The grader policy requires rootless Docker and checks the task digest, image pin and base layers. Stage `task.toml`, `instruction.md`, `environment/Dockerfile` and the original `tests/` for these digests. Only these isolated graders receive `SYS_CHROOT`. Workers receive no additional capabilities. Before inference, the runner tests `chroot` in the grader image. If a pin changes, review the new inputs before updating `grader_policy.py`.

Use a synthetic static program that writes a solid red PPM image in the current directory. For `path-tracing`, submit `image.c` and write `reconstructed.ppm` at 2400 × 1800. For `path-tracing-reverse`, submit `mystery.c` and write `image.ppm` at 800 × 600. Both programs must reach the similarity assertion. Only that assertion should fail. If `chroot` reports `Operation not permitted`, stop scoring. Treat the result as a grader error, not a wrong answer.

## Prepare external data and browser tests

A grader can require a public download even if a failed submission never reaches that step. Review the data source and license before use. Download once outside the worker. Pin the bytes for the full comparison. Do not publish the cached archive or test logs.

The `filter-js-from-html` grader requests the HTML Sanitizer Testbed archive by David Wagner. The reviewed revision is `b873b79806e166164533109d1055daac00d4d1d3`. The upstream archive has no separate license file. The commands below fetch the URL from the original test. If the branch changes, stop before scoring. Do not replace the checksum without a new review.

```sh
mkdir -p .local
curl --proto '=https' --proto-redir '=https' --fail --location --max-filesize 16777216 \
  https://github.com/davidwagner/html-sanitizer-testbed/archive/refs/heads/master.zip \
  -o .local/html-fixture.zip
echo '2d6b6599de34df3ebfc76cdbc9f530cb12afcf4cf397f754b077534d0089d287  .local/html-fixture.zip' | sha256sum -c -
```

Only this grader gets a Python startup hook. It maps the exact `urlretrieve` request to the checked archive. Other URLs are unchanged. The browser and the submission have no external network access. Chromium exits with ChromeDriver. The grader uses an init process and a 256-process limit so a closing browser can overlap the next one.

For a smoke test, have a synthetic `filter.py` replace each file with `blank`. Expect 28 browser results and a failed clean HTML comparison. A missing browser result is a grader error. Do not accept a pass from a browser timeout.

The original grader adds files to browser batches only when the submitted filter exits successfully. If it cannot import a module, the batch count can be zero. The grader runs the filter under `uvx`. Packages installed in the worker's system Python are not necessarily visible there. Keep the original zero only if the clean HTML test records the import failure in `filter.py`. Never accept a passing grade from zero batches.

## Check distributed tests

A CPU quota does not restrict library thread counts. The `torch-pipeline-parallelism` grader uses one thread each for OpenMP, OpenBLAS and MKL. The original process limit remains in effect. Use a stub that raises a distinct assertion when called. Check that both process counts reach that assertion without a thread creation error. Do not change worker settings.

## Callback contract

```python
reward = await run_task(task_dir, out, digest, solve, image=image, verifier_image=verifier_image)
```

The trusted coordinator implements `async def solve(spec)` and owns worker cleanup, including cancellation. It must enforce isolation **before** launch. Use the exact `spec.image`, `spec.workdir`, and `spec.instruction` from Harbor. Apply `spec.cpus`, `spec.memory_mb`, and `spec.timeout_ms`. `spec.storage_mb` records the requested storage. This adapter does not enforce a Docker disk quota.

Use a fresh worker for each attempt. If `spec.internet` is true, create a separate rootless Docker bridge with `task_network(True)`. Otherwise use `task_network(False)` to select `none`. Pass the network to `endpoint`. The worker shares only the relay's network namespace. Use Docker's default worker capabilities and a writable container layer for `/tmp` and the home directory. Do not expose host credentials, tests, solutions, or writable host paths. Keep the workspace in the container layer. Return the stopped container name. Remove it only after `run_task` finishes or raises.

The grader replaces `/work`, `/workspace` or `/app` with the worker tree, including deletions. For `/app/personal-site`, it copies all of `/app`. Files elsewhere do not transfer. The adapter rejects links and special files. The workspace archive limit follows `storage_mb` in MiB, or 10 GiB if absent. The verifier archive limit is 8 MiB.

## Replace a failed environment

Before scoring, test the required operations in a disposable worker. For example, test a package installation in an image without a video decoder. Discard this worker. Do not stage its installed tools in a scored worker.

If an environment error invalidates a result, preserve its measurements separately. Record the affected positions, cause and change before rerunning. Use the original image, task, prompt, model settings and deadlines. Start a fresh client and recording interval. Never attach prior answers, traces, test output or diagnostic notes. Use the replacement result even if it is worse. Report results from mixed environments separately from a uniform clean run.

Harbor uploads the original tests into a fresh grader with no network or host mounts. The grader writes private logs under `out/verifier`, which must not exist before the trial. Only binary rewards are supported. For `--ctrf` tests, a zero reward requires a nonempty `results.tests` array in `ctrf.json`. Treat exceptions as infrastructure failures, not zero rewards.

## Offline checks

With the pinned Ubuntu image already installed, run:

```sh
CHECK_DOCKER=1 HARBOR_TELEMETRY=0 LITELLM_LOCAL_MODEL_COST_MAP=True .venv/bin/python -m unittest -v test_tasks
```

These checks use shell commands instead of agents. They do not need a provider or a task dataset.
