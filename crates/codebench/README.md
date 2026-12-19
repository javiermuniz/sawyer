# sawyer-codebench

`sawyer-codebench` compares Sawyer code mode with direct tool calls. It runs each task two times: one time with code mode off and one time with code mode on. A deterministic check grades each run. No model grades a run.

The benchmark uses a live model, so CI does not run it. CI runs only the tests of the harness. Those tests use a loopback provider.

## Run the benchmark

Build the two binaries from the repository root:

```bash
cargo build --release -p sawyer-cli -p sawyer-codebench
```

Run the tasks of the groups `short`, `long`, and `scaling` with the two arms:

```bash
target/release/sawyer-codebench -- --direct-provider
```

The options after `--` go to `sawyer` for each run. Use them to select the model. The harness has no provider of its own:

- `-- --direct-provider` uses `providerProfile` from your user settings.
- `-- --model-catalog-url <URL> --model <ID>` uses a model catalog.
- With no options, `sawyer` uses `SAWYER_MODEL_CATALOG_URL` and `defaultModel`.

Add other `sawyer` options there too, for example `--thinking off` or `--temperature 0`. The two arms get the same options.

To record a baseline with code mode off:

```bash
target/release/sawyer-codebench --code-mode off -- --direct-provider
```

If `sawyer --help` does not list both code mode flags and `exec` under `--code-mode`, only this arm can run.

### Options

| Option | Default | Function |
| --- | --- | --- |
| `--sawyer <PATH>` | `sawyer` next to `sawyer-codebench`, else `sawyer` on the `PATH` | The binary to measure. A relative path is relative to the current directory. |
| `--code-mode <ARM>` | `both` | The arms to run: `off`, `on`, or `both`. |
| `--group <CSV>` | `short`, `long`, and `scaling` | Run only these groups: `short`, `long`, `scaling`, or `shell`. |
| `--task <CSV>` | the tasks of the default groups | Run only these task ids. |
| `--repeat <N>` | `1` | The number of runs of each task and arm. |
| `--tools <CSV>` | `read,ls,find,grep` | The direct tools of the two arms. |
| `--timeout <SECONDS>` | `600` | The time limit of one run. |
| `--out <DIR>` | `target/codebench/run-<unix time>` | The output directory. |
| `--list` | | Print the task ids of all groups and stop. |

The group `shell` runs only when `--group` or `--task` selects it. See "The shell group" below.

A model gives different replies to the same prompt. Use `--repeat 3` or more before you compare the arms.

## Output

The harness writes two files into the output directory. It does not write over the results of an earlier benchmark.

`results.jsonl` has one JSON object on each line, one for each run:

| Field | Content |
| --- | --- |
| `task`, `group`, `items` | The task id, its group, and the item count of a scaling task. |
| `code_mode`, `repetition` | The arm and the run number. |
| `success` | `true` if the run passed its check. |
| `failure` | The reason for a failed run. See the failure codes below. |
| `answer`, `expected` | The answer of the model and the expected answer. |
| `input_tokens` | All input tokens of the run, with the cache tokens. |
| `cache_read_tokens`, `cache_write_tokens` | The parts of `input_tokens` that the provider read from its cache and wrote to its cache. |
| `output_tokens` | All output tokens of the run. |
| `model_requests` | The number of model requests that gave an assistant message. |
| `retries` | The number of requests that Sawyer sent again after a provider error. |
| `tool_calls` | The number of calls of each tool that the model made. A call from a script is not in this count. |
| `wall_time_ms` | The time from the start of `sawyer` to its end. It includes the request for the model list. |
| `model`, `tools`, `sawyer_version` | The model id that the run reported, the direct tools, and the version of the binary. |
| `exit_code`, `error` | The exit status of `sawyer` and the first error text of the run. |

The failure codes:

| Code | Meaning |
| --- | --- |
| `no_exec` | Code mode was on, but `sawyer` could not add `exec`. The run used only the direct tools, so it is not a code mode result. Put a tool that a script can call in `--tools`: `read`, `grep`, `find`, `ls`, `edit`, or `write`. |
| `timeout` | The run went above the time limit. |
| `sawyer_failed` | `sawyer` exited with an error. |
| `max_turns` | The run stopped at the `--max-turns` limit of `sawyer`. |
| `no_agent_end` | The events of the run stopped before the last event. |
| `no_answer` | The final message has no `ANSWER:` line. |
| `wrong_answer` | The answer is not the expected value. |
| `workspace_changed` | The workspace is not in the expected state. |

`summary.md` has a table with one row for each group and arm. The scaling group has one row for each item count and arm. The harness also prints this table.

Some local servers report no token usage. Then the token columns show `n/a`.

## How one run works

1. The harness makes a new temporary directory and writes the fixture of the task into it.
2. The harness starts `sawyer --mode json` in that directory with the task prompt.
3. The harness reads the JSON events of the run: the token usage of each assistant message, the tool calls, and the final message.
4. The oracle of the task checks the final answer and the final workspace.

The two arms get the same arguments but for one flag: `--no-code-mode` or `--code-mode`. The tool list names `exec` in the two arms. With code mode off, that name selects no tool.

Each run also gets `--no-session`, `--no-context-files`, and `--no-skills`. Thus your sessions, context files, and skills do not change a run. Your user settings still apply, for example `defaultThinkingLevel`.

The default tools are the read-only tools that a script can call. `bash` is not in the list, because a shell loop is a second way to write a script. To measure a different tool set, pass `--tools`. More tools do not change the task list.

## Tasks

Each task asks one question about its fixture. The prompt tells the model to end with a line `ANSWER: <value>`. The check reads the last such line of the final message.

| Group | Task | What the model must do |
| --- | --- | --- |
| short | `short-read-value` | Read one value from one file. |
| short | `short-grep-definition` | Find the file that defines a function. |
| short | `short-find-count` | Count the files with one extension in a directory tree. |
| short | `short-ls-read` | Find the one file of a directory and read a value from it. |
| long | `long-pointer-chain` | Follow a chain of 13 files. Each file names the next file. |
| long | `long-team-tickets` | Join 12 tickets to people and people to teams. |
| long | `long-import-graph` | Count the modules that one module reaches through imports. |
| scaling | `scaling-reorder-005` to `scaling-reorder-200` | Apply one rule to 5, 20, 50, 100, or 200 item files, and count the matches. |
| shell | `shell-line-count` | Count the lines of about 40 `.log` files in a directory tree. Other files are decoys. |
| shell | `shell-top-value` | Find the user with the most status 500 requests in a log of 10,470 lines. |
| shell | `shell-git-history` | Count the commits of one author that changed one directory, in a git repository with 28 commits. |
| shell | `shell-test-command` | Run a test command with 24 tests and exit code 1, and count the failed tests. |
| shell | `shell-json-join` | Read a JSON list, run one check script for each of 11 selected services, and count the results above a limit. |
| shell | `shell-hostile-names` | Count the lines of 10 listed files. Their names hold `;`, `$(...)`, backticks, quotes, and spaces. |

A fixture depends only on the task id. Each run of a task gets the same files and the same expected answer. The fixtures have decoys: a second file with the same key, callers of the function, files with other extensions, and chains that end in other codes.

A script has a limit of 200 tool calls. Thus one script cannot read each file of the 200-item task with one call for each file.

### Background command benchmark

On Linux, build the CLI with `cargo build -p sawyer-cli`. Run `python3 -B crates/codebench/background.py target/debug/sawyer` from the repository root. Use `--yield-ms 200` for a short run. The default is 15 seconds.

This benchmark uses the terminal because the one-shot JSON runner has no background jobs. A local scripted provider requests a slow command and an independent command in separate rounds. It compares foreground execution, explicit handoff with `wait`, timed handoff with `wait`, and timed handoff with a completion notice. It checks one launch, the result, and the request count. The report gives elapsed seconds, provider requests, and request bytes. It does not measure model decisions, tokens, or billing.

### The shell group

One shell command or a short pipeline gives the answer of each task in the group `shell`. The group measures code mode when the model also has `bash`.

The tasks need the tool `bash`, so the group does not run by default. Select it, and add `bash` to the tools:

```bash
target/release/sawyer-codebench --group shell --tools read,ls,find,grep,bash -- --direct-provider
```

The harness stops with an error if a selected shell task has no `bash`.

- The two arms have `bash` as a direct tool. A script cannot call `bash`: the script API never has it.
- The group needs Unix with `sh` and `git` on the `PATH`. The fixture of `shell-git-history` runs `git`, and other fixtures have `sh` scripts. The harness checks `git` before the first run.
- In `shell-hostile-names`, a command that holds a file name with no quotes makes a file `INJECTED-<n>`. The answer check comes first. Thus such a run has the code `workspace_changed` only if its answer is correct. With a wrong answer, it has the code `wrong_answer`.

### Checks

The check of a task has two parts:

- **Answer:** the value after `ANSWER:` must be the expected number, path, or text. Markdown marks around the value, the marks `<` and `>`, and one full stop after the value do not matter.
- **Workspace state:** each task must leave the workspace as the fixture made it. For `shell-git-history`, the check does not read the `.git` directory, because a `git` command that only reads can write there.

A run fails if `sawyer` exits with an error, goes above the time limit, or stops at its turn limit, even if the answer is correct.

### Add a task

1. Add a builder function to `src/tasks.rs`. It writes the fixture files and returns the question and the expected answer.
2. Add the task to `tasks::all`.
3. Add a reference solver for the task to `src/tasks/tests.rs`. The solver reads only the fixture files. The tests compare its answer with the oracle.

A task that needs a tool outside the default tools goes into a group with that tool in `Group::extra_tool`, as the group `shell` does.

A task for the write tools needs a check of the files after the run. Add a variant to `StateCheck` in `src/oracle.rs`, for example a list of files with their expected text. `Oracle::check` gets the workspace path, so the new variant can read the files. Then pass the write tools with `--tools`.

## Tests

```bash
cargo test -p sawyer-codebench
cargo test -p sawyer-cli --test code_mode_benchmark
```

The first command tests the fixtures, the oracles, the event reader, and the summary. The second command runs the harness with the real `sawyer` binary and a loopback provider.

## Scope

This harness measures code mode on small local tasks. The event reader in `src/runner.rs` counts tokens and requests from Sawyer's JSON output. The harness does not grade full projects in isolated containers.
