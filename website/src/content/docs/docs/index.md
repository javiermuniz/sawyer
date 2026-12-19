---
title: Quickstart
description: Review a short JavaScript function with Sawyer.
---

Start with [installation, sign-in and a first prompt](/install/). These examples use `sawyer`. For the beta, keep the same terminal open. Replace `sawyer` with `"$SAWYER"` on macOS or Linux, or `& $SAWYER` in PowerShell.

## Offline demo

If you have a trusted development checkout, [build Sawyer](/install/) first. From the repository root, use Node.js 24 to run:

```sh
node website/scripts/demo.mjs ./target/debug/sawyer
```

On Windows, append `.exe` to the executable path. This demo uses a fixed local reply. It checks the empty cart example without credentials or paid requests.

## Use a model

The steps below use a real model. Check the provider and billing rules before sending a prompt.

1. [Install Sawyer](/install/).
2. Run `sawyer login` or [configure a model](/docs/providers/) in your user settings.
3. Open a terminal in an empty, trusted directory.
4. Check your setup:

```sh
sawyer --version
sawyer --list-models
```

The second command lists available models. A remote account can contact its provider. A fixed profile does not test the network or your key.

## Review a file

Save this example as `total.js`:

```js
const total = items =>
  items.reduce((a, b) => a + b)
```

Run the command from the [homepage](/):

```sh
sawyer --no-tools -p @total.js "Fix the empty cart. Show only the diff."
```

Sawyer sends the file with your prompt. `--no-tools` prevents tool calls, so Sawyer cannot apply the patch.
Model responses vary. Look for an initial value of `0` in the `reduce` call.
Without it, an empty array causes an exception.

Apply the change yourself. If Node.js is available, test both cases in its console:

```js
const total = items => items.reduce((a, b) => a + b, 0)
console.assert(total([]) === 0)
console.assert(total([3, 4]) === 7)
```

Next, try a [terminal session](/docs/terminal/) with selected tools.
