// The old rules of code_mode_display.qnt: one module for each fault.
//
// These modules are not in code_mode_display.qnt. The Quint tool sends each
// module of a model file, and of each file that the model imports, to the
// checker, and that text has a size limit. See specs/one_main.py of the
// runtime.
module code_mode_display_ask_first { import code_mode_display_protocol(POLICY="host", FAULT="ask_first", PLACES=2).* from "./code_mode_display" }
module code_mode_display_orphan_child { import code_mode_display_protocol(POLICY="host", FAULT="orphan_child", PLACES=2).* from "./code_mode_display" }
module code_mode_display_double_announce { import code_mode_display_protocol(POLICY="host", FAULT="double_announce", PLACES=2).* from "./code_mode_display" }
module code_mode_display_no_close { import code_mode_display_protocol(POLICY="host", FAULT="no_close", PLACES=2).* from "./code_mode_display" }
module code_mode_display_early_child { import code_mode_display_protocol(POLICY="host", FAULT="early_child", PLACES=2).* from "./code_mode_display" }
module code_mode_display_late_child { import code_mode_display_protocol(POLICY="host", FAULT="late_child", PLACES=2).* from "./code_mode_display" }
module code_mode_display_keep_held { import code_mode_display_protocol(POLICY="host", FAULT="keep_held", PLACES=2).* from "./code_mode_display" }
module code_mode_display_each_read { import code_mode_display_protocol(POLICY="host", FAULT="each_read", PLACES=2).* from "./code_mode_display" }
module code_mode_display_update_first { import code_mode_display_protocol(POLICY="host", FAULT="update_first", PLACES=2).* from "./code_mode_display" }
module code_mode_display_close_again { import code_mode_display_protocol(POLICY="host", FAULT="close_again", PLACES=2).* from "./code_mode_display" }
module code_mode_display_early_response { import code_mode_display_protocol(POLICY="host", FAULT="early_response", PLACES=2).* from "./code_mode_display" }
module code_mode_display_stale_opened { import code_mode_display_protocol(POLICY="host", FAULT="stale_opened", PLACES=2).* from "./code_mode_display" }
module code_mode_display_prompt_announce { import code_mode_display_protocol(POLICY="host", FAULT="prompt_announce", PLACES=2).* from "./code_mode_display" }
module code_mode_display_session_announce { import code_mode_display_protocol(POLICY="host", FAULT="session_announce", PLACES=2).* from "./code_mode_display" }
// The old rule of the final update of a call with an unknown result.
module code_mode_display_unknown_as_ended { import code_mode_display_protocol(POLICY="host", FAULT="unknown_as_ended", PLACES=2).* from "./code_mode_display" }
