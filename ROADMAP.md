# Sawyer roadmap

Sawyer is a terminal coding agent. You choose the model and where your code runs. The project does not require a Sawyer account.

## Before the first stable release

- **First run:** Make provider choice and billing clear before the first prompt. Keep diagnostics separate from requests to a model.
- **Recovery:** Test cancellation during streaming and tool execution. Check session recovery after a restart, including a context summary.
- **Accounts:** Test sign-in, renewal and revocation. Check browser and SSH workflows. Check native credential storage on each supported system.
- **Distribution:** Check the signed macOS and Windows downloads and the Linux archives. Include exact source, licenses and provenance with each release.
- **Upgrades:** Protect files that belong to a package manager or another application. Test rollback with a closed session snapshot.

These are release criteria, not claims about the beta. See the [changelog](CHANGELOG.md) for shipped changes.

## After the first stable release

We plan to evaluate package managers, starting with Homebrew and WinGet. We want installation, updates and removal to have one clear owner. We do not plan automatic replacement of bundled executables.

Before 1.0, we need explicit compatibility rules for CLI options, integrations and stored sessions. Until then, read the migration notes before a minor upgrade.

## Help with a small change

- **Docs:** Try the empty cart example in a clean directory. Report the first step that differs from the guide.
- **Terminal:** Reproduce a clipped label at 80 columns. Include the terminal dimensions and synthetic text, not personal session data.
- **Tests:** Add an offline fixture for a missing setting or a provider error. Check that stdout stays clean for scripts.

Start with the [contribution guide](CONTRIBUTING.md). Discuss changes to protocols and session formats before implementation. Use the [security policy](SECURITY.md) for private reports.
