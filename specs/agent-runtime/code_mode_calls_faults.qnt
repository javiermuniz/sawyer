// The old rules of code_mode_calls.qnt: one module for each fault.
//
// These modules are not in code_mode_calls.qnt. The Quint tool sends each
// module of a model file, and of each file that the model imports, to the
// checker, and that text has a size limit. See specs/one_main.py of the
// runtime.
module code_mode_calls_skip { import code_mode_protocol(policy="host", fault="skip", places=2).* from "./code_mode_calls" }
module code_mode_calls_no_auto_deny { import code_mode_protocol(policy="host", fault="no_auto_deny", places=2).* from "./code_mode_calls" }
module code_mode_calls_late_allow { import code_mode_protocol(policy="host", fault="late_allow", places=2).* from "./code_mode_calls" }
module code_mode_calls_lost_question { import code_mode_protocol(policy="host", fault="lost_question", places=2).* from "./code_mode_calls" }
module code_mode_calls_leak { import code_mode_protocol(policy="host", fault="leak", places=2).* from "./code_mode_calls" }
module code_mode_calls_api { import code_mode_protocol(policy="host", fault="api", places=2).* from "./code_mode_calls" }
module code_mode_calls_late_call { import code_mode_protocol(policy="host", fault="late_call", places=2).* from "./code_mode_calls" }
module code_mode_calls_count_wait { import code_mode_protocol(policy="host", fault="count_wait", places=2).* from "./code_mode_calls" }
module code_mode_calls_over_time { import code_mode_protocol(policy="host", fault="over_time", places=2).* from "./code_mode_calls" }
module code_mode_calls_waiting_answer { import code_mode_protocol(policy="host", fault="waiting_answer", places=2).* from "./code_mode_calls" }
module code_mode_calls_late_success { import code_mode_protocol(policy="host", fault="late_success", places=2).* from "./code_mode_calls" }
module code_mode_calls_stop_beside_tool { import code_mode_protocol(policy="host", fault="stop_beside_tool", places=2).* from "./code_mode_calls" }
// The old rules of a call that waits for a place. They need a model with one place.
module code_mode_calls_queue_over_time { import code_mode_protocol(policy="host", fault="queue_over_time", places=1).* from "./code_mode_calls" }
module code_mode_calls_queue_after_signal { import code_mode_protocol(policy="host", fault="queue_after_signal", places=1).* from "./code_mode_calls" }
module code_mode_calls_queue_leak { import code_mode_protocol(policy="host", fault="queue_leak", places=1).* from "./code_mode_calls" }
// The old rules of the failure report.
module code_mode_calls_report_at_stop { import code_mode_protocol(policy="host", fault="report_at_stop", places=2).* from "./code_mode_calls" }
module code_mode_calls_report_from_message { import code_mode_protocol(policy="host", fault="report_from_message", places=2).* from "./code_mode_calls" }
// The old rules of `write`, of a tool of an MCP server, and of `exec` beside them.
module code_mode_calls_write_parallel { import code_mode_protocol(policy="host", fault="write_parallel", places=2).* from "./code_mode_calls" }
module code_mode_calls_exclusive_script { import code_mode_protocol(policy="host", fault="exclusive_script", places=2).* from "./code_mode_calls" }
module code_mode_calls_error_is_known { import code_mode_protocol(policy="host", fault="error_is_known", places=2).* from "./code_mode_calls" }
module code_mode_calls_early_unknown { import code_mode_protocol(policy="host", fault="early_unknown", places=2).* from "./code_mode_calls" }
module code_mode_calls_own_effect { import code_mode_protocol(policy="host", fault="own_effect", places=2).* from "./code_mode_calls" }
module code_mode_calls_waiting_as_failed { import code_mode_protocol(policy="host", fault="waiting_as_failed", places=2).* from "./code_mode_calls" }
module code_mode_calls_abort_ignored { import code_mode_protocol(policy="host", fault="abort_ignored", places=2).* from "./code_mode_calls" }
module code_mode_calls_start_after_abort { import code_mode_protocol(policy="host", fault="start_after_abort", places=2).* from "./code_mode_calls" }
module code_mode_calls_immediate_close { import code_mode_protocol(policy="host", fault="immediate_close", places=2).* from "./code_mode_calls" }
module code_mode_calls_calls_immediate_close { import code_mode_protocol(policy="host", fault="calls_immediate_close", places=2).* from "./code_mode_calls" }
module code_mode_calls_ignore_limit { import code_mode_protocol(policy="host", fault="ignore_limit", places=2).* from "./code_mode_calls" }
module code_mode_calls_late_entry { import code_mode_protocol(policy="host", fault="late_entry", places=2).* from "./code_mode_calls" }
module code_mode_calls_early_scan { import code_mode_protocol(policy="host", fault="early_scan", places=2).* from "./code_mode_calls" }
