//! Preloads the full content of named skills into a sub-agent prompt.
//!
//! Unlike [`crate::load_skills`], which exposes only metadata for on-demand
//! reading, preloading takes an explicit list of skill names (from an agent's
//! `skills:` frontmatter) and inlines each `SKILL.md` or flat `<name>.md` body.
//! Sub-agents are short-lived and single-purpose, so loading the content up
//! front saves tool calls.
//!
//! Roots are searched in precedence order (caller-supplied; `sawyer-cli` /
//! `sawyer-subagents` pass project `.sawyer/skills`, project `.agents/skills`,
//! then the globals). Within a root: a flat `<root>/<name>.md` wins, else a
//! breadth-first search for a directory `<name>/SKILL.md` (shallowest match wins,
//! ties broken byte-lexically). Recursion skips dotfiles and `node_modules` and
//! does **not** descend into a directory that is itself a skill (skills don't
//! nest). Symlinked roots, flat files, and `SKILL.md` files are rejected.

use std::collections::VecDeque;
use std::fs;
use std::path::Path;

use crate::loader::{is_symlink, safe_read_file};

/// Maximum allowed length of a skill name.
const MAX_NAME_LENGTH: usize = 128;

/// A preloaded skill: its name and the full body to inline (or a fallback
/// message when the name is unsafe or the skill can't be found).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreloadedSkill {
    pub name: String,
    pub content: String,
}

/// Preloads each named skill's content from `roots` (highest precedence first).
/// Returns one entry per input name in order. If a skill is missing or unsafe,
/// returns a fallback message so the model sees why it was skipped.
pub fn preload_skills(names: &[String], roots: &[std::path::PathBuf]) -> Vec<PreloadedSkill> {
    names
        .iter()
        .map(|name| PreloadedSkill {
            name: name.clone(),
            content: load_skill_content(name, roots),
        })
        .collect()
}

fn load_skill_content(name: &str, roots: &[std::path::PathBuf]) -> String {
    if !is_safe_name(name) {
        return format!("(Skill \"{name}\" skipped: name contains path traversal characters)");
    }
    for root in roots {
        if let Some(content) = find_in_root(root, name) {
            return content;
        }
    }
    format!(
        "(Skill \"{name}\" not found in .sawyer/skills/, .agents/skills/, or global skill locations)"
    )
}

/// Within one root: prefer a flat `<root>/<name>.md`, else search for a
/// `<name>/SKILL.md` directory. A symlinked root is rejected wholesale.
fn find_in_root(root: &Path, name: &str) -> Option<String> {
    if is_symlink(root) {
        return None;
    }
    if let Some(flat) = safe_read_file(&root.join(format!("{name}.md"))) {
        return Some(flat.trim().to_string());
    }
    find_skill_directory(root, name)
}

/// Breadth-first search under `root` for a directory named `name` containing
/// `SKILL.md`. BFS makes the shallowest match win; sorting entries makes ties
/// byte-lexical. Dotfiles and `node_modules` are skipped; a directory that is
/// itself a skill is not descended into (skills don't nest).
fn find_skill_directory(root: &Path, name: &str) -> Option<String> {
    if !root.exists() {
        return None;
    }
    let mut queue: VecDeque<std::path::PathBuf> = VecDeque::new();
    queue.push_back(root.to_path_buf());

    while let Some(current) = queue.pop_front() {
        let Ok(read) = fs::read_dir(&current) else {
            continue;
        };
        let mut entries: Vec<fs::DirEntry> = read.flatten().collect();
        entries.sort_by_key(fs::DirEntry::file_name);

        for entry in entries {
            // `file_type()` is lstat-based, so a symlinked dir is not a dir here
            // (and is therefore skipped — symlink defense).
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let entry_name = entry.file_name();
            let entry_name = entry_name.to_string_lossy();
            if entry_name.starts_with('.') || entry_name == "node_modules" {
                continue;
            }

            let path = entry.path();
            let skill_md = path.join("SKILL.md");
            if skill_md.exists() {
                if entry_name == name {
                    // `safe_read_file` rejects a symlinked SKILL.md.
                    if let Some(content) = safe_read_file(&skill_md) {
                        return Some(content.trim().to_string());
                    }
                }
                // A skill directory is a leaf — don't descend (skills don't nest).
                continue;
            }
            queue.push_back(path);
        }
    }
    None
}

/// Check if a name is safe for a skill or memory path.
///
/// Allowed names are non-empty, at most 128 ASCII characters, start with an
/// ASCII letter or digit, and continue with ASCII letters, digits, `.`, `_`,
/// or `-`. This rejects leading dots, `/`, `\`, spaces, and `..` traversal.
pub fn is_safe_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NAME_LENGTH {
        return false;
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::tempdir;

    fn write_flat(root: &Path, name: &str, content: &str, ext: &str) {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join(format!("{name}{ext}")), content).unwrap();
    }

    fn write_skill_dir(root: &Path, name: &str, content: &str) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), content).unwrap();
    }

    /// project root then global root, mirroring the precedence order callers use.
    fn roots(project: &Path, global: &Path) -> Vec<PathBuf> {
        vec![project.to_path_buf(), global.to_path_buf()]
    }

    #[test]
    fn empty_list_yields_empty() {
        assert!(preload_skills(&[], &[]).is_empty());
    }

    #[test]
    fn loads_flat_md_and_dir_skill() {
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        write_flat(&project, "api-conventions", "# API Conventions", ".md");
        write_skill_dir(&project, "writing-go", "# Writing Go");
        let r = vec![project];
        let out = preload_skills(&["api-conventions".into(), "writing-go".into()], &r);
        assert!(out[0].content.contains("API Conventions"));
        assert!(out[1].content.contains("Writing Go"));
    }

    #[test]
    fn only_md_extension_loads() {
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        write_flat(&project, "txt-skill", "should not load", ".txt");
        write_flat(&project, "bare", "should not load", "");
        let r = vec![project];
        assert!(preload_skills(&["txt-skill".into()], &r)[0]
            .content
            .contains("not found"));
        assert!(preload_skills(&["bare".into()], &r)[0]
            .content
            .contains("not found"));
    }

    #[test]
    fn project_root_wins_over_global() {
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        let global = dir.path().join("global/skills");
        write_skill_dir(&project, "shared", "from-project");
        write_skill_dir(&global, "shared", "from-global");
        let out = preload_skills(&["shared".into()], &roots(&project, &global));
        assert_eq!(out[0].content, "from-project");
    }

    #[test]
    fn shallower_then_lexical_tie_break() {
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        // Different depths — shallower wins.
        write_skill_dir(&project.join("z-deep/nested"), "collide", "deep");
        write_skill_dir(&project.join("a-shallow"), "collide", "shallow");
        let r = vec![project.clone()];
        assert_eq!(
            preload_skills(&["collide".into()], &r)[0].content,
            "shallow"
        );
        // Same depth — alphabetical wins.
        write_skill_dir(&project.join("b-sibling"), "tie", "b");
        write_skill_dir(&project.join("a-sibling"), "tie", "a");
        assert_eq!(preload_skills(&["tie".into()], &r)[0].content, "a");
    }

    #[test]
    fn descends_past_same_named_non_skill_dir() {
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        // `foo` exists but has no SKILL.md; the real skill is deeper.
        fs::create_dir_all(project.join("foo")).unwrap();
        write_skill_dir(&project.join("foo/inner"), "foo", "deeper");
        let r = vec![project];
        assert_eq!(preload_skills(&["foo".into()], &r)[0].content, "deeper");
    }

    #[test]
    fn does_not_descend_into_a_skill_dir() {
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        write_skill_dir(&project, "outer", "outer-skill");
        // A target nested *inside* the `outer` skill dir must not be found.
        write_skill_dir(&project.join("outer"), "target", "hidden");
        let r = vec![project];
        assert!(preload_skills(&["target".into()], &r)[0]
            .content
            .contains("not found"));
    }

    #[test]
    fn skips_node_modules_and_dotfiles() {
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        write_skill_dir(&project.join("node_modules/pkg"), "leaked", "x");
        write_skill_dir(&project.join(".hidden"), "buried", "x");
        let r = vec![project];
        assert!(preload_skills(&["leaked".into()], &r)[0]
            .content
            .contains("not found"));
        assert!(preload_skills(&["buried".into()], &r)[0]
            .content
            .contains("not found"));
    }

    #[test]
    fn unsafe_names_are_skipped() {
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        write_flat(&project, "legit", "Good content", ".md");
        let r = vec![project];
        for bad in [
            "../../etc/passwd",
            "sub/dir",
            "sub\\dir",
            "my skill",
            ".hidden",
            "",
        ] {
            assert!(
                preload_skills(&[bad.to_string()], &r)[0]
                    .content
                    .contains("path traversal"),
                "expected {bad:?} to be rejected"
            );
        }
        // Over-long name.
        let long = "a".repeat(129);
        assert!(preload_skills(&[long], &r)[0]
            .content
            .contains("path traversal"));
        // A valid name still loads alongside.
        let mixed = preload_skills(&["../evil".into(), "legit".into()], &r);
        assert!(mixed[0].content.contains("path traversal"));
        assert_eq!(mixed[1].content, "Good content");
    }

    #[test]
    fn is_safe_name_rejects_unsafe_characters() {
        assert!(is_safe_name("writing-go"));
        assert!(is_safe_name("api.v2_helper-1"));
        assert!(!is_safe_name(""));
        assert!(!is_safe_name(".hidden"));
        assert!(!is_safe_name("a/b"));
        assert!(!is_safe_name("a b"));
        assert!(!is_safe_name(".."));
        assert!(!is_safe_name(&"a".repeat(129)));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_flat_file() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        fs::create_dir_all(&project).unwrap();
        let secret = dir.path().join("secret.md");
        fs::write(&secret, "TOP SECRET").unwrap();
        symlink(&secret, project.join("evil.md")).unwrap();
        let out = preload_skills(&["evil".into()], &[project]);
        assert!(out[0].content.contains("not found"));
        assert!(!out[0].content.contains("TOP SECRET"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_skill_dir_and_root() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        fs::create_dir_all(&project).unwrap();
        // Symlinked skill directory.
        let real = dir.path().join("real-skill");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("SKILL.md"), "TOP SECRET").unwrap();
        symlink(&real, project.join("evil-dir")).unwrap();
        let out = preload_skills(&["evil-dir".into()], std::slice::from_ref(&project));
        assert!(out[0].content.contains("not found"));

        // Symlinked root.
        let real_root = dir.path().join("elsewhere");
        fs::create_dir_all(&real_root).unwrap();
        fs::write(real_root.join("leaked.md"), "TOP SECRET").unwrap();
        let linked_root = dir.path().join("linked-root");
        symlink(&real_root, &linked_root).unwrap();
        let out = preload_skills(&["leaked".into()], &[linked_root]);
        assert!(out[0].content.contains("not found"));
        assert!(!out[0].content.contains("TOP SECRET"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_skill_md_inside_real_dir() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let project = dir.path().join(".sawyer/skills");
        let skill_dir = project.join("evil-inner");
        fs::create_dir_all(&skill_dir).unwrap();
        let secret = dir.path().join("secret.md");
        fs::write(&secret, "TOP SECRET").unwrap();
        symlink(&secret, skill_dir.join("SKILL.md")).unwrap();
        let out = preload_skills(&["evil-inner".into()], &[project]);
        assert!(out[0].content.contains("not found"));
        assert!(!out[0].content.contains("TOP SECRET"));
    }
}
