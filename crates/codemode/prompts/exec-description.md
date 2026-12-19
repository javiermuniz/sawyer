`exec` runs a {language} script in a sandbox, not a shell command. The script calls tools as async functions on the global `tools` object. You get only the script result: the value of the last expression and the `console.log` output.

Rules:
- Top-level `await` is available. Use `Promise.all` to run independent calls at the same time.{alone}
- Each tool function takes one arguments object and returns the text output of the tool as a string. It throws an `Error` if the tool fails.{mcp}
- A tool call can need a permission. The script waits for it. If the permission is denied, the call throws an `Error` with `permission denied` in its message. Catch it if the script can continue without that call.
- The text is the same text that a direct tool call gives you. It can hold notices, for example "No matches found.", and the tool can truncate it. Check the text before you use it as data.
- End the script with the expression to return. Do not use a top-level `return`.
- Return only the data you need. Output above {output_size} or {output_lines} lines is truncated.{full_output}
- The sandbox has no file system, network, timers, or modules. Use {access} for all access. No state stays between scripts.
- Limits for each script: {timeout_secs} seconds, {memory} of memory, and {max_tool_calls} tool calls. At most {parallel_calls} tool calls run at the same time.{mcp_end}
- If a script fails, the result lists each tool call of the script with its state. A call with the state `completed`, `failed`, or `result unknown` can have an effect that stays. Read the list before you run the script again.

API:
{declarations}{mcp_notes}
