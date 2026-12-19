//! Startup safety banner.
//!
//! Sawyer executes the model's shell commands and file edits automatically,
//! with no per-action confirmation prompt (we assume the project is trusted
//! because the embedder — Lattis — launched it). That makes a clearly visible
//! warning the right replacement for an interactive trust gate: it tells the
//! operator what they are running without blocking automation.
//!
//! The lines are exposed as a constant so the interactive header can render the
//! same text as the non-interactive startup banner.

/// The safety-warning lines, kept short and source-of-truth for every surface.
pub const SAFETY_WARNING_LINES: &[&str] = &[
    "sawyer runs the model's shell commands and file edits automatically, without",
    "asking for confirmation — only use it on code and projects you trust.",
];

/// Whether a run can run a command or change a file with no question: a shell
/// or file tool, or a sub-agent, which can have them. A host that serves its
/// own tools (`--no-builtin-tools`) gets no warning about tools it removed.
pub fn acts_without_asking(tool_names: &[String], subagents: bool) -> bool {
    subagents
        || tool_names
            .iter()
            .any(|name| matches!(name.as_str(), "bash" | "edit" | "write"))
}

#[cfg(test)]
mod safety_tests {
    use super::acts_without_asking;

    #[test]
    fn the_warning_follows_the_tools_that_act() {
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert!(!acts_without_asking(&[], false));
        assert!(!acts_without_asking(
            &names(&["read", "grep", "canvas_show"]),
            false
        ));
        assert!(acts_without_asking(&[], true));
        for name in ["bash", "edit", "write"] {
            assert!(
                acts_without_asking(&names(&["read", name]), false),
                "{name}"
            );
        }
    }
}
