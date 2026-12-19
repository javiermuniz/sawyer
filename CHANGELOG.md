# Changelog

## Unreleased

- Prepared `0.2.0-beta.1` for six targets. The beta installer checks provenance and installs `sawyer-beta` separately from stable copies.

- Sawyer uses GNU AGPL version 3 only (`AGPL-3.0-only`). The separate runtime retains its MIT license.

- Updated Ratatui and Crossterm to use a patched `lru`. Removed unused syntax loaders.
- Applied custom provider key exclusions to tool helpers across worktrees. Unix account files must not have other hard links.

- Added `sawyer login chatgpt --remote` and `sawyer login openrouter --remote` for private terminals without a local browser.

- Added contribution rules, a code of conduct, and policies for review and security support.
