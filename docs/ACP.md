# Sawyer in an ACP editor

Start `sawyer acp` as an external agent. Use the absolute binary path if the editor does not inherit your `PATH`. For example, add this entry to Zed settings:

```json
{"agent_servers":{"Sawyer":{"type":"custom","command":"/absolute/path/to/sawyer","args":["acp"]}}}
```

Select **Sawyer** when you open a new thread. Do not wrap the command in an interactive shell. Each stdout line is a JSON-RPC 2.0 message. Diagnostics go to stderr. Print, JSON, and interactive modes have not changed their wire formats.

## Provider setup

Use the [standalone provider profile or model catalog](reference.md#configure-a-model-provider). On the machine that runs Sawyer, configure `providerProfile` in the user settings. Set its `apiKeyEnv` variable in the editor launch environment. This path works over SSH without a browser. Use HTTPS outside a trusted local network. Never put a provider key in a prompt.

Initialization does not need a provider. Without a configured source or its required key, session setup returns `-32000`. The `provider` authentication method checks the launch configuration again. For direct profiles, clients with `auth.terminal` can launch `sawyer acp --login`. This command accepts profile JSON and asks before saving it. After an environment change, restart the connection. `logout` ends authentication for new sessions on this connection. It does not delete credentials, revoke provider keys, or stop active sessions.

## Sessions and permissions

The editor supplies an absolute `cwd`, `mcpServers`, and optionally `additionalDirectories`. Use `--add-dir` for additional launch roots. Relative tool paths use `cwd`. Each session has a worker, its own provider registry, and one native store writer. Model and thinking changes affect only that session. `chat` mode removes tools from subsequent prompts. `agent` mode restores the selected tools.

`session/list` lists stored conversations. Load replays the current conversation before the response. Resume opens the conversation without replay. Close cancels work and releases the writer. Fork uses a canonical checkpoint to create a separate conversation. It does not copy pending inputs for execution. With `--no-session`, sessions are temporary. Close the old session before reopening its ID.

A selected tool requires `session/request_permission` unless `--allow-tools` names it. Only the matching **Allow once** result permits execution. `--dangerously-skip-permissions` approves selected tools without prompting. It does not enable excluded tools or disable sandbox restrictions. Denial, cancellation, an error response, or disconnection does not grant permission. `--tools` selects tools but does not approve them. `--exclude-tools` removes tools even if `--allow-tools` names them. Children cannot prompt the editor directly. They receive only selected tools that the launcher already permits. Approval of delegation does not grant general shell or file access.

With `--code-mode`, a script of the `exec` tool calls other tools. Each of these calls is a separate tool call with its own `session/request_permission` request, unless `--allow-tools` names its tool. Its `toolCallId` is the id of the `exec` call, a period, and the number of the call in the script, for example `call_7.2`. Approval of `exec` does not approve the calls of its script. A denied call is an exception in the script. `session/cancel` stops the script, and a later reply to an open request has no effect.

The client gets each call of a script as a tool call of its own. Sawyer sends one `tool_call` update for the call before the `session/request_permission` request for it, and after the `tool_call` of the `exec` call. Its `_meta` has the key `dev.sawyer/parentToolCallId` with the id of the `exec` call. A `tool_call_update` with the status `in_progress` follows when the tool starts. One final `tool_call_update` closes the call: `completed`, or `failed` with the reason as text, for example `skipped (policy_denied)`. Each call of a script has its final update before the final update of the `exec` call, and before the response to `session/prompt`. A call that is open when the run stops gets a `failed` final update before the response: for example a call with an unknown result, or a call of a cancelled run. Sawyer closes the last announced call first, so a call of a script closes before its `exec` call. A model can use one call id again in a later round. After the final update of a call, Sawyer sends a new `tool_call` for a later call with the same id. `session/load` replays the calls of each script in the same order. A host client also gets each state of a call as a `nested_tool_call` event in `_dev.sawyer/event`. While the client decides a permission request, the state of the call is `pending`: Sawyer holds its answer to the kernel, and the kernel has no waiting state for the call.

For review, combine a narrow tool list with `--read-only-bash`. Approval does not turn a restricted shell into an unrestricted shell. No host method executes shell commands directly.

On Linux, `--sandbox` requires functional `bwrap` and user namespaces. It starts the worker in a separate PID namespace with read-only host mounts. The workspace roots and session store remain writable. `/tmp` is private. Network access remains available for providers. This is write isolation, not a secret-reading barrier. Choose narrow writable roots. It does not sandbox a remote HTTP MCP server. If setup fails, Sawyer does not retry without restrictions.

## Background jobs

A session in agent mode runs async tools (`bash`, `ask_user`, MCP tools) and always-async `agent` calls as [background jobs](reference.md#background-jobs) with `manage_job`. Each call follows the usual permission rules. When a tool hands off to the background, its tool call closes with a job ID. The job belongs to the session, not to the prompt. `session/cancel` cancels the active run, not a job already in the background. Closing the session stops its jobs. If a background job is pending, `regenerate` refuses the retry. Wait for the job or stop it before retrying.

A negotiated host receives `background_job` events through `_dev.sawyer/event`. The event has `jobId`, `status`, and `summary`. Status starts at `running` and ends at `succeeded`, `failed`, `cancelled`, `timed_out`, or `interrupted`. Treat the summary as untrusted tool data. Use `jobId` for correlation. An idle event has no active run or request ID.

Grouped `agent` completions deliver within the active `session/prompt`. Other idle job completions do not reopen a tool call or start a prompt. The next model request receives the result unless `manage_job` already collected it. Standard editors can use the same tools without host events.

## MCP servers

An editor can pass an HTTP server using standard ACP fields: `type: "http"`, `name`, `url`, and `headers` as name/value pairs. Only that session gets the server. Tool selection and permission checks apply to its calls. `--mcp-config` also accepts an HTTP configuration file:

```json
{"mcpServers":{"my-tools":{"url":"https://host.example/mcp","headers":{"Authorization":"Bearer ${MCP_TOKEN}"},"callTimeoutSeconds":300}}}
```

Only the configuration file expands `${NAME}`. ACP headers are literal. Never print these headers in a diagnostic.

A stdio MCP server executes code **during session setup**, before any model tool call. To authorize it, create a launcher-owned JSON array containing the exact ACP definitions:

```json
[{"name":"project-index","command":"/opt/project-index/bin/server","args":["--stdio"],"env":[]}]
```

Pass `--trust-mcp-file /absolute/path/to/trusted.json` after `acp`. Keep the file, executable, and referenced scripts outside agent-writable roots. Do not trust a project file supplied by a model. Sawyer checks the complete list before starting any server. A different name, command, argument, or environment entry requires a new trust decision. Read-only shell review refuses stdio servers. The worker starts the executable directly. The child receives a minimal environment and the supplied variables, excluding the configured provider credential. Closing the session drops the transport and child. A lost MCP call response is an unknown outcome, not success.

## Troubleshooting

| Symptom | Action |
|---|---|
| `Authentication required` | Check the provider profile and required environment variable in the editor process. Restart the connection after changing its environment. |
| Empty editor thread or parse error | Run the configured binary with `acp`. Remove stdout banners from wrappers. Read diagnostics from stderr. |
| Session already open | Close the existing session before loading the same ID. Do not delete the writer lock. |
| Session worker stopped | Read stderr for a provider, store, or sandbox startup error. Test `bwrap --ro-bind / / -- true` on Linux. |
| MCP process not authorized | Check the launch trust file against the complete definition. Do not disable restrictions to test an unknown command. |
| Prompt refuses held inputs | Use `/send-held` or `/drop-held` with a new prompt. An unknown tool outcome can prevent a drop. |

## Host negotiation

Ordinary editors need no Sawyer extensions. To use the host API, advertise `_meta["dev.sawyer/host"]: 1` in `clientCapabilities` during `initialize`. Check for the same version in `result.agentCapabilities._meta`. A method without negotiation returns `-32601`. Negotiation never grants tool permission.

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"_meta":{"dev.sawyer/host":1}}}}
{"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/work/project","mcpServers":[]}}
{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"SESSION","prompt":[{"type":"text","text":"Review this change"}]}}
{"jsonrpc":"2.0","id":4,"method":"_dev.sawyer/follow_up","params":{"sessionId":"SESSION","message":"After the review, summarize the findings."}}
```

Host methods below start with `_dev.sawyer/`. Every call requires `params.sessionId`. Responses contain `result` or `error`, not a separate success flag. String and integer request IDs remain distinct. `session/prompt` responds after final runtime release, not at admission. During an active prompt, another prompt steers that run. Use `session/cancel` as a notification. No idle event or terminal model message substitutes for the prompt response.

A host receives `_dev.sawyer/event` notifications with `sessionId`, `requestId`, `runId`, and `event`. A fresh opaque run token identifies each accepted run, even when the client reuses a request ID. Outside a run, the run token is null. For `steer_current`, use the token from `agent_start`. Never substitute the prompt request ID. Keep reading updates and answering permission requests while the prompt is outstanding.

## RPC migration matrix

The five host methods are `steer_current`, `follow_up`, `set_auto_compaction`, `regenerate`, and `clear_context`. There is no RPC listener or compatibility switch. All other `_dev.sawyer/` requests return `-32601`.

| Former command | ACP operation and behavior |
|---|---|
| `prompt` | `session/prompt` accepts text, resource links, images, embedded text, and supported blobs. Text resources retain their URI. The response contains the stop reason or a run error. |
| `steer_current` | `steer_current` requires `runId`, `message`, and optional `images`. A stale, idle, terminal, or cancelling run refuses it. No successor receives it. |
| `follow_up` | Supply `message` and optional `images`. Follow-ups run one at a time after current work. Idle inputs wait for an explicit prompt. |
| `steer`, `set_steering_mode`, `set_follow_up_mode` | Retired. Use `steer_current` for input that must not reach a later run. The host cannot change queue pacing. |
| `abort` | `session/cancel` cancels the session’s active run. The original prompt receives `cancelled`. |
| `tool_approval` | Reply to the server request ID of `session/request_permission`. Select an offered option or cancel. A tool call ID alone grants no authority. |
| `ask_answer` | Reply to `elicitation/create` when the client advertises `elicitation.form`. Otherwise answer the question in chat. |
| `new_session`, `switch_session` | `session/new` creates a worker. Use exact ID and working directory with `session/load` or `session/resume`. Use `session/close` to release it. Native legacy history can be imported. |
| `set_session_name` | Retired. The first admitted prompt can supply an automatic title through `session_info_update`. |
| `get_available_models`, `set_model`, `cycle_model` | Read the model choices from `configOptions`. Call `session/set_config_option` with `configId: "model"` and `value`. |
| `set_thinking_level`, `cycle_thinking_level` | Select the `thinking` option the same way. Read the advertised choices before cycling. Changes do not overwrite global settings. |
| `get_state`, `get_held_inputs` | Retired. There is no live state query, queue listing, or pending child count on ACP. Reopening a session does not send held inputs. |
| `get_messages`, `get_last_assistant_text` | Retired. Use `session/load` to replay the stored conversation. During a run, read the updates instead. |
| `get_session_stats` | Retired. Assistant `message_end` events carry usage for each completed message, not session totals. |
| `prompt.heldInputs` | On `session/prompt`, set `params._meta["dev.sawyer/heldInputs"]` to `send` or `drop`. A plain prompt refuses held inputs before saving or contacting the provider. `drop` cannot discard a required unknown-outcome recovery input. |
| `regenerate`, `clear_context` | Same extension names. Regeneration answers the last input again. Clear starts an empty context in the same session. Both retain the prior branch. Pending inputs can block regeneration. |
| `set_auto_compaction` | Set `enabled` to change automatic compaction for subsequent runs. |
| `compact` | Host method retired. Editors can still send `/compact` with optional instructions as a prompt. |
| `bash` | **Intentionally retired.** An editor cannot execute a direct host command. The model’s shell tool still uses the selected environment and permission policy. |

Images in queue extensions use `{ "data": "BASE64", "mimeType": "image/png" }`. To recover a fenced session, close and reopen it. A saved-but-not-started error is not an invitation to resubmit the same prompt.

| Former event | What the client observes |
|---|---|
| `ready` | A correlated `initialize` response, then session setup. No unsolicited startup banner. |
| `agent_start`, `agent_end` | Host events mark run boundaries. `agent_end` carries no transcript. A store failure can still follow it. Wait for the prompt response. |
| `message_update`, `message_end` | Host events contain text and thinking deltas and completed assistant messages. Standard editors receive message and thought chunks. |
| `turn_start`, `turn_end`, `message_start` | No host event. |
| `tool_execution_start`, `tool_execution_update`, `tool_execution_end`, `tool_execution_skipped` | Hosts receive tool starts, results, and skipped calls. Standard `tool_call` and `tool_call_update` also carry progress. Successful exact edits include diff content. |
| `tool_approval_request` | A standard `session/request_permission` request pauses execution. Malformed, negative, and cancelled decisions do not permit the action. |
| `tool_recovery_required`, `run_blocked` | Host events name the required intervention. Standard clients receive an explanation. Never infer a tool result or retry a side effect from history. |
| `compaction_start`, `compaction`, `compaction_failed` | The start event sets `overflow` to `true` for overflow recovery. The result reports token counts or the failure reason. |
| `retry`, `max_turns`, `truncated` | No host event. The standard prompt response reports supported stop reasons. |
| `run_error`, `warning` | The host receives diagnostics. A failed prompt returns a JSON-RPC error. Store errors can occur after the final model output. |

Check the capabilities in the `initialize` response before using optional [ACP features](https://agentclientprotocol.com/protocol/v1/initialization).
