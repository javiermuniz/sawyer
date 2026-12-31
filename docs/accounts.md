# Standalone accounts

Use `sawyer login` in a terminal. An empty first launch also offers setup. Press Enter to cancel the menu. Existing user profiles do not need migration.

## Choose a source

| Command | Authentication and billing |
| --- | --- |
| `sawyer login chatgpt personal` | Continue with ChatGPT. This uses an eligible ChatGPT plan, not a paid API key. |
| `sawyer login grok personal` | Continue with Grok. This uses an eligible SuperGrok, X Premium, or X subscription plan, not a paid API key. |
| `sawyer login openrouter work` | Enter an OpenRouter key at the hidden prompt. OpenRouter charges the key owner. |
| `sawyer login openrouter work --browser` | Use OpenRouter PKCE to issue a new API key. Set spending and expiry limits before consent. |
| `sawyer login openai lab` | Enter an OpenAI API key. This uses separate API billing. |
| `sawyer login xai labx` | Enter an xAI API key. This uses separate API billing. |
| `sawyer login anthropic lab2` | Enter an Anthropic API key. This uses separate API billing. |
| `sawyer login local` | Supply a URL without credentials, protocol, model, context window and output limit. |

Use another name for each account or workspace. A new login under an existing name replaces that account after validation. A name cannot change providers.

For automation, set `OPENROUTER_API_KEY`, `OPENAI_API_KEY`, `XAI_API_KEY` or `ANTHROPIC_API_KEY` through a secret manager. Run the matching login with `--env` instead of the hidden prompt. Sawyer saves the variable name by provider, not the value. An environment key alone never overrides an account.

`--model-catalog-url` or a launcher catalog takes precedence. `--direct-provider` selects the existing global `providerProfile`. Without a catalog, the global profile precedes standalone accounts. An invalid selected source stops startup. A project cannot supply an account, credential, or inference endpoint. A managed launch never starts standalone setup. `sawyer acp --login` retains the editor profile workflow.

## Remote login

Use a private terminal on a trusted machine that you control. Use this option only for an eligible, self-hosted installation. It does not authorize a hosted service to use your plan.

```sh
sawyer login chatgpt personal --remote
sawyer login grok personal --remote
sawyer login openrouter work --remote
```

1. Run the command for one provider. Open the displayed link on your trusted browser device.
2. Check the provider origin and the selected account. Approve only a sign-in that you started.
3. Return to the same terminal. Paste the provider response only at the hidden prompt.

   - **ChatGPT:** After consent, your browser redirects to `http://127.0.0.1:PORT/auth/callback`. The page might not load. Copy the full URL from the address bar, including the query string. A code alone cannot identify the registration. Sawyer checks the exact redirect and state. It never requests the pasted URL.
   - **OpenRouter:** Set a spending limit and expiry before approval. Paste the one-time authorization code, not an API key. OpenRouter binds the code to this login through PKCE.
   - **Grok:** Open the printed link on your trusted browser device. Enter the printed code. Approve only a sign-in that you started. Do not paste tokens. Sawyer polls xAI until you approve or the code expires.

4. Run `sawyer auth status`. Check discovery with `sawyer --list-models`.

Press Enter at an empty prompt to cancel. Sawyer rejects input after ten minutes. If a code expires, start a new login.

`--remote` does not start a browser or a network listener. It requires an interactive terminal and an explicit provider. Do not combine it with `--env` or `--browser`. A managed agent cannot use this command. Credentials stay on the machine running Sawyer. Check the storage requirements below before consent.

Keep links, callback URLs and codes out of chat, commands, logs and shared clipboards. Hidden input cannot protect you from a terminal recorder. Clear clipboard history after sign-in. Revoke unused OpenRouter keys in the provider dashboard.

## Inspect and change accounts

In Sawyer 0.2.0, run `sawyer doctor` to check local settings and the selected source. It does not open the keyring, contact a provider or start tools. It checks for required environment variables without printing their values. It cannot establish that a stored credential is valid. The published `v0.2.0-beta.1` does not have this command. Use `sawyer auth status` on that version instead.

```sh
sawyer auth status
sawyer auth use work
sawyer auth doctor
sawyer --list-models
sawyer auth model MODEL_ID
sawyer --no-tools -p "Reply with OK"
```

`sawyer auth doctor` checks the active standalone account and can contact the provider for model discovery. It does not send an inference request. The last command can incur charges. Replace `MODEL_ID` with an exact ID. To discard an unavailable selection, run `sawyer auth model --clear`. OpenRouter lists tool-capable routes with advertised prices per million tokens. Actual prices and tool availability depend on routing. Sawyer sends a versioned User-Agent, not attribution or referral headers.

Use `/account`, `/model`, `/doctor`, `/login` and `/logout` in a standalone account session. Start a new session after you change accounts. A resumed session can send prior messages and tool results to your selected provider. Do not switch providers on private history without permission.

## Credential storage

The OS vault stores a random wrapping key for each account. Sawyer stores an authenticated encrypted record in the user configuration directory under `accounts/`. The OS vault is Keychain on macOS, Credential Manager on Windows, or Secret Service on Linux. Unlock it before use. Account metadata includes registration IDs and model preferences. Avoid identifying account names. Use an absolute, private `SAWYER_CONFIG_DIR`, never a shared checkout.

If a Unix host has no vault, prefer `--env`. Only if necessary, set `SAWYER_CREDENTIAL_STORE=file` for login and subsequent runs. This explicitly selects **plaintext** files with mode `0600` under a `0700` directory. Do not sync, commit or share that directory. The fallback is not available on Windows. File permissions cannot protect against other processes with your user privileges. See [tool trust](tool-trust.md) and [privacy](privacy.md).

Run `sawyer logout NAME` for local sign-out. Unset environment variables separately. Revoke API keys in the provider dashboard. ChatGPT and Grok sign-out request remote revocation and keep the registration for the next login. If revocation fails, disconnect Sawyer in the provider settings. Use `sawyer auth forget NAME` to remove the registration too. Stop other sessions before rotating or revoking credentials. Sign-out cannot retract an in-flight request.

## Grok subscription

Grok sign-in uses the OAuth 2.0 device-code flow against `https://auth.x.ai`. The browser flow opens the verification page. The remote flow prints the same page and a short code. Both flows poll the token endpoint. Sawyer does not start a loopback listener for Grok.

xAI requires a registered OAuth client. xAI has not issued a public client ID for Sawyer. Set `SAWYER_XAI_OAUTH_CLIENT_ID` or `xaiOauthClientId` in the user `settings.json` after xAI registers Sawyer. A project file cannot supply this value. Do not copy a client ID from another product. Until a Sawyer client exists, use `sawyer login xai`.

Sawyer stores the access token, refresh token, expiry and client registration like other account credentials. It never logs tokens, device codes or refresh responses. Refresh runs under the account lock. If xAI returns a new refresh token, Sawyer stores the new value before another process can refresh.

The subscription token calls `https://cli-chat-proxy.grok.com/v1/responses`. `GET /v1/models` lists Grok language models. If the plan is not eligible, Sawyer reports that error and does not keep the new account. An xAI API key uses `https://api.x.ai` and separate billing.

## ChatGPT preview

This integration targets [local open-source clients](https://developers.openai.com/siwc/token-sharing-open-source). Check current eligibility before a live test or distribution. It does not establish permission for a hosted or commercial client. Do not enable it on behalf of another application. Never copy credentials from Codex or another application.

The browser flow uses a fresh loopback port, state, nonce, and S256 verifier. The issued client ID and validated subject identify a registration. Sawyer checks the OpenAI issuer, RS256 signature, audience, nonce, expiry and plan grant. It retains no browser credentials. Refreshes serialize across processes. A failed or expired grant never selects a paid key.

`GET /v1/models` supplies visible plan models. `POST /v1/responses` uses explicit history, `store: false`, `stream: true`, instructions and namespaced tools. The adapter omits temperature and output caps. It does not use server conversation state or server compaction. Local context compaction can require more inference. Only `response.completed` permits success and tool execution. [Manage usage](https://chatgpt.com/settings/usage) if a plan limit interrupts the stream.

## Live qualification procedure

These checks require an eligible installation, account owner consent, and an approved spending limit. Offline tests do not establish live access.

1. Use an empty disposable home, private vault, and synthetic repository. Record the OS, version, source SHA, and start time. Do not capture secrets, browser URLs, or raw traffic.
2. Start `sawyer login chatgpt personal`. Deny consent. Check that the previous account remains unchanged. Repeat with consent. Check the billing indicator and usage link.
3. List models. Select an available model. Run the no-tools prompt above. Check streamed text, completion and usage. Record the elapsed time to the first completed task.
4. Create `sample.txt` with a synthetic marker. Start `sawyer --tools read -i`. Request one read of `sample.txt`. Ask for the marker again. Check the tool result, continuation, and history after resume.
5. Cancel a response. Check for no subsequent tool execution. Exercise compaction and restart. Open two sessions near expiry. Check renewal and the next restart. Test a second workspace with a distinct account name.
6. Sign out. Check remote revocation and return login. Test offline sign-out separately. Remove the disposable grant in provider settings.
7. Repeat Grok sign-in only after xAI issues a Sawyer client ID. Deny consent. Check that the previous account remains unchanged. Repeat with an eligible plan. Check the billing indicator. Repeat with an ineligible plan and check the error. Repeat with `sawyer login xai` and `XAI_API_KEY`.
8. Repeat with a restricted OpenRouter key and an approved route. Change models. Check reasoning, image support, and tool results where advertised. Test denial with a revoked key. Use fixtures for credit and rate errors. Do not exhaust real credit.
9. Check vault deletion, terminal history, sessions, logs and subprocess environments for unexpected credential exposure. Record only redacted results. Stop on any mismatch.
