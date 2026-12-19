//! Persistent agent memory directories that survive across sessions and are
//! injected into child prompts as an `# Agent Memory` section.
//!
//! Security rules enforced by this module:
//! - Reject unsafe agent names (path traversal, `>128` chars, leading dot).
//! - Never follow symbolic links: check both the memory directory and
//!   `MEMORY.md` with `symlink_metadata`.
//! - Create the memory directory only in the writable builder, never in the
//!   read-only builder.
//!
//! The `user` scope resolves under the caller-supplied base
//! (`config_dir()/agent-memory`, honoring `$SAWYER_CONFIG_DIR`). The `project`
//! and `local` scopes resolve under the run working directory. See
//! `crate::manager` for working-directory handling under worktree isolation.

use std::path::{Path, PathBuf};

use crate::config::MemoryScope;
use crate::error::SubagentError;

/// Maximum number of lines read from `MEMORY.md` before truncation.
const MAX_MEMORY_LINES: usize = 200;

/// Check if a name contains characters not allowed in an agent memory directory.
///
/// Shares the validation rule with `sawyer_skills::is_safe_name`.
pub fn is_unsafe_name(name: &str) -> bool {
    !sawyer_skills::is_safe_name(name)
}

/// Check if `path` is a symbolic link without following it.
/// Returns `false` if the path is missing or unreadable.
pub fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Read a file if the path is not a symbolic link.
/// Returns `None` if the file is missing, a symbolic link, or unreadable.
pub fn safe_read_file(path: &Path) -> Option<String> {
    sawyer_skills::safe_read_file(path)
}

/// Resolve the memory directory for an agent + scope. `user_base` is the user
/// scope's root (`config_dir()/agent-memory`); `cwd` roots the project/local
/// scopes. Errors on an unsafe agent name (traversal guard).
pub fn resolve_memory_dir(
    user_base: &Path,
    cwd: &Path,
    scope: MemoryScope,
    agent_name: &str,
) -> Result<PathBuf, SubagentError> {
    if is_unsafe_name(agent_name) {
        return Err(SubagentError::UnsafeMemoryName(agent_name.to_string()));
    }
    Ok(match scope {
        MemoryScope::User => user_base.join(agent_name),
        MemoryScope::Project => cwd.join(".sawyer").join("agent-memory").join(agent_name),
        MemoryScope::Local => cwd
            .join(".sawyer")
            .join("agent-memory-local")
            .join(agent_name),
    })
}

/// Create the memory directory if it does not exist.
/// Rejects an existing symbolic link (including a broken link) to stop traversal.
pub fn ensure_memory_dir(memory_dir: &Path) -> Result<(), SubagentError> {
    if let Ok(metadata) = std::fs::symlink_metadata(memory_dir) {
        if metadata.file_type().is_symlink() {
            return Err(SubagentError::SymlinkedMemoryDir(memory_dir.to_path_buf()));
        }
        if metadata.is_dir() {
            return Ok(());
        }
    }
    std::fs::create_dir_all(memory_dir).map_err(|source| SubagentError::MemoryDirCreate {
        path: memory_dir.to_path_buf(),
        source,
    })
}

/// Read the first [`MAX_MEMORY_LINES`] lines of `MEMORY.md` from the memory dir.
/// `None` if the dir is a symlink, or `MEMORY.md` is missing/symlinked/unreadable.
pub fn read_memory_index(memory_dir: &Path) -> Option<String> {
    // Reject a symlinked memory directory outright.
    if is_symlink(memory_dir) {
        return None;
    }
    let memory_file = memory_dir.join("MEMORY.md");
    let content = safe_read_file(&memory_file)?;
    let lines: Vec<&str> = content.split('\n').collect();
    if lines.len() > MAX_MEMORY_LINES {
        let head = lines[..MAX_MEMORY_LINES].join("\n");
        Some(format!("{head}\n... (truncated at 200 lines)"))
    } else {
        Some(content)
    }
}

/// Build the writable `# Agent Memory` block for the system prompt. Ensures the
/// memory directory exists so the agent can write to it immediately. Errors on an
/// unsafe name or a symlinked directory (the spawn is aborted upstream).
pub fn build_memory_block(
    user_base: &Path,
    cwd: &Path,
    scope: MemoryScope,
    agent_name: &str,
) -> Result<String, SubagentError> {
    let memory_dir = resolve_memory_dir(user_base, cwd, scope, agent_name)?;
    ensure_memory_dir(&memory_dir)?;
    let existing = read_memory_index(&memory_dir);
    let dir = memory_dir.display();

    let index = match &existing {
        Some(mem) => MEMORY_INDEX_PRESENT.replace("{index}", mem),
        None => MEMORY_INDEX_ABSENT.replace(
            "{path}",
            &memory_dir.join("MEMORY.md").display().to_string(),
        ),
    };

    // One scan: a memory dir path that spells `{index}` stays literal.
    Ok(fill_once(
        MEMORY_BLOCK,
        &[
            ("dir", &dir.to_string()),
            ("scope", scope_label(scope)),
            ("index", &index),
        ],
    ))
}

/// Replaces each `{name}` token from `values` in `template` in a single pass.
/// Substituted text is not rescanned, so values containing `{name}` stay
/// literal. Unknown tokens stay unchanged.
fn fill_once(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let hit = values
            .iter()
            .find(|(name, _)| after.starts_with(name) && after[name.len()..].starts_with('}'));
        match hit {
            Some((name, value)) => {
                out.push_str(value);
                rest = &after[name.len() + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Build the read-only `# Agent Memory (read-only)` block for agents that lack
/// write/edit tools. Does **not** create the directory — such agents can only
/// consume existing memory.
pub fn build_read_only_memory_block(
    user_base: &Path,
    cwd: &Path,
    scope: MemoryScope,
    agent_name: &str,
) -> Result<String, SubagentError> {
    let memory_dir = resolve_memory_dir(user_base, cwd, scope, agent_name)?;
    let existing = read_memory_index(&memory_dir);

    let index = match &existing {
        Some(mem) => MEMORY_INDEX_PRESENT.replace("{index}", mem),
        None => MEMORY_INDEX_ABSENT_READ_ONLY.to_string(),
    };

    Ok(fill_once(
        MEMORY_BLOCK_READ_ONLY,
        &[("scope", scope_label(scope)), ("index", &index)],
    ))
}

/// `# Agent Memory` block for a writable agent from
/// `crates/subagents/prompts/memory.md`. Placeholders: `{dir}`, `{scope}`, and `{index}`.
const MEMORY_BLOCK: &str = include_str!("../prompts/memory.md");

/// Read-only twin of [`MEMORY_BLOCK`]. Placeholders: `{scope}`, `{index}`.
const MEMORY_BLOCK_READ_ONLY: &str = include_str!("../prompts/memory-read-only.md");

/// `{index}` fill when a MEMORY.md exists. Placeholder: `{index}`.
const MEMORY_INDEX_PRESENT: &str = include_str!("../prompts/memory-index-present.md");

/// `{index}` fill when no MEMORY.md exists yet. Placeholder: `{path}`.
const MEMORY_INDEX_ABSENT: &str = include_str!("../prompts/memory-index-absent.md");

/// Read-only `{index}` fill when no memory exists yet.
const MEMORY_INDEX_ABSENT_READ_ONLY: &str =
    include_str!("../prompts/memory-index-absent-read-only.md");

/// The frontmatter scope keyword (matches `custom::parse_memory`).
fn scope_label(scope: MemoryScope) -> &'static str {
    match scope {
        MemoryScope::User => "user",
        MemoryScope::Project => "project",
        MemoryScope::Local => "local",
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn unsafe_names_are_rejected() {
        assert!(is_unsafe_name(""));
        assert!(is_unsafe_name("../escape"));
        assert!(is_unsafe_name("a/b"));
        assert!(is_unsafe_name("a\\b"));
        assert!(is_unsafe_name(".hidden")); // leading dot
        assert!(is_unsafe_name("_leading")); // leading underscore
        assert!(is_unsafe_name("-leading")); // leading hyphen
        assert!(is_unsafe_name(&"a".repeat(129))); // > 128
        assert!(is_unsafe_name("has space"));
    }

    #[test]
    fn safe_names_are_accepted() {
        assert!(!is_unsafe_name("Explore"));
        assert!(!is_unsafe_name("general-purpose"));
        assert!(!is_unsafe_name("my_agent.v2"));
        assert!(!is_unsafe_name("a"));
        assert!(!is_unsafe_name(&"a".repeat(128))); // exactly 128
    }

    #[test]
    fn resolve_maps_scopes() {
        let user_base = Path::new("/home/u/.sawyer/agent-memory");
        let cwd = Path::new("/proj");
        assert_eq!(
            resolve_memory_dir(user_base, cwd, MemoryScope::User, "Explore").unwrap(),
            PathBuf::from("/home/u/.sawyer/agent-memory/Explore")
        );
        assert_eq!(
            resolve_memory_dir(user_base, cwd, MemoryScope::Project, "Explore").unwrap(),
            PathBuf::from("/proj/.sawyer/agent-memory/Explore")
        );
        assert_eq!(
            resolve_memory_dir(user_base, cwd, MemoryScope::Local, "Explore").unwrap(),
            PathBuf::from("/proj/.sawyer/agent-memory-local/Explore")
        );
    }

    #[test]
    fn resolve_rejects_unsafe_name() {
        let base = Path::new("/base");
        assert!(resolve_memory_dir(base, base, MemoryScope::User, "../x").is_err());
    }

    #[test]
    fn writable_block_creates_dir_and_read_only_does_not() {
        let tmp = tempdir().unwrap();
        let base = tmp.path().join("user-mem");
        let cwd = tmp.path().join("proj");

        // Read-only first: must NOT create the dir.
        let ro =
            build_read_only_memory_block(&base, &cwd, MemoryScope::Project, "Explore").unwrap();
        assert!(ro.starts_with("# Agent Memory (read-only)"));
        assert!(ro.contains("Memory scope: project"));
        assert!(!cwd.join(".sawyer/agent-memory/Explore").exists());

        // Writable: creates the dir and points at it.
        let block = build_memory_block(&base, &cwd, MemoryScope::Project, "Explore").unwrap();
        let dir = cwd.join(".sawyer/agent-memory/Explore");
        assert!(dir.is_dir(), "writable block must create the memory dir");
        assert!(block.starts_with("# Agent Memory\n"));
        assert!(block.contains("Memory scope: project"));
        assert!(block.contains("No MEMORY.md exists yet"));
        assert!(block.contains("## Memory Instructions"));
        // The block is assembled from three files. Every placeholder is
        // filled, and the sections join in order with no seam.
        for placeholder in ["{dir}", "{scope}", "{index}", "{path}"] {
            assert!(
                !block.contains(placeholder),
                "{placeholder} left in {block}"
            );
            assert!(!ro.contains(placeholder), "{placeholder} left in {ro}");
        }
        assert!(
            block.contains("/\nMemory scope: project"),
            "the directory line and the scope line join with no seam: {block}"
        );
        assert!(
            block.contains("persistent memory.\n## Memory Instructions"),
            "{block}"
        );
        assert!(
            block.ends_with("- Manage memory files with the `read`, `write`, and `edit` tools."),
            "{block}"
        );
        assert!(ro.ends_with("create memory files."), "{ro}");
    }

    /// Regression: the old chain filled `{dir}` first and then scanned the
    /// header again for `{index}`. A cwd that spelled `{index}` got the
    /// memory index pasted into the path.
    #[test]
    fn a_dir_that_spells_a_placeholder_stays_literal() {
        let tmp = tempdir().unwrap();
        let base = tmp.path().join("user-mem");
        let cwd = tmp.path().join("proj{index}{scope}");
        // One component at a time, as the code builds it: on Windows a
        // joined "a/b" keeps its `/`, and the block shows `\`.
        let dir = cwd.join(".sawyer").join("agent-memory").join("Explore");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("MEMORY.md"), "INDEX-BODY").unwrap();

        let block = build_memory_block(&base, &cwd, MemoryScope::Project, "Explore").unwrap();
        assert!(
            block.contains(&format!("at: {}/\n", dir.display())),
            "{block}"
        );
        assert_eq!(block.matches("INDEX-BODY").count(), 1, "{block}");
    }

    #[test]
    fn existing_memory_is_surfaced() {
        let tmp = tempdir().unwrap();
        let base = tmp.path().join("user-mem");
        let cwd = tmp.path();
        let dir = cwd.join(".sawyer/agent-memory/Explore");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("MEMORY.md"), "line one\nline two").unwrap();

        let block = build_memory_block(&base, cwd, MemoryScope::Project, "Explore").unwrap();
        assert!(block.contains("## Current MEMORY.md\nline one\nline two"));
    }

    #[test]
    fn memory_index_truncates_at_200_lines() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let content = (1..=250)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.join("MEMORY.md"), &content).unwrap();

        let idx = read_memory_index(dir).unwrap();
        assert!(idx.ends_with("... (truncated at 200 lines)"));
        assert!(idx.contains("line 200"));
        assert!(!idx.contains("line 201"));
        // 200 kept lines + the truncation marker line.
        assert_eq!(idx.split('\n').count(), 201);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_memory_file_is_rejected() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let real = dir.join("real.md");
        std::fs::write(&real, "secret").unwrap();
        std::os::unix::fs::symlink(&real, dir.join("MEMORY.md")).unwrap();

        // read_memory_index must not follow the symlinked MEMORY.md.
        assert!(read_memory_index(dir).is_none());
        assert!(safe_read_file(&dir.join("MEMORY.md")).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_memory_dir_is_rejected() {
        let tmp = tempdir().unwrap();
        let base = tmp.path().join("user-mem");
        let cwd = tmp.path();
        // Pre-create a symlinked project memory dir target.
        let target = cwd.join("target-dir");
        std::fs::create_dir_all(&target).unwrap();
        let link_parent = cwd.join(".sawyer/agent-memory");
        std::fs::create_dir_all(&link_parent).unwrap();
        std::os::unix::fs::symlink(&target, link_parent.join("Explore")).unwrap();

        // ensure_memory_dir + read_memory_index both refuse the symlinked dir.
        let dir = link_parent.join("Explore");
        assert!(ensure_memory_dir(&dir).is_err());
        assert!(read_memory_index(&dir).is_none());
        assert!(build_memory_block(&base, cwd, MemoryScope::Project, "Explore").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn broken_symlinked_memory_dir_and_file_are_rejected() {
        let tmp = tempdir().unwrap();
        let base = tmp.path().join("user-mem");
        let cwd = tmp.path();
        let missing_target = cwd.join("does-not-exist");
        let link_parent = cwd.join(".sawyer/agent-memory");
        std::fs::create_dir_all(&link_parent).unwrap();
        let broken_dir = link_parent.join("Explore");
        std::os::unix::fs::symlink(&missing_target, &broken_dir).unwrap();

        let err = ensure_memory_dir(&broken_dir).unwrap_err();
        assert!(
            err.to_string().contains("symlinked memory directory"),
            "{err}"
        );
        assert!(!missing_target.exists());
        assert!(read_memory_index(&broken_dir).is_none());
        assert!(build_memory_block(&base, cwd, MemoryScope::Project, "Explore").is_err());

        let real_dir = cwd.join("real-dir");
        std::fs::create_dir_all(&real_dir).unwrap();
        let broken_file = real_dir.join("MEMORY.md");
        std::os::unix::fs::symlink(cwd.join("missing.md"), &broken_file).unwrap();
        assert!(safe_read_file(&broken_file).is_none());
        assert!(read_memory_index(&real_dir).is_none());
    }
}
