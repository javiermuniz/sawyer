# Sawyer privacy

Sawyer does not require a separate Sawyer account or telemetry. A local session does not imply local inference.
Check [tool trust](tool-trust.md) before you open a project.

## Who receives data

- **Direct provider:** The configured endpoint receives the model request and its authentication credential, if set.
  OpenAI, Anthropic, xAI and compatible endpoints receive the conversation in the selected API format.
  A Grok subscription sends the conversation to the Grok subscription endpoint, not to the xAI API-key endpoint.
  OpenRouter can forward the request to another provider. Check the routing and retention policies of both services.
  A local endpoint can also forward requests. Use HTTPS outside a trusted local connection.
- **Catalog host:** Sawyer requests the model list from the catalog. The host handles model requests through its provider endpoint.
  A host can supply a branch brief, tools and additional context. Check the host policy for storage and forwarding.
- **Model context:** Requests can include system instructions, project context, prompts, images, history, summaries, tool definitions, arguments and results.
  File contents and command output can reach the model through tools. Compaction sends context for summarization.
  A subagent can receive parent context and use a different model. Its results can return to the parent model.
- **MCP:** Configured servers receive discovery requests and configured headers. A selected server receives the tool name and arguments on each call.
  Its descriptions and results can reach the model. A server can store or forward data.
- **Clients:** ACP clients and programs that capture CLI output can retain prompts, tool activity and responses independently of Sawyer.

## Optional connections

Sawyer can contact servers in `SAWYER_MCP_CONFIG` even with a direct provider. Model catalogs do not select tools.
Catalog launches can request context from `SAWYER_CONTEXT_URL`.
In catalog mode, `SAWYER_ASK_EVENTS_URL` can receive questions and the working directory without authentication.
Interactive message delivery can use `SAWYER_MESSAGE_INGRESS_URL` and `SAWYER_MESSAGE_ACK_URL`, even with a direct provider.
HTTP delivery and receipts can use the host token. Remove unused host variables before a standalone launch.
Shell commands, MCP servers and other tools can make independent network requests.

## Local history

Treat session files as sensitive. They can include prompts, held inputs, model responses, tool arguments, results and project paths.
Compaction changes the model context. It does not erase history. Do not assume automatic expiry or encryption.
Use `--no-session` for temporary sessions. An explicit `--resume <id>` still opens a stored session.
For OpenAI Responses and Chat Completions, Sawyer can send a `prompt_cache_key` even without a local transcript.
Each temporary conversation has a fresh key. The provider can use it to link requests within that conversation.
`--no-session` does not prevent file changes, agent memory, saved script output or external logs.

To remove history:

1. Close affected sessions and stop their workers.
2. Find the session root. The first applicable setting wins: `--session-dir`, `sessionDir`, `SAWYER_SESSION_DIR`, then `<config>/sessions`.
   `<config>` defaults to `~/.sawyer` unless `SAWYER_CONFIG_DIR` selects another directory.
3. Check the project directory under that root, including its hidden `.runtime` directory.
   To remove all history for that project, delete its session directory after you check its contents.
   Check other roots for child sessions, forks, exports and legacy files.
4. Check `<config>/agent-memory`, `.sawyer/agent-memory` and `.sawyer/agent-memory-local` for separate notes.
   Check `<config>/run-code-output` for large script results. Sawyer can replace results older than 30 days at code mode startup.
   Remove unwanted notes and results separately.

Local deletion does not remove backups, terminal logs, client records or provider copies. Contact each service about its retention policy.
If a credential was exposed, revoke it. See the [security policy](../SECURITY.md) for private reporting.
