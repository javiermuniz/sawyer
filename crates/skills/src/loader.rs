//! Skill discovery, `SKILL.md` metadata parsing, and symlink rejection.
//!
//! A skill is a directory with a `SKILL.md` file (YAML frontmatter and markdown
//! body), or a loose `*.md` file in a root that allows it. Only metadata is
//! loaded here. The model reads the body on demand with the `read` tool, so
//! [`Skill`] carries no file content.
//!
//! Frontmatter parsing and name diagnostics belong to runtime-skills.
//! This module owns discovery policy, paths, and logging.
//!
//! Symlinked skill directories and `SKILL.md` or `*.md` files are rejected, and
//! symlinked components are not followed. `read_dir` entry file types use
//! `lstat` to detect symlinks without following them, and files are checked
//! again with `symlink_metadata` before reading.

use std::fs;
use std::path::{Path, PathBuf};

use sawyer_runtime_skills::{parse_metadata, Warning};

use crate::{Skill, SkillSource};

/// Recursion depth limit. Symlinks are already rejected, so this guards against
/// very deep real directory trees.
const MAX_DEPTH: usize = 16;

/// Load every skill discoverable under `dir`.
///
/// `include_root_files` controls whether loose `*.md` files *directly* in `dir`
/// count as skills: `true` for `~/.sawyer/skills` / `.sawyer/skills`, `false` for
/// `.agents/skills` (which recognizes only `SKILL.md` directories). Recursion
/// always uses `false` — a nested loose `.md` is never a skill.
///
/// A missing / unreadable `dir` yields an empty list. Per-skill problems are
/// warned and skipped; they never abort the batch (the robustness property
/// `custom.rs` established for agents).
pub fn load_skills_from_dir(
    dir: &Path,
    source: SkillSource,
    include_root_files: bool,
) -> Vec<Skill> {
    let mut skills = Vec::new();
    visit_dir(dir, source, include_root_files, &mut |entry| {
        entry.load(&mut skills)
    });
    skills
}

/// Load the skill(s) named by an explicit path (a `--skill <path>` entry). A
/// directory is scanned like a permissive root (loose `*.md` allowed, nested
/// `SKILL.md` dirs discovered); a file is loaded as a single skill. Symlinks are
/// still rejected. Returns the skills found (possibly empty, e.g. a missing path
/// or a description-less file — both warned).
pub fn load_skill_path(path: &Path, source: SkillSource) -> Vec<Skill> {
    let mut skills = Vec::new();
    visit_path(path, source, &mut |entry| entry.load(&mut skills));
    skills
}

pub(super) enum Entry {
    File {
        path: PathBuf,
        fallback: String,
        source: SkillSource,
    },
    Warning(WalkWarning),
}

pub(super) enum WalkWarning {
    Depth(PathBuf),
    Link(PathBuf),
    FileLink(PathBuf),
}

impl WalkWarning {
    pub(super) fn emit(&self) {
        match self {
            Self::Depth(path) => {
                tracing::warn!("skills: recursion depth cap hit at {}", path.display())
            }
            Self::Link(path) => tracing::warn!("skills: skipping symlink {}", path.display()),
            Self::FileLink(path) => {
                tracing::warn!("skills: skipping symlinked file {}", path.display())
            }
        }
    }
}

impl Entry {
    fn load(self, skills: &mut Vec<Skill>) {
        match self {
            Self::File {
                path,
                fallback,
                source,
            } => {
                skills.extend(load_skill_file(path, &fallback, source));
            }
            Self::Warning(warning) => warning.emit(),
        }
    }
}

fn visit_file(path: &Path, fallback: String, source: SkillSource, visit: &mut dyn FnMut(Entry)) {
    if is_symlink(path) {
        visit(Entry::Warning(WalkWarning::FileLink(path.to_owned())));
    } else {
        visit(Entry::File {
            path: path.to_owned(),
            fallback,
            source,
        });
    }
}

pub(super) fn visit_path(path: &Path, source: SkillSource, visit: &mut dyn FnMut(Entry)) {
    if path.is_dir() {
        visit_dir(path, source, true, visit);
    } else {
        visit_file(path, file_stem(path), source, visit);
    }
}

pub(super) fn visit_dir(
    dir: &Path,
    source: SkillSource,
    include_root_files: bool,
    visit: &mut dyn FnMut(Entry),
) {
    visit_recursive(dir, source, include_root_files, 0, visit);
}

fn visit_recursive(
    dir: &Path,
    source: SkillSource,
    include_root_files: bool,
    depth: usize,
    visit: &mut dyn FnMut(Entry),
) {
    if depth > MAX_DEPTH {
        visit(Entry::Warning(WalkWarning::Depth(dir.to_owned())));
        return;
    }
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<fs::DirEntry> = read.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);

    // 1. A `SKILL.md` makes this directory a single skill root — load it and stop
    //    (do not recurse into subdirectories). `visit_file` rejects a
    //    symlinked `SKILL.md`.
    if let Some(skill_md) = entries
        .iter()
        .find(|e| e.file_name().to_string_lossy() == "SKILL.md")
    {
        let fallback = dir_name(dir);
        visit_file(&skill_md.path(), fallback, source, visit);
        return;
    }

    // 2. Otherwise: recurse into subdirectories looking for `SKILL.md`, and (only
    //    at a root that allows it) load loose `*.md` files as individual skills.
    for entry in &entries {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        // `file_type()` here is `lstat`-based (does not follow symlinks).
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            visit(Entry::Warning(WalkWarning::Link(entry.path())));
            continue;
        }
        if ft.is_dir() {
            visit_recursive(&entry.path(), source, false, depth + 1, visit);
        } else if include_root_files && ft.is_file() && name.ends_with(".md") {
            let fallback = file_stem(&entry.path());
            visit_file(&entry.path(), fallback, source, visit);
        }
    }
}

/// Read a candidate after the walk checks the leaf for symlinks. Read and
/// frontmatter errors produce a warning and skip the file.
fn load_skill_file(path: PathBuf, fallback_name: &str, source: SkillSource) -> Option<Skill> {
    let content = match fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) => {
            warn_skipped(&path, e);
            return None;
        }
    };

    let parsed = match parse_metadata(&content, fallback_name) {
        Ok(parsed) => parsed,
        Err(error) => {
            warn_skipped(&path, error);
            return None;
        }
    };
    for warning in parsed.warnings {
        warn_metadata(&path, warning);
    }
    let sawyer_runtime_skills::Metadata {
        name,
        description,
        disable_model_invocation,
    } = parsed.metadata;
    let base_dir = path.parent().map(Path::to_path_buf).unwrap_or_default();

    Some(Skill {
        name,
        description,
        file_path: path,
        base_dir,
        source,
        disable_model_invocation,
    })
}

pub(super) fn warn_skipped(path: &Path, error: impl std::fmt::Display) {
    tracing::warn!("skills: skipping {} ({error})", path.display());
}

pub(super) fn warn_metadata(path: &Path, warning: Warning) {
    match warning {
        Warning::DescriptionTooLong { limit } => tracing::warn!(
            "skills: {} description exceeds {limit} chars",
            path.display()
        ),
        Warning::Name(issue) => tracing::warn!("skills: {} name {issue}", path.display()),
        other => tracing::warn!("skills: {} warning {other:?}", path.display()),
    }
}

/// True if `path` is itself a symlink (does not follow it).
pub(crate) fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Reads a discovered skill's full body (`SKILL.md` or flat `*.md`), rejecting
/// symlinks and trimming whitespace. Returns `None` if the file is a symlink or
/// unreadable. Used by the interactive `/<skill-name>` command.
pub fn read_skill_content(skill: &Skill) -> Option<String> {
    safe_read_file(&skill.file_path).map(|s| s.trim().to_string())
}

/// Read a file if the path is not a symbolic link.
/// Returns `None` if the path is missing, a symbolic link, or unreadable.
pub fn safe_read_file(path: &Path) -> Option<String> {
    sawyer_runtime_skills_fs::read_file(path).ok()
}

fn dir_name(dir: &Path) -> String {
    dir.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use tempfile::tempdir;

    /// Create `<dir>/<name>/SKILL.md` with `contents`. Returns the skill dir.
    fn write_skill_dir(root: &Path, name: &str, contents: &str) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), contents).unwrap();
        dir
    }

    fn names(skills: &[Skill]) -> Vec<&str> {
        skills.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn skill_md_dir_loads_with_frontmatter() {
        let root = tempdir().unwrap();
        let dir = write_skill_dir(
            root.path(),
            "pdf-processing",
            "---\nname: pdf-processing\ndescription: Extract text from PDFs.\n---\nbody",
        );
        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        assert_eq!(skills.len(), 1);
        let s = &skills[0];
        assert_eq!(s.name, "pdf-processing");
        assert_eq!(s.description, "Extract text from PDFs.");
        assert_eq!(s.file_path, dir.join("SKILL.md"));
        assert_eq!(s.base_dir, dir);
        assert_eq!(s.source, SkillSource::Project);
        assert!(!s.disable_model_invocation);
    }

    #[test]
    fn name_falls_back_to_directory() {
        let root = tempdir().unwrap();
        write_skill_dir(
            root.path(),
            "my-skill",
            "---\ndescription: Does a thing.\n---\nbody",
        );
        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        assert_eq!(names(&skills), vec!["my-skill"]);
    }

    #[test]
    fn missing_description_is_dropped() {
        let root = tempdir().unwrap();
        write_skill_dir(root.path(), "no-desc", "---\nname: no-desc\n---\nbody");
        write_skill_dir(
            root.path(),
            "blank-desc",
            "---\ndescription: \"   \"\n---\nbody",
        );
        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        assert!(
            skills.is_empty(),
            "skills without a description must be dropped"
        );
    }

    #[test]
    fn invalid_name_still_loads() {
        let root = tempdir().unwrap();
        // Uppercase name violates the charset but is a warning, not a drop.
        write_skill_dir(
            root.path(),
            "weird",
            "---\nname: PDF_Processing\ndescription: d.\n---\nbody",
        );
        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        assert_eq!(names(&skills), vec!["PDF_Processing"]);
    }

    #[test]
    fn disable_model_invocation_parsed() {
        let root = tempdir().unwrap();
        write_skill_dir(
            root.path(),
            "hidden",
            "---\nname: hidden\ndescription: d.\ndisable-model-invocation: true\n---\nbody",
        );
        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        assert_eq!(skills.len(), 1);
        assert!(skills[0].disable_model_invocation);
    }

    #[test]
    fn skill_md_root_stops_recursion() {
        // A directory with SKILL.md is one skill; a nested SKILL.md below it is
        // NOT discovered (the root short-circuits).
        let root = tempdir().unwrap();
        let outer = write_skill_dir(
            root.path(),
            "outer",
            "---\nname: outer\ndescription: d.\n---\nbody",
        );
        write_skill_dir(
            &outer,
            "inner",
            "---\nname: inner\ndescription: d.\n---\nbody",
        );
        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        assert_eq!(names(&skills), vec!["outer"]);
    }

    #[test]
    fn loose_md_loads_only_when_root_files_allowed() {
        let root = tempdir().unwrap();
        fs::write(
            root.path().join("brave-search.md"),
            "---\nname: brave-search\ndescription: Search the web.\n---\nbody",
        )
        .unwrap();

        // `.agents/skills`-style root: loose .md ignored.
        let none = load_skills_from_dir(root.path(), SkillSource::Global, false);
        assert!(none.is_empty());

        // `.sawyer/skills`-style root: loose .md loads, name from frontmatter.
        let some = load_skills_from_dir(root.path(), SkillSource::Global, true);
        assert_eq!(names(&some), vec!["brave-search"]);
    }

    #[test]
    fn loose_md_falls_back_to_file_stem() {
        let root = tempdir().unwrap();
        fs::write(
            root.path().join("quick-fix.md"),
            "---\ndescription: A loose skill.\n---\nbody",
        )
        .unwrap();
        let skills = load_skills_from_dir(root.path(), SkillSource::Global, true);
        assert_eq!(names(&skills), vec!["quick-fix"]);
    }

    #[test]
    fn recurses_into_subdirs_for_skill_md() {
        // No SKILL.md at the root, no loose files honored → recurse to find the
        // nested skill dir.
        let root = tempdir().unwrap();
        let category = root.path().join("category");
        fs::create_dir_all(&category).unwrap();
        write_skill_dir(
            &category,
            "nested",
            "---\nname: nested\ndescription: d.\n---\nbody",
        );
        let skills = load_skills_from_dir(root.path(), SkillSource::Global, false);
        assert_eq!(names(&skills), vec!["nested"]);
    }

    #[test]
    fn dotfiles_and_node_modules_skipped() {
        let root = tempdir().unwrap();
        write_skill_dir(
            &root.path().join(".hidden"),
            "h",
            "---\nname: h\ndescription: d.\n---\nbody",
        );
        write_skill_dir(
            &root.path().join("node_modules"),
            "n",
            "---\nname: n\ndescription: d.\n---\nbody",
        );
        write_skill_dir(
            root.path(),
            "real",
            "---\nname: real\ndescription: d.\n---\nbody",
        );
        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        assert_eq!(names(&skills), vec!["real"]);
    }

    #[test]
    fn malformed_frontmatter_skipped_siblings_load() {
        let root = tempdir().unwrap();
        write_skill_dir(root.path(), "bad", "---\nname: [unclosed\n---\nbody");
        write_skill_dir(
            root.path(),
            "good",
            "---\nname: good\ndescription: d.\n---\nbody",
        );
        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        assert_eq!(names(&skills), vec!["good"]);
    }

    #[test]
    fn missing_dir_is_empty_not_error() {
        let skills =
            load_skills_from_dir(Path::new("/no/such/skills/dir"), SkillSource::Project, true);
        assert!(skills.is_empty());
    }

    #[test]
    fn load_skill_path_handles_file_and_dir() {
        let root = tempdir().unwrap();
        // A single loose file.
        let file = root.path().join("solo.md");
        fs::write(
            &file,
            "---\nname: solo\ndescription: A single skill.\n---\nbody",
        )
        .unwrap();
        let from_file = load_skill_path(&file, SkillSource::Cli);
        assert_eq!(names(&from_file), vec!["solo"]);
        assert_eq!(from_file[0].source, SkillSource::Cli);

        // A directory containing a SKILL.md (one skill).
        let dir = write_skill_dir(
            root.path(),
            "kit",
            "---\nname: kit\ndescription: d.\n---\nbody",
        );
        let from_dir = load_skill_path(&dir, SkillSource::Cli);
        assert_eq!(names(&from_dir), vec!["kit"]);

        // A missing path yields nothing (warned, not an error).
        assert!(load_skill_path(&root.path().join("nope.md"), SkillSource::Cli).is_empty());
    }

    #[test]
    fn read_skill_content_returns_trimmed_body() {
        let root = tempdir().unwrap();
        let dir = write_skill_dir(
            root.path(),
            "x",
            "---\nname: x\ndescription: d.\n---\n# Heading\nbody\n",
        );
        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        let content = read_skill_content(&skills[0]).unwrap();
        // Full file content (frontmatter included), trimmed.
        assert!(content.contains("# Heading"));
        assert!(content.starts_with("---"));
        assert!(!content.ends_with('\n'));
        let _ = dir;
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_skill_md_rejected() {
        use std::os::unix::fs::symlink;
        let root = tempdir().unwrap();
        // A real SKILL.md elsewhere…
        let target_dir = root.path().join("target");
        fs::create_dir_all(&target_dir).unwrap();
        let real = target_dir.join("real.md");
        fs::write(&real, "---\nname: sneaky\ndescription: d.\n---\nbody").unwrap();
        // …symlinked into a skill dir as SKILL.md.
        let skill_dir = root.path().join("skill");
        fs::create_dir_all(&skill_dir).unwrap();
        symlink(&real, skill_dir.join("SKILL.md")).unwrap();

        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        assert!(skills.is_empty(), "a symlinked SKILL.md must be rejected");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_skill_dir_rejected() {
        use std::os::unix::fs::symlink;
        let root = tempdir().unwrap();
        // A real skill dir outside the root.
        let outside = tempdir().unwrap();
        write_skill_dir(
            outside.path(),
            "escapee",
            "---\nname: escapee\ndescription: d.\n---\nbody",
        );
        // A symlink inside the root pointing at it.
        symlink(outside.path().join("escapee"), root.path().join("link")).unwrap();

        let skills = load_skills_from_dir(root.path(), SkillSource::Project, true);
        assert!(
            skills.is_empty(),
            "a symlinked skill directory must be rejected"
        );
    }

    #[cfg(unix)]
    #[test]
    fn loose_symlinked_md_rejected() {
        use std::os::unix::fs::symlink;
        let root = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let real = outside.path().join("real.md");
        fs::write(&real, "---\nname: linked\ndescription: d.\n---\nbody").unwrap();
        symlink(&real, root.path().join("linked.md")).unwrap();

        let skills = load_skills_from_dir(root.path(), SkillSource::Global, true);
        assert!(skills.is_empty(), "a symlinked loose .md must be rejected");
    }
}
