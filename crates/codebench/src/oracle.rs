//! Deterministic checks of a run: the final answer and the final workspace.
//!
//! The harness uses no model to grade a run. Each task gives an [`Oracle`]
//! with the expected answer and the expected workspace state.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::Path;

/// The last part of each task prompt. It gives the answer form that
/// [`extract_answer`] reads.
pub const ANSWER_INSTRUCTION: &str = "End your reply with one line in this form:\n\
ANSWER: <value>\n\
Write only the value after `ANSWER:`.";

/// The expected final answer of a task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expected {
    /// A whole number.
    Integer(i64),
    /// A file path relative to the workspace. `./` and `\` do not matter.
    Path(String),
    /// A text value. The comparison is exact.
    Text(String),
}

impl Expected {
    /// True if `answer` is the expected value. `answer` comes from
    /// [`extract_answer`].
    pub fn matches(&self, answer: &str) -> bool {
        match self {
            Self::Integer(expected) => answer.parse::<i64>().is_ok_and(|value| value == *expected),
            Self::Path(expected) => normal_path(answer) == normal_path(expected),
            Self::Text(expected) => answer == expected,
        }
    }
}

impl fmt::Display for Expected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integer(value) => write!(f, "{value}"),
            Self::Path(value) | Self::Text(value) => f.write_str(value),
        }
    }
}

fn normal_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    path.strip_prefix("./").unwrap_or(&path).to_owned()
}

/// The expected workspace state after a run.
///
/// A task for the write tools adds a variant here, for example a list of
/// files with their expected text. [`Oracle::check`] gets the workspace path,
/// so the new variant can read the final files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateCheck {
    /// The run must leave the workspace as the fixture made it. Each
    /// read-only task uses this check.
    Unchanged,
    /// The same rule as [`StateCheck::Unchanged`], but the check does not
    /// read the entry with this name at the top level of the workspace.
    ///
    /// A task whose fixture is a git repository gives `.git` here. A `git`
    /// command that only reads can write there: `git status` writes the
    /// index. Thus this check does not see a new commit.
    UnchangedOutside(&'static str),
}

impl StateCheck {
    /// Read the part of `workspace` that this check compares. The harness
    /// takes this snapshot of the new fixture, and [`Oracle::check`] compares
    /// it with the workspace after the run.
    pub fn snapshot(&self, workspace: &Path) -> io::Result<Snapshot> {
        match self {
            Self::Unchanged => Snapshot::take(workspace),
            Self::UnchangedOutside(name) => Snapshot::take_outside(workspace, name),
        }
    }
}

/// The reason why a run did not pass its oracle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The final message has no `ANSWER:` line.
    NoAnswer,
    /// The answer is not the expected value.
    WrongAnswer,
    /// The workspace is not in the expected state.
    WorkspaceChanged,
}

impl Failure {
    /// The name of this failure in the result records.
    pub fn code(self) -> &'static str {
        match self {
            Self::NoAnswer => "no_answer",
            Self::WrongAnswer => "wrong_answer",
            Self::WorkspaceChanged => "workspace_changed",
        }
    }
}

/// The deterministic check of one task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Oracle {
    pub answer: Expected,
    pub state: StateCheck,
}

impl Oracle {
    /// An oracle for a read-only task: the answer must be `answer`, and the
    /// workspace must not change.
    pub fn read_only(answer: Expected) -> Self {
        Self {
            answer,
            state: StateCheck::Unchanged,
        }
    }

    /// Check one run. `before` is the snapshot of the new fixture from
    /// [`StateCheck::snapshot`], and `final_text` is the text of the last
    /// assistant message.
    ///
    /// An `Err` is a failure to read the workspace, not a failed run.
    pub fn check(
        &self,
        before: &Snapshot,
        workspace: &Path,
        final_text: &str,
    ) -> io::Result<Result<(), Failure>> {
        let Some(answer) = extract_answer(final_text) else {
            return Ok(Err(Failure::NoAnswer));
        };
        if !self.answer.matches(&answer) {
            return Ok(Err(Failure::WrongAnswer));
        }
        if self.state.snapshot(workspace)? != *before {
            return Ok(Err(Failure::WorkspaceChanged));
        }
        Ok(Ok(()))
    }
}

/// The value of the last `ANSWER:` line in `text`.
///
/// Markdown marks around the label or the value are ignored, and so is one
/// full stop after the value. The marks include `<` and `>`, because a model
/// can copy them from the form `ANSWER: <value>`. `None` means that no line has a value.
pub fn extract_answer(text: &str) -> Option<String> {
    const LABEL: &str = "answer:";
    let mark = |c: char| c.is_whitespace() || matches!(c, '*' | '`' | '"' | '\'' | '<' | '>' | '#');
    text.lines().rev().find_map(|line| {
        let line = line.trim_start_matches(mark);
        let label = line.get(..LABEL.len())?;
        if !label.eq_ignore_ascii_case(LABEL) {
            return None;
        }
        let mut value = line[LABEL.len()..].trim_matches(mark);
        if let Some(short) = value.strip_suffix('.') {
            value = short.trim_matches(mark);
        }
        (!value.is_empty()).then(|| value.to_owned())
    })
}

/// The files and directories of a workspace with their contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot(BTreeMap<String, Vec<u8>>);

impl Snapshot {
    /// Read the tree below `root`.
    pub fn take(root: &Path) -> io::Result<Self> {
        Self::read(root, None)
    }

    /// Read the tree below `root`, but not the entry of `root` with the name
    /// `skip`. An entry with that name at a lower level is in the snapshot.
    pub fn take_outside(root: &Path, skip: &str) -> io::Result<Self> {
        Self::read(root, Some(skip))
    }

    fn read(root: &Path, skip: Option<&str>) -> io::Result<Self> {
        let mut entries = BTreeMap::new();
        collect(root, "", skip, &mut entries)?;
        Ok(Self(entries))
    }
}

/// Add the entries of `dir` to `entries`. `skip` names an entry of `dir`
/// itself that stays out, with all that is below it.
fn collect(
    dir: &Path,
    prefix: &str,
    skip: Option<&str>,
    entries: &mut BTreeMap<String, Vec<u8>>,
) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        if skip.is_some_and(|skip| file_name == skip) {
            continue;
        }
        let name = format!("{prefix}{}", file_name.to_string_lossy());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            // The `/` keeps a directory apart from an empty file.
            entries.insert(format!("{name}/"), Vec::new());
            collect(&entry.path(), &format!("{name}/"), None, entries)?;
        } else if kind.is_symlink() {
            let target = std::fs::read_link(entry.path())?;
            entries.insert(
                format!("{name}@"),
                target.to_string_lossy().into_owned().into_bytes(),
            );
        } else {
            entries.insert(name, std::fs::read(entry.path())?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_answer_reads_the_last_answer_line() {
        assert_eq!(extract_answer("ANSWER: 42").as_deref(), Some("42"));
        assert_eq!(
            extract_answer("I counted.\nANSWER: 3\nNo, 4.\nANSWER: 4\n").as_deref(),
            Some("4")
        );
        assert_eq!(
            extract_answer("answer:   src/a.rs  ").as_deref(),
            Some("src/a.rs")
        );
    }

    #[test]
    fn extract_answer_ignores_markdown_marks_and_one_full_stop() {
        for text in [
            "**ANSWER:** 42",
            "**ANSWER: 42**",
            "ANSWER: `42`",
            "> ANSWER: \"42\".",
            "### Answer: 42.",
            "  ANSWER: `42`.",
            "ANSWER: <42>",
            "**ANSWER:** <42>.",
        ] {
            assert_eq!(extract_answer(text).as_deref(), Some("42"), "{text}");
        }
        // A full stop inside the value stays.
        assert_eq!(
            extract_answer("ANSWER: `a.b.rs`").as_deref(),
            Some("a.b.rs")
        );
    }

    #[test]
    fn extract_answer_needs_the_label_at_the_start_of_a_line_and_a_value() {
        assert_eq!(extract_answer("The answer is 42."), None);
        assert_eq!(extract_answer("My ANSWER: 42"), None);
        assert_eq!(extract_answer("ANSWER:"), None);
        assert_eq!(extract_answer("ANSWER: ``"), None);
        assert_eq!(extract_answer(""), None);
        // The label length is in bytes. A short line with wide characters
        // must not cause a panic.
        assert_eq!(extract_answer("ééé"), None);
        assert_eq!(extract_answer("answerééé: 1"), None);
    }

    #[test]
    fn expected_values_compare_by_kind() {
        assert!(Expected::Integer(12).matches("12"));
        assert!(!Expected::Integer(12).matches("12 items"));
        assert!(!Expected::Integer(12).matches("13"));
        assert!(Expected::Path("src/a.rs".into()).matches("./src/a.rs"));
        assert!(Expected::Path("src/a.rs".into()).matches("src\\a.rs"));
        assert!(!Expected::Path("src/a.rs".into()).matches("src/b.rs"));
        assert!(Expected::Text("cobalt".into()).matches("cobalt"));
        assert!(!Expected::Text("cobalt".into()).matches("Cobalt"));
        assert_eq!(Expected::Integer(7).to_string(), "7");
        assert_eq!(Expected::Path("a/b".into()).to_string(), "a/b");
    }

    #[test]
    fn platform_check_reports_each_failure_and_a_pass() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/a.txt"), "one\n").unwrap();
        let before = Snapshot::take(dir.path()).unwrap();
        let oracle = Oracle::read_only(Expected::Integer(3));
        let check = |text: &str| oracle.check(&before, dir.path(), text).unwrap();

        assert_eq!(check("ANSWER: 3"), Ok(()));
        assert_eq!(check("It is 3."), Err(Failure::NoAnswer));
        assert_eq!(check("ANSWER: 4"), Err(Failure::WrongAnswer));

        // A changed file, a new file, a new directory, and a removed file
        // each fail the state check.
        std::fs::write(dir.path().join("sub/a.txt"), "two\n").unwrap();
        assert_eq!(check("ANSWER: 3"), Err(Failure::WorkspaceChanged));
        std::fs::write(dir.path().join("sub/a.txt"), "one\n").unwrap();
        assert_eq!(check("ANSWER: 3"), Ok(()));

        std::fs::write(dir.path().join("new.txt"), "").unwrap();
        assert_eq!(check("ANSWER: 3"), Err(Failure::WorkspaceChanged));
        std::fs::remove_file(dir.path().join("new.txt")).unwrap();

        std::fs::create_dir(dir.path().join("new")).unwrap();
        assert_eq!(check("ANSWER: 3"), Err(Failure::WorkspaceChanged));
        std::fs::remove_dir(dir.path().join("new")).unwrap();

        std::fs::remove_file(dir.path().join("sub/a.txt")).unwrap();
        assert_eq!(check("ANSWER: 3"), Err(Failure::WorkspaceChanged));
        // The answer check comes first.
        assert_eq!(check("ANSWER: 4"), Err(Failure::WrongAnswer));
    }

    #[test]
    fn platform_a_check_outside_one_entry_ignores_only_that_entry() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let full = dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        };
        write(".git/index", "one");
        write("sub/.git/index", "one");
        write("a.txt", "one");
        let oracle = Oracle {
            answer: Expected::Integer(3),
            state: StateCheck::UnchangedOutside(".git"),
        };
        let before = oracle.state.snapshot(dir.path()).unwrap();
        let check = || oracle.check(&before, dir.path(), "ANSWER: 3").unwrap();
        assert_eq!(check(), Ok(()));
        let all = Oracle::read_only(Expected::Integer(3));
        let all_before = all.state.snapshot(dir.path()).unwrap();
        let check_all = || all.check(&all_before, dir.path(), "ANSWER: 3").unwrap();
        assert_eq!(check_all(), Ok(()));

        // A changed file and a new file in the entry do not matter.
        write(".git/index", "two");
        write(".git/objects/ab/cd", "");
        assert_eq!(check(), Ok(()));
        // The check of all entries sees them.
        assert_eq!(check_all(), Err(Failure::WorkspaceChanged));

        // The same name at a lower level is not the entry.
        write("sub/.git/index", "two");
        assert_eq!(check(), Err(Failure::WorkspaceChanged));
        write("sub/.git/index", "one");
        assert_eq!(check(), Ok(()));

        write("a.txt", "two");
        assert_eq!(check(), Err(Failure::WorkspaceChanged));
        write("a.txt", "one");
        // A run that removes the entry also passes this check.
        std::fs::remove_dir_all(dir.path().join(".git")).unwrap();
        assert_eq!(check(), Ok(()));
    }

    #[test]
    fn failure_codes_are_stable() {
        assert_eq!(Failure::NoAnswer.code(), "no_answer");
        assert_eq!(Failure::WrongAnswer.code(), "wrong_answer");
        assert_eq!(Failure::WorkspaceChanged.code(), "workspace_changed");
    }
}
