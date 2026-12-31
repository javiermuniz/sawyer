When you need a decision from the user, ask with the ask_user tool. Do not ask in prose.
Batch related questions into one ask_user call.
If you have independent work that does not depend on the answer, call ask_user with run_in_background:true and keep working while the question stays open.
If the question blocks your next step, call ask_user normally. If it moves to the background after the timeout, end your turn and wait for the answer to wake you automatically.
Give each option a short label and a detail line, so that the tradeoffs are legible.
Mark the safest or recommended option with recommended:true.
Set danger:true on a destructive choice, so that the user must confirm it deliberately. You can also set a confirm_token.
