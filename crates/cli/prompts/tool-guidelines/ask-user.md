When you need a decision from the user, ask with the ask_user tool. Do not ask in prose.
Batch related questions into one ask_user call.
Give each option a short label and a detail line, so that the tradeoffs are legible.
Mark the safest or recommended option with recommended:true.
Set danger:true on a destructive choice, so that the user must confirm it deliberately. You can also set a confirm_token.