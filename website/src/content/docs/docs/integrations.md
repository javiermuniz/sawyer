---
title: Automation and editors
description: Use print mode, JSON events, ACP and MCP.
---

## Automation

Review the staged diff before you send it to a provider. Exclude secrets and private data.

```sh
git diff --cached | sawyer --direct-provider --no-tools --no-context-files --no-skills --no-session -p "Summarize the changes"
```

For newline-delimited events on stdout, replace `-p` with `--json`.
Keep stderr separate. Check the exit status before you use the output.
Never execute model output as a command.

## ACP editors

Set the editor command to `sawyer` with argument `acp`. Sawyer speaks ACP v1 over stdio.
Restart the connection after environment changes. Lattis is an optional host, not a prerequisite.
Keep its managed binary separate from standalone installations.

In ACP, the client normally requests permission for selected tools.
`--tools` selects tools but does not approve them. `--allow-tools` bypasses prompts for named tools.
Check arguments and paths before you allow each call.
For a test, point a disposable editor profile at the candidate by absolute path. Check that `initialize` reports protocol version 1. Open a new session in a trusted directory. Check that a refused tool call does not change files.

If the host catalog fails, Sawyer must not fall back to a personal account. Keep the host configuration separate. See `docs/ACP.md` in the checkout for session setup and [tool trust](/docs/project/trust/) for sandbox limits.

## MCP servers

Save this template as `tools.json` outside the repository. Replace the URL with a trusted endpoint.

```json
{"mcpServers":{"my-tools":{"url":"https://host.example/mcp","headers":{"Authorization":"Bearer ${MCP_TOKEN}"}}}}
```

Set `MCP_TOKEN` in the launch environment. Run `sawyer -i --mcp-config tools.json` from that directory.
Remote tools can send arguments outside your machine and change remote data.
If discovery fails, check stderr and the endpoint before you retry.
