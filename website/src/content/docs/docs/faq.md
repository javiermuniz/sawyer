---
title: Frequently asked questions
description: Accounts, billing, model access, privacy and updates in Sawyer.
---

## Do I need a Sawyer account?

No. Sawyer runs on your machine. Connect [a provider or a local endpoint](/docs/providers/). A local endpoint must already serve a supported model. The download does not include model weights.

## Can I use a ChatGPT subscription?

The ChatGPT preview uses an eligible personal plan. It is for local, personal open-source use. It does not include OpenAI API credits. Check the [provider requirements](/docs/providers/) before you connect. Access, models and limits depend on your plan.

## Can I use a Grok subscription?

Grok sign-in uses an eligible SuperGrok, X Premium, or X subscription plan. It does not use an xAI API key. xAI has not issued a public Sawyer OAuth client ID. After xAI registers Sawyer, set the client ID in user settings or `SAWYER_XAI_OAUTH_CLIENT_ID`. Until then, use `sawyer login xai`.

## Who charges for my prompts?

Your selected provider sets its prices. OpenAI API, xAI API, Anthropic API and OpenRouter usage are separate from ChatGPT or Grok plan usage. Check your model and spending limit before sending a prompt. An advertised OpenRouter price is not a guarantee of the final route or cost.

## Does my code stay on my computer?

Not necessarily. Remote models can receive your prompt, instructions, file contents and tool results. Remote MCP servers can receive tool arguments. A local model does not make external tools local. Read [privacy and data flow](/docs/project/privacy/) before using sensitive material.

## Can Sawyer modify files without asking?

Terminal tools can act with your operating system permissions. Use a trusted directory. For a patch suggestion without tool calls, start with the [file review example](/docs/#review-a-file). Explicit attachments still go to the model. `--no-tools` is not a sandbox. See [tool permissions](/docs/project/trust/).

## Why is Sawyer using a different provider?

A host catalog or a user `providerProfile` can take precedence over an account. `sawyer auth status` lists standalone accounts. It does not identify every possible model source. Check the [source selection rules](/docs/providers/#catalog-precedence). Start a new session before changing providers if the previous history is private.

## How can I try it without paying?

Use the [offline demo](/docs/#offline-demo). It calls the actual executable with a fixed loopback reply. It does not measure the quality of a model.

## What happens if I need to roll back?

Stop Sawyer before taking a snapshot. Keep a copy of your old executable, settings and closed sessions. Older versions cannot always read upgraded sessions. Follow [maintenance and recovery](/docs/maintenance/) before changing versions.
