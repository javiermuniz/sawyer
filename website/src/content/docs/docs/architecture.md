---
title: Architecture and contributions
description: Trace the Sawyer agent loop through the Rust workspace.
---

## Request path

The Rust CLI selects the run mode and model source. The agent builds context from the session and project instructions.
The AI clients send requests and parse streamed responses. The model can request tools between responses.
Tool results return to the agent loop. Long sessions can require compaction to fit the context window.

File operations and shell commands run locally. Inference runs at the selected endpoint.
ACP connects an editor to the same binary. MCP connects additional tools, not model providers.

## Read the source

| Checkout path | What to inspect |
| --- | --- |
| `crates/cli` | Run modes, provider accounts and ACP |
| `crates/agent` | Session state and the agent loop |
| `crates/ai` | Model requests and response streams |
| `crates/tools` | Tool execution and subprocess environments |
| `specs/agent-runtime` | Quint models and trace replay |

## Formal specifications

Quint models describe session, storage, editor and subagent protocols. For example, `acp_callbacks.qnt` checks that a reply resolves the original live wait at most once. The Rust replay compares the model with real code.

Use the public runtime revision from `Cargo.lock`. Read `specs/agent-runtime/README.md` for prerequisites. Run the [formal checks](/docs/project/contributing/#formal-specifications) from the repository root. A timeout is not a pass. Replay does not cover every implementation path.

## Contribute

Read the [contribution guide](/docs/project/contributing/).
Include a small reproduction and tests for the affected mode. Remove secrets and private context from logs.
