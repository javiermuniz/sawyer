---
title: Models and billing
description: Configure local inference, OpenRouter or a compatible API.
---

## Standalone preview

Start `sawyer login` in a terminal. Select a provider. Do not paste secrets into prompts or command arguments.

- `sawyer login chatgpt personal` starts **Continue with ChatGPT** in your browser. Use this preview only in eligible local open-source installations.
- `sawyer login grok personal` starts Grok device-code sign-in. Use an eligible SuperGrok, X Premium, or X subscription plan. xAI must first issue a Sawyer OAuth client ID.
- `sawyer login openrouter work` reads a hidden key. Add `--env` to use `OPENROUTER_API_KEY` without saving its value. Add `--browser` instead for PKCE.
- `sawyer login openai`, `sawyer login xai` and `sawyer login anthropic` use separate API billing.
- `sawyer login local` collects a model ID, protocol, endpoint and limits. No JSON is necessary.

Check `sawyer auth status` and `sawyer auth doctor`. List models with `sawyer --list-models`. Select an exact ID with `sawyer auth model ID`.
Use `sawyer auth use work` before a new run. Existing sessions do not switch accounts during a turn.
Use `/account`, `/doctor`, `/login`, `/logout` or `/model` in a standalone account session.

Credentials use the system keyring and encrypted local storage. On Unix, `SAWYER_CREDENTIAL_STORE=file` explicitly allows private plaintext files instead.
Keep your home directory private. Run `sawyer logout work` to remove local credentials. Revoke unused API keys at the provider.
Use `sawyer auth forget personal` to remove the retained ChatGPT registration.

## Remote login

In a private SSH or relay terminal on a trusted machine, choose one command:

```sh
sawyer login chatgpt personal --remote
sawyer login grok personal --remote
sawyer login openrouter work --remote
```

Open the displayed link on your own device. Approve only a login that you started. Paste the response at the hidden terminal prompt within ten minutes.

- **ChatGPT:** Copy the full `127.0.0.1` callback URL from the address bar, even if the page does not load.
- **OpenRouter:** Set a spending limit and expiry. Copy the one-time code from the browser, not an API key.
- **Grok:** Open the printed link. Enter the printed code. Do not paste tokens.

Press Enter to cancel. Keep links and responses out of chat, shell commands and recordings. Sawyer stores the credentials on the remote machine. This option does not enable hosted ChatGPT access.

## Local model

Start a local model server that supports OpenAI chat completions.
In `~/.sawyer/settings.json`, add `providerProfile` at the top level.
If `SAWYER_CONFIG_DIR` is set, use `settings.json` in that directory.
Keep other settings intact.

```json
{
  "providerProfile": {
    "api": "openai-completions",
    "baseUrl": "http://127.0.0.1:8080/v1",
    "model": "local-model",
    "contextWindow": 32768,
    "maxTokens": 4096
  }
}
```

Replace the address, model ID and token limits with values from your server.
For tools, choose a model and server that support tool calls.
Check the connection with `sawyer --direct-provider --no-tools -p "Say hello"`.

## OpenRouter and API keys

For OpenRouter, set `baseUrl` to `https://openrouter.ai/api/v1`.
Use `openai-completions` and the exact model ID from your account.
Add `"apiKeyEnv": "OPENROUTER_API_KEY"` inside `providerProfile`.
Set that variable through your secret manager before startup. Do not store the key in project files.

For another provider, use its HTTPS endpoint and key variable.
Other supported protocols are `openai-responses` and `anthropic-messages`.
`--api` overrides the protocol for the run.
Plain HTTP exposes bearer tokens to intermediaries. Sawyer uses system proxy settings.

## ChatGPT, Grok and costs

A ChatGPT subscription is not an API key. The preview requires consent and plan permission. Browser login uses a loopback listener. [Remote login](#remote-login) does not start a listener. Check your plan limits in ChatGPT.
A Grok subscription is not an xAI API key. Device-code login needs a Sawyer client ID from xAI. Set `SAWYER_XAI_OAUTH_CLIENT_ID` or user `xaiOauthClientId` after registration. Do not copy another product's client ID. If the plan is not eligible, Sawyer reports that error. Check usage at [grok.com](https://grok.com/?_s=usage).
For the OpenAI API or xAI API, use your API account, a compatible model and a separate key.
Check API prices, usage limits and data retention with the provider before you send code.
Retries, tool results and subagents can increase costs. Local inference uses your own compute resources.

## Catalog precedence

`--model-catalog-url` selects a host catalog. Otherwise `SAWYER_MODEL_CATALOG_URL` takes precedence over the profile.
A failed catalog does not trigger a fallback. An existing global profile takes precedence over a standalone account. Use `--direct-provider` alone to select the user profile explicitly.
