# Changelog

## Unreleased

- Added `sawyer update` and `sawyer update --check` for standalone installs. The command reads `https://sawyer.build/release.json`, downloads the archive from GitHub Releases, and checks its SHA-256 hash. It checks the platform signature and runs `--version` on the new executable before it replaces the current one.
- `sawyer update` refuses Homebrew, WinGet, Cargo, bundled apps, managed host sessions, system packages, and source checkouts without changing files.
- Interactive sessions of standalone installs now check for a newer release once every 24 hours and show a notice at startup. Set `SAWYER_NO_UPDATE_CHECK=1` or `"checkForUpdates": false` to disable the check.
- The quick installer for macOS and Linux now writes a `.sawyer-install.json` receipt for stable releases.

## 0.3.1

- Updated Sawyer Runtime to [0.7.1](https://github.com/javiermuniz/sawyer-runtime/tree/v0.7.1). Excluded canonical background job observations from session transcripts so raw job output does not appear as a user message or split an assistant reply, and labeled them as `job` in tree views.

## 0.3.0

- Updated Sawyer Runtime to [0.7.0](https://github.com/javiermuniz/sawyer-runtime/tree/v0.7.0). The runtime adds native async tool dispatch, durable background jobs, and deferred completion delivery.
- Added `--job-timeout <SECS>` and `jobTimeoutSeconds` (default 30 seconds). Synchronous `Async` tools (`bash`, `read_only_bash`, `ask_user`, and MCP tools) move to the background automatically at the limit. `Sync` tools (`read`, `write`, `edit`, `ls`, `find`, `grep`, `exec`, `present_plan`, and `steer_subagent`) block until completion or timeout.
- Renamed the `Agent` tool to `agent` and made it `AlwaysAsync`. Parallel `agent` calls from one turn batch their completions into one notification.
- Removed `get_subagent_result`. Use `manage_job` (`list`, `status`, `output`, `cancel`) for all background jobs and subagents.
- Allowed `ask_user` to run asynchronously so the agent can continue independent work while the question stays visible in the UI.
- Drained active background jobs before exit in print and JSON modes. ACP delivers grouped `agent` completions inside `session/prompt`.
- Recovered finished `agent` children and reported unfinished jobs as interrupted when reopening a crashed session.

## 0.2.5

- Start typing in a new interactive session while Sawyer opens the session and discovers tools. If you press `Enter` early, Sawyer keeps your draft. Press `Enter` again after startup to send it.
- Sawyer now scans a shared project and global skill directory only once when the discovery rules match.
- Updated [Sawyer Runtime](https://github.com/javiermuniz/sawyer-runtime/commit/194d2b83abb96480119db982812e1b1d168f50c6) to avoid redundant directory syncs when opening sessions. The session format and durability requirements are unchanged.
- Updated the Linux Secret Service client to use `zbus` 6.11.1 for [RUSTSEC-2026-0740](https://rustsec.org/advisories/RUSTSEC-2026-0740).
- Use `--` before prompt text that starts with a dash. For example, `sawyer -- '- Summarize the changes'` treats the text as a prompt.

## 0.2.4

- Sawyer discovers HTTP tools from `SAWYER_MCP_CONFIG`. The launcher can grant Plan, display and child permissions per server.
- Plan mode no longer offers MCP tools from `--mcp-config` files or ACP descriptors, even under familiar read-only names. Only the launcher can grant remote access with `planTools`.

## 0.2.3

- Updated Sawyer Runtime to [0.6.0](https://github.com/javiermuniz/sawyer-runtime/tree/v0.6.0). The runtime adds `AgentEvent::CompactionStart`, `NotRun` nested outcomes, unknown-result holds, and `#[non_exhaustive]` public enums.
- Added a launch header to the interactive TUI showing the Sawyer icon, version, model, working directory, and git branch.
- Showed live automatic and manual compaction progress in the interactive TUI. Press `Esc` to cancel `/compact` before it finishes.
- Improved background job cards, live footer chips, and the `/tasks` modal workbench in the interactive TUI.
- Updated workspace dependencies (`tokio`, `anyhow`, `thiserror`, `libc`, and `rustix`).

## 0.2.2

- Sawyer now uses `read`, `bash`, `edit`, and `write` for local work by default. Use `--tools` to select `ls`, `find`, or `grep` explicitly. Plan mode and restricted shells retain native search.
- Child agents now honor `--read-only-bash` even when they can edit files.
- Updated the Linux Secret Service client to use `zbus` 6.9.0 for [RUSTSEC-2026-0724](https://rustsec.org/advisories/RUSTSEC-2026-0724). Existing account files and keyring entries keep their format.
- Updated Sawyer Runtime to [0.5.1](https://github.com/javiermuniz/sawyer-runtime/tree/v0.5.1).
- Sawyer now appends call description instructions once to the system prompt when tools are available. Each tool still requires a description.
- Shortened the seven local tool definitions sent to the model. The `grep` description now reflects its existing behavior: it searches dotfiles but skips `.git`.
- Shortened the default system prompt and the edit instructions. Custom prompts still replace the default prompt body.
- Temporary conversations now reuse one prompt cache key across OpenAI Responses and Chat Completions requests. Each new conversation gets a different key.
- Fixed `sawyer acp --no-session` saving a transcript for a generated session ID. An explicit `--resume <id>` still opens the selected stored session.

## 0.2.1

- Updated Sawyer Runtime to [0.5.0](https://github.com/javiermuniz/sawyer-runtime/tree/v0.5.0). It reuses buffers for large messages and stores replay metadata more compactly. This reduces memory use when reopening sessions with large messages or tool results.
- The runtime can now stream active and archived history. It preserves the selected history before compaction and distinguishes summaries from ordinary messages.
- Kept the compaction safeguards from 0.2.0. If a summary reaches the output limit, Sawyer retries once with a shorter target. After three consecutive failures, automatic compaction stops for the open session. Manual compaction remains available.

## 0.2.0

- Added OpenRouter browser sign-in to the first-run menu. Interactive account prompts now share one terminal reader.
- Automatic compaction stops after three consecutive failures in an open session. Manual compaction remains available. Reopening the session resets the count.
- Added offline `sawyer doctor` and account help. A bare `update` or `uninstall` now gives maintenance instructions instead of sending a prompt. Use `sawyer -p update` to send the literal word.
- Added a Windows x64 quick installer with a pinned archive, a timestamped Authenticode signature and a separate certificate check.
- Updated `rmcp` to `3.16.0`. Removed the RustSec exception. The SDK HTTP and OAuth features remain disabled.
- Required exact source and all eleven attestations for stable website promotion.

## 0.2.0-beta.1

- Published six archives with checksums, source, notices, an SBOM and provenance. The isolated installer uses `sawyer-beta` separately from stable copies.

- Sawyer uses GNU AGPL version 3 only (`AGPL-3.0-only`). The separate runtime retains its MIT license.

- Updated Ratatui and Crossterm to use a patched `lru`. Removed unused syntax loaders.
- Applied custom provider key exclusions to tool helpers across worktrees. Unix account files must not have other hard links.

- Added `sawyer login chatgpt --remote` and `sawyer login openrouter --remote` for private terminals without a local browser.

- Added contribution rules, a code of conduct, and policies for review and security support.
