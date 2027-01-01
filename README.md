# Sawyer

Sawyer is an open-source coding agent for the terminal, scripts and ACP editors. It runs tools locally and sends context to your selected model. No Sawyer account is required.

Use an eligible ChatGPT plan, an eligible Grok subscription, OpenRouter, a direct API or a local endpoint. API usage has separate billing. You can resume a session or give parallel subagents separate Git worktrees.

[Install](https://sawyer.build/install/) · [Quickstart](https://sawyer.build/docs/) · [Provider accounts](docs/accounts.md) · [Roadmap](ROADMAP.md)

## Install on macOS or Linux

```sh
curl -fsSL https://sawyer.build/install.sh | bash
```

This runs the [installer script](https://sawyer.build/install.sh) and installs `~/.local/bin/sawyer`. It does not overwrite an existing executable. On macOS, it asks before replacing an app link. If needed, follow the printed PATH instruction. In a trusted directory, run `sawyer`. The first run offers provider setup if you have no configured source.

For [Windows x64](https://sawyer.build/install/#windows), use the PowerShell instructions for your release. Check the [release downloads](https://sawyer.build/download/) for checksums, source and licenses.

## Build the development preview

Install Git, [rustup](https://rustup.rs/) and a native build toolchain. See the [platform prerequisites](https://sawyer.build/install/).

```sh
git clone https://github.com/javiermuniz/sawyer.git
cd sawyer
```

Review the checkout. Build with the pinned toolchain:

```sh
cargo build --locked --bin sawyer
./target/debug/sawyer --version
```

On Windows, use `target\debug\sawyer.exe`. In the examples, replace `sawyer` with the path to the executable you built.

For stable versions, see [installation, updates and removal](docs/installation.md). Do not install binaries from pull requests.

## Configure a model provider

Before startup, review [tool permissions](docs/tool-trust.md) and [what Sawyer sends](docs/privacy.md). Project settings and instructions can affect a run even with tools disabled.

Run `sawyer login` in a terminal. Choose ChatGPT, Grok, OpenRouter, an API key, or a local model. Check eligibility before using the [ChatGPT plan preview](docs/accounts.md#chatgpt-preview) or [Grok subscription](docs/accounts.md#grok-subscription). API providers bill separately.

For SSH or a remote terminal, use [remote login](docs/accounts.md#remote-login) with ChatGPT, Grok or OpenRouter.

```sh
sawyer auth status
sawyer --list-models
sawyer auth model MODEL_ID
```

Replace `MODEL_ID` with a listed ID. Existing [custom profiles and hosted catalogs](docs/reference.md#configure-a-model-provider) take precedence over standalone accounts. A failed catalog never selects a personal account.

## Review a file

In a trusted directory, save this function as `total.js`:

```js
const total = items =>
  items.reduce((a, b) => a + b)
```

Ask for a patch without allowing tool calls:

```sh
sawyer --no-tools -p @total.js "Fix the empty cart. Show only the diff."
```

Example response:

```diff
 const total = items =>
-  items.reduce((a, b) => a + b)
+  items.reduce((a, b) => a + b, 0)
```

The model receives the file. Sawyer does not apply the patch. To inspect a project interactively, run `sawyer -i --tools read,grep,find,ls`.

To test this example without signing in, run `node website/scripts/demo.mjs ./target/debug/sawyer` with Node.js 24. The demo uses a loopback server and a fixed response.

## Learn more

- [Accounts and billing](docs/accounts.md) · [Privacy](docs/privacy.md) · [Tool permissions](docs/tool-trust.md)
- [CLI, sessions, skills and subagents](docs/reference.md) · [ACP and MCP](docs/ACP.md)
- [Architecture and formal specifications](specs/agent-runtime/README.md) · [Public runtime](https://github.com/javiermuniz/sawyer-runtime)
- [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [Changelog](CHANGELOG.md) · [Binary releases](docs/binary-releases.md)

## Community

- Questions and ideas: [GitHub Discussions](https://github.com/javiermuniz/sawyer/discussions)
- Bugs and feature requests: [GitHub Issues](https://github.com/javiermuniz/sawyer/issues)
- Security reports: [SECURITY.md](SECURITY.md)

Discussions for sawyer-runtime are in the same place.

## License

Copyright (c) 2026 Sawyer Contributors.

Sawyer is free software under the [GNU Affero General Public License, version 3 only](LICENSE) (`AGPL-3.0-only`). It comes without warranty. See section 13 for the source requirements when users interact with a modified version over a network.

The separate [Sawyer runtime](https://github.com/javiermuniz/sawyer-runtime) retains its MIT license. Other dependencies retain their own licenses.
