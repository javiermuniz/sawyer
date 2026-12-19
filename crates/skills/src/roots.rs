//! Multi-root loading and name-collision resolution.
//!
//! [`load_skills`] scans a caller-ordered list of [`SkillRoot`]s and keeps the
//! first occurrence on a name collision, logging a warning for later
//! duplicates. Root order defines the precedence policy. Callers pass CLI
//! `--skill` paths first, then project roots (cwd to ancestor), then global
//! roots so the most specific definition wins.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::{Skill, SkillSource};

/// One root directory to scan, plus how to scan it.
#[derive(Debug, Clone)]
pub struct SkillRoot {
    /// Directory to discover skills under.
    pub dir: PathBuf,
    /// Provenance stamped on every skill found here.
    pub source: SkillSource,
    /// Whether loose `*.md` files directly in `dir` are skills (`.sawyer/skills`)
    /// or only `SKILL.md` directories count (`.agents/skills`). See
    /// [`load_skills_from_dir`](crate::load_skills_from_dir).
    pub include_root_files: bool,
    /// If `true`, every skill from this root is command-only. The model does
    /// not see it in `<available_skills>` and cannot open it. A person can
    /// still run it as a slash command. Sawyer sets this for `.claude/skills`.
    pub command_only: bool,
}

impl SkillRoot {
    /// Convenience constructor.
    pub fn new(dir: impl Into<PathBuf>, source: SkillSource, include_root_files: bool) -> Self {
        Self {
            dir: dir.into(),
            source,
            include_root_files,
            command_only: false,
        }
    }

    /// Mark every skill from this root as command-only.
    pub fn command_only(mut self) -> Self {
        self.command_only = true;
        self
    }
}

/// Load skills from every root in order, resolving name collisions by **keeping
/// the first** occurrence; a later duplicate (same `name`) is dropped with a
/// warning. Collisions are resolved both across roots and within a single root.
pub fn load_skills(roots: &[SkillRoot]) -> Vec<Skill> {
    let mut gathered: Vec<Skill> = Vec::new();
    for root in roots {
        let mut skills =
            crate::loader::load_skills_from_dir(&root.dir, root.source, root.include_root_files);
        if root.command_only {
            for skill in &mut skills {
                skill.disable_model_invocation = true;
            }
        }
        gathered.extend(skills);
    }
    dedupe_keep_first(gathered)
}

/// Resolve name collisions in a precedence-ordered list by **keeping the first**
/// occurrence; a later duplicate is dropped with a warning. Order is otherwise
/// preserved. Used to merge CLI `--skill` entries (highest precedence) ahead of
/// discovered roots in `sawyer-cli`.
pub fn dedupe_keep_first(skills: Vec<Skill>) -> Vec<Skill> {
    let mut out: Vec<Skill> = Vec::with_capacity(skills.len());
    let mut seen: HashSet<String> = HashSet::new();
    for skill in skills {
        if seen.insert(skill.name.clone()) {
            out.push(skill);
        } else {
            warn_duplicate(&skill.name, &skill.file_path);
        }
    }
    out
}

pub(super) fn warn_duplicate(name: &str, path: &std::path::Path) {
    tracing::warn!(
        "skills: duplicate skill \"{name}\" at {} ignored (kept the earlier definition)",
        path.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use tempfile::tempdir;

    fn write_skill(root: &Path, dir_name: &str, name: &str, description: &str) {
        let dir = root.join(dir_name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\nbody"),
        )
        .unwrap();
    }

    fn names(skills: &[Skill]) -> Vec<&str> {
        skills.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn distinct_skills_across_roots_all_load_in_order() {
        let a = tempdir().unwrap();
        let b = tempdir().unwrap();
        write_skill(a.path(), "one", "one", "first");
        write_skill(b.path(), "two", "two", "second");
        let skills = load_skills(&[
            SkillRoot::new(a.path(), SkillSource::Global, true),
            SkillRoot::new(b.path(), SkillSource::Project, true),
        ]);
        assert_eq!(names(&skills), vec!["one", "two"]);
    }

    #[test]
    fn collision_keeps_first_root() {
        let first = tempdir().unwrap();
        let second = tempdir().unwrap();
        write_skill(first.path(), "dup", "dup", "winner");
        write_skill(second.path(), "dup", "dup", "loser");
        let skills = load_skills(&[
            SkillRoot::new(first.path(), SkillSource::Cli, true),
            SkillRoot::new(second.path(), SkillSource::Global, true),
        ]);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "winner");
        assert_eq!(skills[0].source, SkillSource::Cli);
    }

    #[test]
    fn collision_within_a_single_root_keeps_first() {
        // Two skill dirs declaring the same `name`; sorted discovery is
        // deterministic ("a-dir" before "z-dir"), so the first wins.
        let root = tempdir().unwrap();
        write_skill(root.path(), "a-dir", "same", "kept");
        write_skill(root.path(), "z-dir", "same", "dropped");
        let skills = load_skills(&[SkillRoot::new(root.path(), SkillSource::Project, true)]);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].description, "kept");
    }

    #[test]
    fn command_only_root_hides_its_skills_only() {
        let plain = tempdir().unwrap();
        let claude = tempdir().unwrap();
        write_skill(plain.path(), "open", "open", "visible");
        write_skill(claude.path(), "hidden", "hidden", "command only");
        let skills = load_skills(&[
            SkillRoot::new(plain.path(), SkillSource::Project, false),
            SkillRoot::new(claude.path(), SkillSource::Project, false).command_only(),
        ]);
        assert_eq!(names(&skills), vec!["open", "hidden"]);
        assert!(!skills[0].disable_model_invocation);
        assert!(skills[1].disable_model_invocation);
    }

    #[test]
    fn empty_roots_yield_nothing() {
        assert!(load_skills(&[]).is_empty());
        let missing = tempdir().unwrap();
        let skills = load_skills(&[SkillRoot::new(
            missing.path().join("nope"),
            SkillSource::Project,
            true,
        )]);
        assert!(skills.is_empty());
    }
}
