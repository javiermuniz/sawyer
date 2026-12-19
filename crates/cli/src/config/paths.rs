//! Config and session paths under `.sawyer/` and `SAWYER_*` environment variables.

use std::path::{Path, PathBuf};

/// Per-project / global config directory name.
pub const CONFIG_DIR_NAME: &str = ".sawyer";
/// Overrides the global config directory.
pub const ENV_CONFIG_DIR: &str = "SAWYER_CONFIG_DIR";
/// Overrides the sessions root directory.
pub const ENV_SESSION_DIR: &str = "SAWYER_SESSION_DIR";
/// The auto-compaction trigger, as a percent of the model's context window
/// (an integer from 1 to 100). Read once, by
/// `compaction::auto_compaction_settings_from_env`.
pub const ENV_AUTO_COMPACT_THRESHOLD_PERCENT: &str = "SAWYER_AUTO_COMPACT_THRESHOLD_PERCENT";

fn non_empty_var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The user's home directory: `$HOME`, else the platform's own answer
/// (`dirs::home_dir`, which reads `USERPROFILE` on Windows). A GUI-launched
/// process on Windows has no `HOME` at all — Lattis spawns sawyer that way —
/// and without the fallback every `~/.sawyer` path silently became
/// `./.sawyer` inside the worktree: config and sessions scattered one per
/// checkout, and resume never finding them.
pub fn home_dir() -> Option<PathBuf> {
    non_empty_var("HOME").or_else(dirs::home_dir)
}

/// Global config dir: `$SAWYER_CONFIG_DIR`, else `~/.sawyer`, else `./.sawyer`.
pub fn config_dir() -> PathBuf {
    user_config_dir().unwrap_or_else(|| PathBuf::from(CONFIG_DIR_NAME))
}

pub(crate) fn user_config_dir() -> Option<PathBuf> {
    non_empty_var(ENV_CONFIG_DIR).or_else(|| home_dir().map(|home| home.join(CONFIG_DIR_NAME)))
}

/// `<config_dir>/settings.json`.
pub fn global_settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

/// `<cwd>/.sawyer/settings.json`.
pub fn project_settings_path(cwd: &Path) -> PathBuf {
    cwd.join(CONFIG_DIR_NAME).join("settings.json")
}

/// Sessions root: `$SAWYER_SESSION_DIR`, else `<config_dir>/sessions`.
pub fn sessions_root() -> PathBuf {
    non_empty_var(ENV_SESSION_DIR).unwrap_or_else(|| config_dir().join("sessions"))
}

/// Per-cwd session directory: `<root>/--<safe-cwd>--`.
#[cfg(test)]
pub fn session_dir_for_cwd(root: &Path, cwd: &Path) -> PathBuf {
    root.join(safe_cwd_segment(cwd))
}

/// Global custom-agent definitions: `<config_dir>/agents/`.
pub fn global_agents_dir() -> PathBuf {
    config_dir().join("agents")
}

/// Project custom-agent definitions: `<cwd>/.sawyer/agents/`.
pub fn project_agents_dir(cwd: &Path) -> PathBuf {
    cwd.join(CONFIG_DIR_NAME).join("agents")
}

/// User-scope agent-memory base: `<config_dir>/agent-memory/`.
///
/// Spawn creates a per-agent `<name>/` directory below this base.
/// This path honors `$SAWYER_CONFIG_DIR`, like every other sawyer path.
/// Project and local memory scopes derive from the run cwd in `sawyer-subagents`.
pub fn agent_memory_user_dir() -> PathBuf {
    config_dir().join("agent-memory")
}

// Skill-discovery roots. Assembled into the run by `skill_discovery_roots` in
// `main.rs`; `.sawyer/skills` allows loose `*.md`, `.agents/skills` recognizes
// only `SKILL.md` directories.

/// Global sawyer skills root: `<config_dir>/skills/` (i.e. `~/.sawyer/skills`).
/// Loose `*.md` files here are skills, as are `SKILL.md` directories.
pub fn global_skills_dir() -> PathBuf {
    config_dir().join("skills")
}

/// The cross-tool global skills root, `~/.agents/skills/` (shared with other
/// agent tools). Only `SKILL.md` directories are recognized here — no loose
/// `*.md`. `None` when no home directory resolves (see [`home_dir`]).
pub fn agents_skills_dir() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".agents").join("skills"))
}

/// `<dir>/.sawyer/skills/` for `cwd` and every ancestor, **nearest first** so a
/// closer definition wins under keep-first collision resolution. Loose `*.md`
/// allowed (these roots use `include_root_files = true`).
pub fn project_skills_dirs(cwd: &Path) -> Vec<PathBuf> {
    ancestors_cwd_first(cwd)
        .into_iter()
        .map(|d| d.join(CONFIG_DIR_NAME).join("skills"))
        .collect()
}

/// `<dir>/.agents/skills/` for `cwd` and every ancestor, nearest first. Only
/// `SKILL.md` directories are recognized (these roots use
/// `include_root_files = false`).
pub fn project_agents_skills_dirs(cwd: &Path) -> Vec<PathBuf> {
    ancestors_cwd_first(cwd)
        .into_iter()
        .map(|d| d.join(".agents").join("skills"))
        .collect()
}

/// Compatibility global skills root at `~/.claude/skills/`.
///
/// Only `SKILL.md` directories are recognized here, with no loose `*.md` files.
/// This root has the lowest precedence, below `.sawyer` and `.agents`.
/// Returns `None` when no home directory resolves (see [`home_dir`]).
pub fn claude_skills_dir() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".claude").join("skills"))
}

/// Compatibility project skills roots at `<dir>/.claude/skills/`, nearest first.
///
/// Only `SKILL.md` directories are recognized (`include_root_files = false`).
/// These roots rank below `.sawyer` and `.agents`.
pub fn project_claude_skills_dirs(cwd: &Path) -> Vec<PathBuf> {
    ancestors_cwd_first(cwd)
        .into_iter()
        .map(|d| d.join(".claude").join("skills"))
        .collect()
}

/// `cwd`, then each parent up to the filesystem root. Nearest-first (the inverse
/// of `load_context_files`'s root-first walk), so under keep-first skill
/// collision resolution the most specific directory wins.
fn ancestors_cwd_first(cwd: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut current = cwd.to_path_buf();
    loop {
        out.push(current.clone());
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => break,
        }
    }
    out
}

/// Map `cwd` to a directory segment: strip leading separators, replace `/ \ :`
/// with `-`, and wrap in `--`. Keeps each working directory's sessions separate.
#[cfg(test)]
fn safe_cwd_segment(cwd: &Path) -> String {
    sawyer_agent::session_location::cwd_segment(cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_cwd_segment_encodes_path() {
        assert_eq!(
            safe_cwd_segment(Path::new("/Users/dev/projects/app")),
            "--Users-dev-projects-app--"
        );
        assert_eq!(safe_cwd_segment(Path::new("/")), "----");
    }

    #[test]
    fn session_dir_is_under_root() {
        let dir = session_dir_for_cwd(Path::new("/root/sessions"), Path::new("/a/b"));
        assert_eq!(dir, PathBuf::from("/root/sessions/--a-b--"));
    }

    #[test]
    fn project_skills_dirs_are_nearest_first_with_suffix() {
        let dirs = project_skills_dirs(Path::new("/a/b/c"));
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/a/b/c/.sawyer/skills"),
                PathBuf::from("/a/b/.sawyer/skills"),
                PathBuf::from("/a/.sawyer/skills"),
                PathBuf::from("/.sawyer/skills"),
            ]
        );
    }

    #[test]
    fn project_agents_skills_dirs_use_dot_agents() {
        let dirs = project_agents_skills_dirs(Path::new("/a/b"));
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/a/b/.agents/skills"),
                PathBuf::from("/a/.agents/skills"),
                PathBuf::from("/.agents/skills"),
            ]
        );
    }

    #[test]
    fn project_claude_skills_dirs_use_dot_claude() {
        let dirs = project_claude_skills_dirs(Path::new("/a/b"));
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/a/b/.claude/skills"),
                PathBuf::from("/a/.claude/skills"),
                PathBuf::from("/.claude/skills"),
            ]
        );
    }

    #[test]
    fn global_skills_dir_ends_with_skills() {
        assert!(global_skills_dir().ends_with("skills"));
    }
}
