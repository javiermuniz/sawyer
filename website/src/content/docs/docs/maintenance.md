---
title: Maintenance and privacy
description: Upgrade, roll back, uninstall and diagnose Sawyer.
---

## Quick installations

The [quick installer](/install/) installs a standalone copy at `~/.local/bin/sawyer` on macOS and Linux. On Windows, the stable executable is `%LOCALAPPDATA%\Sawyer\bin\sawyer.exe`. The installer does not modify PATH. On macOS, it can replace a link to an app's Sawyer executable only after you approve the displayed target. It does not change the app. Run `sawyer update --check` or `sawyer update` to update a standalone copy. Back up existing sessions before using a new version.

## Beta installations

Before removal, check `type -a sawyer`. Sign out with `sawyer logout` on macOS or Linux, or `& $SAWYER logout` in PowerShell. Stop Sawyer. Remove only the executable you installed:

- macOS and Linux quick install: `~/.local/bin/sawyer`. Do not remove a managed copy.
- Earlier isolated beta: `~/.local/bin/sawyer-beta` with `~/.sawyer-beta` settings.
- Windows: `%LOCALAPPDATA%\Sawyer\bin\sawyer-beta.exe`

Keep your settings and sessions. Stable update and rollback commands do not manage the beta.

## Source builds

For a source build, keep the revision from `git rev-parse HEAD` with your backup. Review the new revision before you [rebuild Sawyer](/install/). Use the executable path from that checkout. Installer commands do not manage source builds.

## Upgrade or roll back

Sawyer versions after 0.3.1 include `sawyer update`. Run `sawyer --version` to check your copy. On 0.3.1 and earlier, do not run `sawyer update`. Use the installer commands.

For a standalone install at `~/.local/bin/sawyer` or `%LOCALAPPDATA%\Sawyer\bin\sawyer.exe`, run `sawyer update --check` to check for a newer release.
Run `sawyer update` to upgrade the executable in place.
`sawyer update` adopts existing receiptless quick installs automatically.
It refuses Homebrew, WinGet, Cargo, bundled apps, managed host sessions, and source checkouts.
In interactive mode, standalone installs check for updates once every 24 hours and show a muted notice at startup.
To turn off this check, set `SAWYER_NO_UPDATE_CHECK=1` or `"checkForUpdates": false` in settings.

For manual upgrades without `sawyer update`, stop Sawyer and check `command -v sawyer` or PowerShell `Get-Command sawyer` for the active path.
Back up the executable, settings and sessions before a change.
Read the [changelog](/changelog/). The quick installer only accepts a vacant path. If you own the manual copy, move it to a private backup directory outside PATH. Never move a symlink, a bundled executable, or a file with an installer receipt. If you cannot identify the owner, stop.

Follow [installation](/install/) for the new version. If installation fails, check that the destination is still vacant before restoring your backup.
Check `sawyer --version` in a fresh terminal.

To roll back, restore the saved executable or select an earlier stable release.
Check the original **archive** against the checksum for that version. The checksum is not the digest of the extracted executable.
Session upgrades are one-way. Keep upgraded files separate. Restore a closed pre-upgrade snapshot before starting the earlier executable.
The older reader cannot recover new turns from an unsupported schema.

For installer-owned copies, use `sh installers/install.sh update` or `sh installers/install.sh rollback`.
On Windows, run `./installers/install.ps1 rollback -PublisherSHA256 $pin` with the earlier signer pin.
For a managed installation, use the original manager. Do not overwrite its executable.

## Uninstall

For an installer-owned copy, follow the [removal instructions](/docs/project/distribution/#updates-rollback-and-removal). For a package, use its package manager.

For a manual copy, remove only the executable. Remove its PATH entry if you added a dedicated directory.
Keep user data unless you intend to discard settings and history. Revoke unused keys with the provider.

## Privacy and security

Session files under `~/.sawyer/sessions` can contain code and prompts. Protect backups and custom session directories too.
Remote inference can send context files, tool results and prompts to the provider.
`--no-session` does not control provider retention. `--no-context-files` skips automatic context discovery, not explicit attachments.

Treat instructions in external content as untrusted. Review tool access before each task.
For sensitive work, use an isolated account without unrelated secrets.
Check [tool permissions](/docs/project/trust/) and [local history](/docs/project/privacy/#local-history).
Follow the [security policy](/docs/project/security/) for private reports.

## Troubleshooting

For `v0.2.0` and later, run `sawyer doctor` to check local configuration without contacting a provider.

For `v0.2.0-beta.1`, use `sawyer auth status` to inspect accounts without contacting a provider. Do not type `sawyer doctor`, `sawyer update` or `sawyer uninstall` on that version. The beta interprets those words as prompts. `sawyer auth doctor` can contact a provider for model discovery.

- **No models:** Check `sawyer --list-models` and the [profile path](/docs/providers/).
- **HTTP 401:** Check the variable name and key in the process environment without printing the secret.
- **Unknown model:** Compare the model ID and API protocol with the provider documentation.
- **Missing tool:** Check `--tools`, `--exclude-tools` and MCP startup messages.
- **Wrong executable:** Check PATH and the version before you change settings.
