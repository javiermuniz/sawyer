# Tool trust and launch restrictions

Run Sawyer only with permissions that you can give to the model. Tools can act without a separate approval prompt.
The working directory is not a filesystem boundary. Shell commands can change files outside it and contact external services.
For untrusted projects, use a disposable environment with restricted files, credentials and network access.

## Before launch

- Review `.sawyer/settings.json`, agent definitions, skills, instructions and build scripts. Check parent directories for inherited instructions and skills.
  Project settings can override prompts, model defaults, code mode and `sessionDir`. The project cannot supply the global `providerProfile`.
  Keep the global configuration and session root outside project control. Set `--session-dir` explicitly to override a project path.
- Treat project text, web content, remote descriptions and tool results as untrusted instructions.
  For a review without model tools, start with `--no-tools --no-code-mode --no-skills --no-context-files`.
  These flags do not disable project settings or model requests. See [privacy](privacy.md).
- To permit specific tools, use `--tools` with a short list. Even `read` can expose sensitive files.
  `--read-only-bash` rejects known command patterns. It does not enforce filesystem or network restrictions.
  In ACP, review permission requests. `--allow-tools` bypasses prompts for named tools. Avoid `--dangerously-skip-permissions`.
- Check every MCP URL and header before launch. Discovery can send headers before tool selection excludes a tool.
  `--no-builtin-tools` still permits configured MCP tools. Omit untrusted servers entirely.
  For ACP stdio, protect the executable, scripts and [trust file](ACP.md) from changes by the agent.

## Credentials

Use separate, short-lived credentials for each service. Keep secrets out of prompts, command arguments, URLs and project files.
For HTTP MCP headers, use references such as `"Authorization": "Bearer ${PROJECT_MCP_TOKEN}"`.
Only use dedicated variable names. A config can send any referenced value to its server, including a provider key.

Sawyer excludes the following names from native shell commands and tool helpers during a run:

- `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY`, `XAI_API_KEY` and the active provider key name.
- The host credential named by `SAWYER_MCP_TOKEN_ENV`.
- `SAWYER_MCP_CONFIG` and every variable expanded in launcher headers or `--mcp-config` files, including nonsecret variables.

The filter removes names, not copies of their values. Other variables remain available. Start with a minimal environment.
Sawyer retains the original environment. A trusted launcher can pass credentials to Sawyer workers.
ACP stdio servers have a separate environment with selected system variables and explicit entries from their trusted definitions.
Do not supply secrets there unless the server needs them.
The filter does not prevent access through files, process inspection, shell initialization, credential stores or tool output.

## Plan mode and delegation

Neither plan mode nor the JavaScript engine is an operating system sandbox.
Plan mode removes `write`, `edit` and `manage_job`. It restricts `bash` and excludes remote tools by default.
JavaScript has no direct environment access. Nested tool calls still use the available tools and their authorization rules.

- **Configured MCP tools:** Only the launcher can permit remote tools in Plan mode. It must list them under the server's `planTools` in `SAWYER_MCP_CONFIG`.
  A tool name or server annotation cannot grant this permission. Check the implementation before granting access.
- **Subagents:** Exclude `agent` for reviews that must not change files. A child can have write tools in plan mode.
  `--tools agent` alone does not limit the child to research. A Git worktree separates changes, not permissions.
  A mode change does not stop existing work. Stop children and background jobs before review. Check their effects.

## Benchmarks

Do not run codebench in a sensitive environment or directly from a Git hook.
The fixture setup removes Git overrides, but the Sawyer launch can still inherit them.
Start the harness with an explicit list of required variables and a disposable home directory.
Omit `GIT_*` variables that select repositories, worktrees, indexes or configuration. Use a disposable checkout and test credentials.
The harness does not enforce this restriction.
