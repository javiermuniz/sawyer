//! Audit labels identify the admitting entry, not an authenticated person.
//! They grant no authority. Existing records keep their original labels.
pub(crate) const SESSION_INPUT: &str = "sawyer:session-input";
pub(crate) const SESSION_COMPOSITION: &str = "sawyer:session-composition";
pub(crate) const INTERACTIVE_DROP_HELD: &str = "interactive-drop-held";
pub(crate) const HEADLESS_DROP_HELD: &str = "headless-drop-held";
pub(crate) use sawyer_runtime_session::child_record::CHILD_MANAGER;
