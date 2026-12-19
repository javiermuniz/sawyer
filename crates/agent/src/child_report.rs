//! Model-visible report shared by a live child notification and restart recovery.
use std::fmt::Write;

/// Error message used when a child run stops at the output-token cap with no answer.
pub const TRUNCATED_EMPTY: &str = include_str!("../prompts/truncated-empty.md");

pub struct ChildReport<'a> {
    pub id: &'a str,
    pub display: &'a str,
    pub kind: &'a str,
    pub description: &'a str,
    pub status: &'a str,
    pub result: Option<&'a str>,
    pub error: Option<&'a str>,
    pub transcript: Option<&'a str>,
}

impl ChildReport<'_> {
    pub fn write(&self, out: &mut String) {
        let _ = writeln!(out, "agent: {} ({})", self.display, self.kind);
        let _ = writeln!(out, "description: {}", self.description);
        let _ = writeln!(out, "status: {}", self.status);
        let _ = writeln!(out, "id: {}", self.id);
        if let Some(text) = self.result {
            let _ = write!(out, "\nresult:\n{text}\n");
        }
        if let Some(error) = self.error {
            let _ = write!(out, "\nerror: {error}\n");
        }
        if let Some(path) = self.transcript {
            let _ = write!(out, "\ntranscript: {path}\n");
        }
    }
}

pub fn group(count: usize, mut write_report: impl FnMut(usize, &mut String)) -> String {
    let mut out = String::from("<task-notification>\n");
    if count == 1 {
        out.push_str("A background sub-agent has finished.\n");
    } else {
        let _ = writeln!(out, "{count} background sub-agents have finished.");
    }
    for index in 0..count {
        if count > 1 {
            let _ = write!(out, "\n--- agent {} of {count} ---\n", index + 1);
        }
        write_report(index, &mut out);
    }
    out.push_str("</task-notification>");
    out
}
