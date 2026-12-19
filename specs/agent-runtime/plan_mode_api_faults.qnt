// The old rules of plan_mode_api.qnt: one module for each fault.
//
// These modules are not in plan_mode_api.qnt. See the comment in
// code_mode_display_faults.qnt.
// A run had the tools of the mode at its start. A change of the mode
// changed nothing in a live run.
module plan_mode_api_run_tools { import plan_mode_api_protocol(FAULT="run_tools",RUNTIME_FAULT="none").* from "./plan_mode_api" }
// `exec` was made one time, from the full list of the tools.
module plan_mode_api_built_once { import plan_mode_api_protocol(FAULT="built_once",RUNTIME_FAULT="none").* from "./plan_mode_api" }
// `exec` was made one time. Plan mode removed tools from its script API.
module plan_mode_api_narrowed_in_place { import plan_mode_api_protocol(FAULT="narrowed_in_place",RUNTIME_FAULT="none").* from "./plan_mode_api" }
// The read-only view had no `exec`.
module plan_mode_api_no_script_in_plan { import plan_mode_api_protocol(FAULT="no_script_in_plan",RUNTIME_FAULT="none").* from "./plan_mode_api" }
// The script API followed the mode during a script.
module plan_mode_api_live_mode { import plan_mode_api_protocol(FAULT="live_mode",RUNTIME_FAULT="none").* from "./plan_mode_api" }
// `exec` had the tools of the full list, and a call of a script started
// them with no call to the runtime.
module plan_mode_api_held_tools { import plan_mode_api_protocol(FAULT="held_tools",RUNTIME_FAULT="none").* from "./plan_mode_api" }
// A call of a script had the list at the start of its script. This is the
// old rule `parent_list` of the runtime model: a second check for the calls
// of a script, with a different result.
module plan_mode_api_script_list { import plan_mode_api_protocol(FAULT="none",RUNTIME_FAULT="parent_list").* from "./plan_mode_api" }
// The refusal of a call in plan mode had the cause of a wrong tool name.
// This is the old rule `unknown_cause` of the runtime model.
module plan_mode_api_no_reason { import plan_mode_api_protocol(FAULT="none",RUNTIME_FAULT="unknown_cause").* from "./plan_mode_api" }
// The controller started a call with a dispatch reservation after a change
// of the list. This is the old rule `stale_start` of the runtime model: a
// `write` call with a reservation from agent mode started in plan mode.
module plan_mode_api_reserved_start { import plan_mode_api_protocol(FAULT="none",RUNTIME_FAULT="stale_start").* from "./plan_mode_api" }
