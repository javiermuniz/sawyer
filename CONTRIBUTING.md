# Contributing to Sawyer

Thank you for contributing to Sawyer. Follow these guidelines before you open a pull request.

Read the [code of conduct](CODE_OF_CONDUCT.md) and [governance rules](GOVERNANCE.md). Report vulnerabilities [privately](SECURITY.md).

Fork `javiermuniz/sawyer` on GitHub. Start with a clean checkout of your fork. Use synthetic examples instead of user sessions or logs. Remove personal paths and tokens from reports.

Run tests without provider accounts or project secrets. Use loopback fixtures for provider tests. Do not run a contributor's build with access to signing keys, deployment credentials or personal sessions.

Submit only material you can contribute under the [GNU Affero General Public License, version 3 only](LICENSE) (`AGPL-3.0-only`). Retain required third-party notices. Identify the source, version and license of new fixtures, prompts, assets and dependencies. Document how to reproduce generated fixtures.

## Prerequisites

Install Rust `1.96.1` with the `rustfmt` and `clippy` components. The `rust-toolchain.toml` file pins this version for the workspace.

## Build, lint, and test

Run these commands from the repository root before you open a pull request.

Format the code:

```bash
cargo fmt --all
```

Check formatting:

```bash
cargo fmt --all --check
```

Run Clippy with warnings denied:

```bash
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Build all workspace targets:

```bash
cargo build --workspace --all-targets --locked
```

Run all workspace tests:

```bash
cargo test --workspace --locked
```

If you change dependencies, update `Cargo.lock`. Include the updated `Cargo.lock` in your commit.

### Linux Secret Service check

Use a host with `dbus-run-session` and `gnome-keyring-daemon`. The driver creates a temporary home and a private bus. It uses a synthetic account without contacting a provider. To check upgrades, replace `target/debug/sawyer` in the last command with the previous executable.

```sh
cargo build --locked -p sawyer-cli --bin sawyer
tests=$(cargo test --locked -p sawyer-cli --bin sawyer --no-run --message-format=json |
  jq -r 'select(.target.name == "sawyer" and .profile.test and .executable) | .executable')
python3 -IB crates/cli/tests/support/secret_service.py target/debug/sawyer "$tests"
```

## Coding rules

- Do not use bare `.unwrap()` in non-test code. The workspace lint denies `unwrap_used` outside tests.
- Prefix platform-sensitive test functions or test modules with `platform_`. Add this prefix for tests of paths, file locks, rename operations, process spawning, or line endings.
- Store canned prompts and system prompts as Markdown files under `crates/<crate>/prompts/` with LF line endings. Embed them with `include_str!`.
- Keep changes focused on one task per pull request.

## Formal specifications

Sawyer uses Quint specifications in `specs/agent-runtime/` to model session, store, ACP, and subagent protocols. Read [specs/agent-runtime/README.md](specs/agent-runtime/README.md) for details on each model.

If you change protocol logic covered by a specification, update the specification in the same pull request. Run the Quint check script locally:

```bash
SAWYER_RUNTIME_DIR=/path/to/sawyer-runtime bash specs/agent-runtime/check.sh all
```

Use the runtime revision in `Cargo.lock`. The full gate includes the ACP connected traces. A verifier timeout is not a pass.

## Pull requests

1. Create a branch from `main`.
2. Add or update tests for every behavior change.
3. Run the format, Clippy, build, and test commands above.
4. Open a pull request against `main` with a clear summary of your change.
