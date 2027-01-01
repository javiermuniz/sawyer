# Sawyer reference

Sawyer is a standalone coding agent written in Rust. It runs in the terminal, in non-interactive scripts, and in ACP editors.

## Workspace layout

```text
sawyer/
  Cargo.toml            # standalone Cargo workspace
  crates/
    ai/                 # model provider clients and streaming parsers
    agent/              # session composition, compaction, and agent loop
    cli/                # the `sawyer` binary and CLI run modes
    codebench/          # code mode benchmark harness (not in CI)
    codemode/           # code mode: the `exec` tool and its script engine
    gitdir/             # git directory helpers
    membench/           # session memory benchmarks
    skills/             # Agent Skills discovery and prompt loading
    subagents/          # background and worktree subagents
    tools/              # built-in shell, file, search, and user tools
  docs/
    ACP.md              # Editor setup and host API
  specs/
    agent-runtime/      # Quint formal specifications for Sawyer policies
```

## Build

Run these commands from the `sawyer/` directory:

```bash
cargo build
cargo run --bin sawyer -- --version
cargo run --bin sawyer -- --help
```

## Configure a model provider

Run `sawyer login` in a terminal to choose a standalone account. Use only trusted working directories. Tools run with your permissions.

```sh
sawyer auth status
sawyer --list-models
sawyer auth model MODEL_ID
sawyer --no-tools -p "Say hello"
```

The local ChatGPT preview uses your plan. OpenRouter, OpenAI API, and Anthropic keys use separate billing. See [accounts and live checks](accounts.md), [tool trust](tool-trust.md), and [privacy](privacy.md).

### Existing custom profiles

For a fixed model, add `providerProfile` to `~/.sawyer/settings.json` or `$SAWYER_CONFIG_DIR/settings.json`. The profile configures one model. Supported protocols are `openai-completions`, `openai-responses`, and `anthropic-messages`.

```json
{
  "providerProfile": {
    "api": "openai-completions",
    "baseUrl": "http://127.0.0.1:8080/v1",
    "model": "local-model",
    "contextWindow": 32768,
    "maxTokens": 4096
  }
}
```

The `--api` flag overrides the protocol for the full run, including model changes in the TUI. Without `--api`, Sawyer uses the selected model's catalog hint or the profile `api` field. If neither field sets a protocol, Sawyer uses `defaultApi` from settings. Without a default, interactive mode asks for a protocol. Headless modes fail and ask for `--api`.

Run `sawyer --direct-provider --list-models` to check the profile. Run `sawyer --direct-provider -p "Hello"` to send a prompt. To authenticate requests, add `"apiKeyEnv": "MY_PROVIDER_API_KEY"` to `providerProfile` and export that environment variable. Plain HTTP sends the bearer token without encryption. Use HTTPS on untrusted networks.

Sawyer removes the named key variable from child command environments. Child commands still run with your operating-system permissions. The HTTP client uses your system proxy settings. A proxy on plain HTTP can read the bearer token.

If a direct request fails, Sawyer reports the HTTP status and detects context overflow to compact and retry. Sawyer omits provider error bodies because they can contain credentials. Check the provider logs for setup errors, for example an unknown model name.

For `openai-completions`, Sawyer sends requests to `/v1/chat/completions` under the configured origin or path prefix. `baseUrl` accepts one optional trailing `/v1`. Requests use the `system` role and `max_tokens`.

### Model catalog and host integration

To load models from an external catalog service, pass `--model-catalog-url` or set `SAWYER_MODEL_CATALOG_URL`.

```bash
sawyer --model-catalog-url http://127.0.0.1:8080/agent/model-catalog --list-models
```

An explicit CLI flag takes precedence over environment variables. Without a flag, Sawyer checks `SAWYER_MODEL_CATALOG_URL`, then `providerProfile`, then the selected standalone account. A managed run never selects a standalone account. If the selected source fails, startup stops.

A host can set `SAWYER_ASK_EVENTS_URL` to an HTTP endpoint to observe interactive and ACP user questions in catalog mode. Choose a trusted endpoint. Sawyer sends the questions and working directory without an authentication header. Delivery is best effort, and answers still come from the terminal or ACP client.

To add required MCP servers, pass `--mcp-config <PATH>` or use [ACP `mcpServers`](ACP.md#mcp-servers). Model selection does not enable any MCP servers.

### Optional launcher servers

A trusted launcher can set `SAWYER_MCP_CONFIG` to a JSON string. Use the same HTTP entries as `--mcp-config`.
Only the launcher can add `policies`. Each key must match a server in this configuration.

```json
{
  "mcpServers": {
    "workspace": {
      "type": "http",
      "url": "http://127.0.0.1:8080/mcp",
      "headers": {"Authorization": "Bearer ${WORKSPACE_TOKEN}"}
    }
  },
  "policies": {
    "workspace": {
      "planTools": ["lookup"],
      "childTools": ["lookup"],
      "explicitChildTools": ["inspect_index"],
      "surfaceTools": ["preview"],
      "excludeTools": ["admin"],
      "toolTimeoutSeconds": {"lookup": 30}
    }
  }
}
```

Sawyer discovers these servers in parallel. Each server has one second to initialize and return `tools/list`.
If discovery fails, Sawyer reports the server name and continues. Invalid configuration or a duplicate tool name stops the launch.
The list is a snapshot for the run. A policy never creates a tool. The server supplies the names, descriptions and schemas.

- `planTools` permits named tools in Plan mode. Grant this only to trusted read-only tools.
- `childTools` permits named tools for children. Children without a `tools` list inherit these tools.
- `explicitChildTools` permits additional tools only when the child names them in `tools`. Neither list overrides exclusions or parent restrictions.
- `surfaceTools` permits successful results to send display events. These tools require `SAWYER_CANVAS_OSC=1`.
- `excludeTools` removes tools before registration. `toolTimeoutSeconds` overrides individual call limits in seconds, from 1 to 86400.

All policy lists default to empty. The script API does not expose launcher tools.
Tools from `--mcp-config` files and ACP descriptors are unavailable in Plan mode. A grant for another server cannot change this.
`SAWYER_MCP_TOKEN_ENV` still names the credential for context and message delivery. It does not configure MCP discovery.

## CLI modes

Sawyer supports four run modes:

- **Interactive (`-i`, `--interactive`):** Opens the terminal UI. This is the default when stdin is a terminal and no prompt is given.
- **Print (`-p`, `--print`, `--mode print`):** Runs one prompt and prints the assistant output. This is the default when you pass a prompt or piped input.
- **JSON (`--json`, `--mode json`):** Runs one prompt and writes newline-delimited JSON events to stdout.
- **Editor (`sawyer acp`):** Serves ACP v1 over stdio. See [editor setup and host API](ACP.md).

Pass `@FILE` arguments before `--` to attach text files or images to the first prompt. Piped stdin is combined with the prompt argument.

Use `--` before a prompt that starts with a dash. Each argument after `--` is literal prompt text:

```sh
sawyer --mode json -- '- Summarize the changes'
```

## Updates

A standalone install can update itself:

```sh
sawyer update --check
sawyer update
```

- **`sawyer update --check`:** Reports whether a newer stable release exists. It does not change the installation. It records the result in `update-check.json` in the Sawyer configuration directory for the startup notice.
- **`sawyer update`:** Downloads the latest stable release, checks it, and replaces the executable. See [installation](installation.md) for the checks on each platform.

The command refuses Homebrew, WinGet, Cargo, bundled apps, managed host sessions, system packages, and source checkouts. Use the owner of that copy to update it.

In interactive mode, a standalone install checks for a newer release once every 24 hours and shows a notice at startup. Sawyer never replaces the executable automatically. To disable the check, set `SAWYER_NO_UPDATE_CHECK=1` or `"checkForUpdates": false` in settings.

## Typing during startup

In a new interactive session, you can start typing while Sawyer opens the session and discovers tools. If startup takes more than 100 ms, the editor shows a startup message. An early `Enter` keeps your draft. It does not queue a request or run a command. When the session is ready, press `Enter` again to send the draft.

If startup fails, Sawyer leaves the visible draft on the terminal for copying. Sawyer does not save or send that draft.

The editor waits for the model catalog and terminal checks. A startup protocol choice, an initial prompt, `--no-session`, or a session selection uses the normal startup sequence. Hosts must still wait for the `idle` state, not the first terminal frame.

## Interactive colors

Set `"theme": "light"` in `~/.sawyer/settings.json` (or `$SAWYER_CONFIG_DIR/settings.json`). A project's `.sawyer/settings.json` overrides the global setting.

- `dark` (default) uses truecolor backgrounds for dark terminals.
- `light` adjusts backgrounds, diffs, and syntax highlighting for light terminals.
- `ansi` keeps the terminal's own background and disables tinted fills.

Run `SAWYER_THEME=ansi sawyer -i` to override both files for one session. An unrecognized preset triggers a startup warning and falls back to `dark`.

## Default behavior

By default, Sawyer uses `read`, `write`, `edit`, and `bash` for local work. It uses Bash to list directories and search files.
Plan mode, `--read-only-bash`, and sessions without Bash keep the permitted `ls`, `find`, and `grep` tools.
The `Explore` and `Plan` subagents also keep these tools. Questions, delegation, jobs, and integrations have separate controls.

To select native search explicitly, use `--tools read,ls,find,grep` for file inspection without a shell.
An explicit `--tools` list replaces the default selection. `--exclude-tools` applies in both modes.
For scripts that need native search, include the search tools and `exec` in the explicit list.

Sawyer uses the former intermediate behavior by default. This change does not affect CLI run modes or custom system prompts.

Remove `--expertise` from scripts. Sawyer no longer accepts this flag. Sawyer ignores `SAWYER_EXPERTISE` and the `expertise` key in existing settings files. You do not need to edit those files.

## Subagents and skills

Sawyer discovers Agent Skills (`SKILL.md` directories) from `~/.sawyer/skills`, `~/.agents/skills`, `.sawyer/skills`, and `.agents/skills`. Pass `--skill <PATH>` to load an extra skill, or `--no-skills` to skip automatic discovery. Sawyer includes only each skill's name, description, and path in the system prompt. The model reads `SKILL.md` on demand.

If a project ancestor and the global settings specify the same skill directory with the same rules, Sawyer scans it once. The project entry keeps its priority. This does not change explicit `--skill` arguments.

Sawyer supports built-in subagents and custom Markdown subagent definitions in `.sawyer/agents/*.md`. The `agent` tool always runs asynchronously with persisted child sessions. Parallel `agent` calls from one turn batch their completions into one notification. A subagent can also use `isolation: "worktree"` to work in an isolated git worktree.

## Background jobs

Sawyer tools run with one of three lifecycle behaviors:

- **Async (default):** `bash`, `read_only_bash`, `ask_user`, and MCP tools. When called synchronously, the tool blocks until `--job-timeout` (default 30 seconds). If it is still running at that limit, the runtime moves it to the background and returns a job ID. With `run_in_background: true`, it starts in the background immediately.
- **AlwaysAsync:** `agent`. It always starts in the background immediately without `run_in_background`.
- **Sync:** `read`, `write`, `edit`, `ls`, `find`, `grep`, `exec`, `present_plan`, and `steer_subagent`. Sync tools block until they finish or hit their timeout. `exec` keeps its own script timeout.

Pass `--job-timeout <SECS>` or set `"jobTimeoutSeconds"` in settings to change the foreground time limit. During a foreground async call in the terminal, press `Ctrl+B` to move it to the background manually. If several commands run, the shortcut selects the most recent eligible command.

When `ask_user` moves to the background or starts with `run_in_background: true`, the question stays visible in the UI. The agent can continue independent work until you answer.

- `/tasks` lists running jobs and subagents. The footer shows the number of running jobs.
- `/tasks <id>` shows the output tail or subagent result.
- `/tasks stop <id>` requests cancellation. Stopping the foreground turn does not cancel jobs already in the background.

`manage_job` accepts `list`, `status`, `output`, and `cancel`. Supply `job_id` except for `list`. Use `tail_lines` for output. Cancellation waits at most five seconds for an exit. The output tail and automatic completion notice use the Bash limits of 2,000 lines and 50 KB. There is no full log file.

When a job finishes, Sawyer delivers its output automatically. In the terminal, a completed job can resume an idle agent. A terminal result from `output` or `cancel` consumes a pending notice. A status check does not. Stop suppresses automatic restart for current jobs. [ACP](ACP.md#background-jobs) delivers grouped `agent` completions inside `session/prompt` and holds other idle job results for the next prompt.

A session has four background slots. Excess jobs queue until a slot opens. Sawyer retains up to 32 reported jobs in memory. Commands share the working directory. Avoid concurrent changes to the same files. Use a command that stays in the foreground of its shell, without `&`.

In print and JSON modes, Sawyer drains active background jobs before exiting. On exit or session reset, Sawyer requests cancellation and waits briefly for active jobs. A crash can leave processes running. On reopen, Sawyer recovers finished `agent` children and reports unfinished jobs as interrupted with an unknown outcome. Check the workspace before retrying.

If you select tools explicitly, include `manage_job` alongside async tools such as `bash` or `agent`. Plan mode, child agents, and `exec` scripts do not start background shell jobs.

## Code mode (experimental)

In code mode, the model gets one more tool, `exec`. The model writes a short JavaScript script that calls Sawyer tools as async functions, for example `await tools.read({ path })`. The script runs in an embedded QuickJS sandbox in the Sawyer process. Only the script result goes back into the model context: the value of the last expression and the `console.log` output.

Code mode is off by default. To turn it on, pass `--code-mode` or set `"codeMode": true` in `~/.sawyer/settings.json`. `--no-code-mode` overrides the setting. With code mode off, the tool list and the system prompt do not change.

- **Tools in scripts:** `read`, `grep`, `find`, `ls`, `edit`, `write`, and the tools of the configured MCP servers. A script has only the ones in the current tool selection. A script never has `exec`, `bash`, `ask_user`, or the tools for sub-agents. All direct tools stay available.
- **Writes:** a call to `write` or `edit` runs alone. It waits for the calls that run, and no other call starts until it ends. If two scripts run at the same time, a `write` of one script also waits while the other script is at work.
- **MCP tools:** a script calls a tool of a configured MCP server on the global `mcp` object: `await mcp.github.create_issue({ title })`. Each server is one object with the name of the configuration, and each tool is one function with the name that the server gives. Sawyer changes no name. For a name that is not an identifier, use bracket access: `mcp["my-server"]["create-issue"](args)`. Thus `my-server` and `my_server` are two different servers. A script gets no header, token, or address of a server: Sawyer makes the call, and the script gets only the text of the result.
- **Selection of the script tools:** `"codeModeTools": { "exclude": ["write", "github.*", "linear.create_issue"] }` in a settings file removes tools from scripts. An entry is the name of a tool, `<server>.*` for each tool of a server, or `<server>.<tool>`. An entry with no period removes the tool with that name: a native tool, and the tool with that name of each server. An entry that matches no tool gives no error. The setting only removes tools. Sawyer removes each tool that the global file or the project file excludes: the two lists apply together, so a project file cannot give back a tool. The direct tools do not change.
- **Size of the MCP declarations:** the description of `exec` has a TypeScript declaration of each MCP tool. The limit for these declarations is `codeModeLimits.mcpApiKb`. Above the limit, the declarations lose the description of each property, and they keep the types. If they are still above the limit, whole servers stay out of the script API, in the order of the configuration, and the description names them. The model can call the tools of such a server directly. The value 0 gives scripts no MCP tool. A 0 in the global file stays: the project file cannot give these tools back. Each other value of the project file replaces the value of the global file.
- **Script end:** When a script ends, no new tool starts. `exec` waits for running MCP calls within the remaining script time. Only the time limit and cancellation can abort a running MCP call. The wait also applies after an exception, the call limit, the memory limit, or an engine failure. An approval alone does not delay the result. Use `await` when the script needs the answer.
- **Unknown result:** If a timeout or cancellation interrupts an MCP call, the server can still perform the work. An error after `write` or `edit` opens a file can leave partial content. Sawyer stops the run at an unknown result. Print mode, the TUI, and ACP mode say: "The result of this call is not known. The call possibly had an effect. Check the state before you repeat it." JSON mode gives the event `tool_recovery_required` with its reason. An error of `write` or `edit` before the open is a usual error: the file did not change, and the script can catch it.
- **Tool selection:** `exec` obeys `--tools`, `--exclude-tools`, and `--no-tools` as each other tool does. A `--tools` list must name `exec`.
- **Authorization:** each tool call of a script is a nested call of the `exec` call. The runtime sends it through the same path as a direct tool call: the argument schema, the authorization policy, and the session record. The call has its own call id: the id of the `exec` call, a period, and the number of the call in the script. Example: `toolu_01AbC.3`.
- **Host approval:** in ACP mode, the client approves `exec` and then each tool call of the script, unless `--allow-tools` names the tool. The script waits for the answer. A denied call throws an `Error` in the script, and its message contains `permission denied`. The script can catch it. A call does not start before each earlier call of the same script has its answer. A cancellation stops the script and dismisses each open request.
- **Display:** each mode shows the tool calls of a script. In interactive mode, each call is a child row under its `exec` row, and the row ends with the state of the call as a word. `Ctrl+O` expands the `exec` row to show the script. In JSON mode, each state of a call is a `nested_tool_call` event with `parentToolCallId`, `toolCallId`, `toolName`, `args`, and `status`, between the start event and the end event of the `exec` call. In print mode, stderr has one indented `[tool]` line for each call that runs, and one for a call that ends with no result. A resumed session shows the script and its calls again.
- **Plan mode:** a script in plan mode has only the tools of the read-only view. `exec` gets its script API from the tools of the run, so the full script API returns with the first run after plan mode. A change of the mode during a run starts with the next run, as for direct tool calls.
- **No script tools:** if no tool of the script API is selected, Sawyer does not add `exec` and writes the reason to stderr.
- **Limits for each script:** 60 seconds, 64 MB of script memory, and 200 tool calls. The time limit does not count the time in which the script only waits for the start of a call: the wait for an approval, and the wait for an earlier call. If the script runs code or a tool during such a wait, the time limit counts that time. A maximum of 8 tool calls run or wait for an approval at the same time. Sawyer truncates output above 50KB or 2000 lines. The description of `exec` gives the model the limits that apply.
- **Configuration of the limits:** set `codeModeLimits` in `~/.sawyer/settings.json` or in the `.sawyer/settings.json` of the project. Each key is optional, and each key of the project file replaces that key of the global file.

  | Key | Limit | Values | Default |
  |---|---|---|---|
  | `timeoutSeconds` | The run time of one script | 1 to 3600 | 60 |
  | `memoryMb` | The memory of one script, in MB | 8 to 1024 | 64 |
  | `maxToolCalls` | The tool calls of one script | 1 to 1000 | 200 |
  | `parallelCalls` | The tool calls that run at the same time | 1 to 64 | 8 |
  | `outputKb` | The output that the model gets, in KB | 1 to 1024 | 50 |
  | `outputLines` | The lines of that output | 1 to 100000 | 2000 |
  | `mcpApiKb` | The declarations of the MCP tools in the description of `exec`, in KB | 0 to 256 | 12 |

  Example: `"codeModeLimits": { "timeoutSeconds": 120, "outputKb": 100 }`. A value that is not a whole number in its range keeps its default, and Sawyer writes a `settings:` line to stderr that names the key and the range. A key that is not known gets such a line too. If `codeModeLimits` is not an object in one file, Sawyer writes a line that names the file, and that file sets no limit. The limits of the other file still apply.
- **Promise deadlock:** A script can await or return a promise that cannot settle. If no job or host call remains to settle it, `exec` reports `Script error: Deadlock` at once.
- **A stopped script starts no call:** a script stops at its time limit, its memory limit, its call limit, an exception, or a cancellation. After the stop, no call of the script starts. At or after the deadline, the time limit takes precedence over any engine outcome. The failure report keeps the console output. This is also true for a call that waited for a free place among the parallel calls. A call that ran before the stop keeps its effect.
- **Failure report:** if a script fails or a cancellation stops it, the result that the model gets has the cause first, and then a list of the tool calls of the script. Each line has the number of the call, the tool, the arguments, and the state: `completed`, `failed`, `skipped` with its reason, or `result unknown`. A call with the state `failed` gave an error, and the list does not have the error text. A call that is not in the list did not run. The cause can use a quarter of the output limits, so a long error message does not remove the list. The list comes from the runtime, which also writes it to the session, so it agrees with the display of the calls. Example:

  ```
  Script error at line 3, column 13: Error: tools.read: No such file or directory

  [tool calls]
  1. read {"path":"notes.txt"}: completed
  2. read {"path":"missing.txt"}: failed
  ```

  A call with the state `result unknown` started, and its effect can exist. After such a result, the runtime starts no call of the script. A call with the state `skipped (nested_unknown)` did not run, and each later call of the script is not in the list. The report names the call with the unknown result as the cause.

  A line shows the first 200 characters of the arguments.
- **Known limits:**
  - A `write` of a script waits while a different call of the model is at work, also if that call writes nothing ([runtime issue 18](https://github.com/javiermuniz/sawyer-runtime/issues/18)).
  - After an unknown result, Sawyer stops the run. The runtime can start a `write` of a second script that waited before that stop. With the runtime of today, the stop comes before the first step of that tool, so Sawyer does not start it: the call ends with a known error, and its file has no change. The runtime gives no contract for that order ([runtime issue 23](https://github.com/javiermuniz/sawyer-runtime/issues/23)). With a different order, that `write` runs to its end.
  - If a selected MCP tool is named `exec`, Sawyer keeps that tool and cannot add the JavaScript tool. `--exclude-tools exec` excludes both tools. Remove the tool from the MCP configuration or turn code mode off.
  - In Plan mode, scripts cannot call configured MCP tools.
  - Sawyer excludes variables in expanded MCP headers from shell commands and helpers. See [credential limits](tool-trust.md#credentials).
  - When Sawyer cancels a call, it sends no cancellation notice to a stdio MCP server.
  - Sawyer reads the MCP tool list only at startup.
- **Full output:** if the output of a script is above the output limits, the model gets the head of the output, and Sawyer writes the full output to a file. The result ends with the path of the file and the last day on which Sawyer keeps it. The model can read the file with `read` or search it with `grep`. The file is in `~/.sawyer/run-code-output/` (in `$SAWYER_CONFIG_DIR` if it is set), and only the user can read it. The path does not depend on the session, so a resumed session finds the file. Sawyer keeps the output for 30 days. At a start with code mode on, Sawyer replaces an older file with a short text that says that the output is gone, so a later read of the path gives a clear answer. Sawyer removes that text after one year. The console output of one script has its own limit of 256 KB, and the file has the console output up to that limit.
- **Output values:** the result of a script and each argument of `console.log` show as text. A string shows as it is, and each other value shows as JSON. An `Error` shows its name, its message, and its stack. A `Map` shows as `{"Map": [[key, value], ...]}`, and a `Set` shows as `{"Set": [value, ...]}`.
- **Sandbox:** a script has no file system, network, timer, or module access. Each script starts with an empty state.
- **Subagents:** subagents do not get `exec`.

## Resuming queued inputs

### Terminal mode

When you reopen a session with unsent prompts, Sawyer opens a **Held inputs** dialog. **Keep for later** is selected first. Press Left, Right, or Tab to choose an action, Up or Down to scroll, and Enter to apply it. Press Esc to keep the inputs. Submitting a draft or pressing Enter on an empty line opens the dialog again.

- **Send** sends the held prompts in their original order, followed by your current draft if present.
- **Drop** removes the held inputs and keeps your draft in the editor.

If an earlier tool call has an unknown outcome, enter a new prompt to send the held inputs.

### ACP mode

An ACP host can [send or drop held inputs](ACP.md#rpc-migration-matrix) with its next prompt. The protocol does not list them.
Ordinary editors can send `/send-held` or `/drop-held` followed by a new prompt. Sawyer never retries an unknown tool result automatically.

## Auto-compaction

Before each turn, Sawyer estimates the current context size. If the estimate exceeds the trigger, Sawyer summarizes older messages and keeps recent ones. The default trigger is 50% of the model's context window, subject to the limits below.

To change the percentage, set `SAWYER_AUTO_COMPACT_THRESHOLD_PERCENT` to an integer from 1 to 100. This variable applies to interactive, print, JSON, and ACP modes.

```bash
SAWYER_AUTO_COMPACT_THRESHOLD_PERCENT=80 sawyer
```

- If the variable is unset or empty, Sawyer uses 50.
- If the value is not an integer from 1 to 100, Sawyer prints a warning and uses 50.
- The trigger never exceeds the context window minus 16,384 tokens, reserving space for the summary call.
- The trigger never exceeds 256,000 tokens.
- Auto-compaction keeps about 20,000 tokens of recent messages, capped at half the trigger.
- The `/compact` command ignores the variable because you requested compaction directly.

In the TUI, use `/compact [instructions]` to summarize older messages. For example, `/compact keep file paths` tells Sawyer what to retain.
During manual compaction, press Enter or Tab to queue a draft. Press Esc or Ctrl-C to cancel compaction.
After cancellation, Sawyer keeps queued drafts. To send them, press Enter with an empty composer. To edit the last draft, press Backspace with an empty composer.
During automatic compaction, Esc interrupts the current run instead.

Manual and automatic summaries request low reasoning effort when the model supports it. This does not change the session thinking level.
If the provider reaches the output limit, Sawyer retries once with a shorter target. The retry can use the remaining token reserve within the model limit.
If the retry fails, Sawyer keeps the original context. It never saves a partial summary.

After three consecutive automatic compaction failures, Sawyer stops automatic compaction for the open session. A summary and its internal retry count as one attempt. A successful automatic compaction resets the count. Skipped turns do not change it.

You can still use `/compact` manually. This does not re-enable automatic compaction. Reopening the session, including after a restart or upgrade, starts a new count.

## Session ownership

Only one Sawyer process can open a session for writing at a time. If another process tries to resume the same session, Sawyer prints `session is open in another process` and exits with code 2. Read-only session previews stay available while the session is open.

Each session keeps an empty `<session>.owner.lock` file beside it. The file stays on disk after exit, and the operating system releases the lock when the process exits or crashes. Do not delete the lock file while Sawyer is running. Folder copies can include inactive lock files, which are not transcript entries.

Session locks protect writers on one machine only. Do not write to the same session file from two machines over shared network storage.

## Formal specifications

Quint specifications for Sawyer session composition, branch binding, store policies, ACP controls, and child delivery live in [specs/agent-runtime/README.md](../specs/agent-runtime/README.md).
