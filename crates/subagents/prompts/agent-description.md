Delegate an isolated or explicitly requested task to a child, or resume a previous child. `agent` always runs in the background and returns a job ID immediately. Output arrives automatically when done. Use `manage_job` to inspect or cancel, and `steer_subagent` to redirect a running child.

Available agent types:
{types}

Give the child a short (3–5 word) `description` for the UI. Summarize its result for the user. If the child edited code, check the changes before you report completion.
