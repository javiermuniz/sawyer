---
title: Terminal and tools
description: Select tools, resume sessions and delegate work.
---

## Start with limited access

Use a clean checkout that you trust. Inspect project settings, context files, skills and agent definitions first.

```sh
sawyer -i --tools read,grep,find,ls
```

Ask which file handles CLI options. This selection omits shell and edit tools.
For file changes, include `edit` or `write`. Review the diff and run tests before you keep changes.
Tool selection is not an operating system sandbox. Shell commands can use your account permissions.

## Sessions

Use `sawyer -c` to continue the most recent session for this directory.
Use `sawyer -i --resume` to select a session. Keep the same provider options if necessary.
`--no-session` disables session recording for the run.
Session formats support upgrades only. Save a closed snapshot before an upgrade. See [rollback](/docs/maintenance/#upgrade-or-roll-back).

## Skills and subagents

Put a trusted `SKILL.md` in a named directory under `.sawyer/skills` or `~/.sawyer/skills`.
Sawyer also searches `.agents/skills` in the project and home directories.
It provides descriptions and paths to the model. The model can read instructions on demand.
Use `--no-skills` to skip discovery or `--skill PATH` to add a skill.

Define custom subagents in `.sawyer/agents/*.md`. Ask for a separate subagent for each independent task.
For parallel edits, request `isolation: "worktree"` in a Git repository.
Review each branch before you integrate its changes. Worktrees separate files, not credentials.

## Background work

Async tools such as `bash`, `ask_user`, and MCP tools move to the background automatically after `--job-timeout` (default 30 seconds).
The `agent` tool always starts in the background.
In the terminal, press `Ctrl+B` during a foreground command to move it to the background early.
Use `/tasks` for status, `/tasks ID` for output, and `/tasks stop ID` to request cancellation.
Check results before you start dependent work. Print and JSON modes drain active background jobs before exiting.

## Experimental code mode

`--code-mode` enables `exec` for JavaScript calls to selected tools. It is off by default.
A script can modify files through enabled tools. If a call times out, inspect the files before you retry.
