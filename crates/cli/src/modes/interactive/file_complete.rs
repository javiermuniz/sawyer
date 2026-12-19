//! `@file` path autocomplete for the editor.
//!
//! When the token under the cursor starts with `@`, walk the working tree
//! (bounded, skipping VCS, build dirs, and hidden entries) and fuzzy-rank the
//! relative paths. The fuzzy scorer lives in [`crate::modes::list_select`], and
//! [`rank`] is a thin wrapper over it.

use std::path::Path;

/// Directories never descended into during the walk.
const SKIP_DIRS: &[&str] = &[
    sawyer_gitdir::DOT_GIT,
    "target",
    "node_modules",
    ".dev-data",
    "dist",
    "build",
];

/// Upper bound on entries collected, so the walk stays cheap on huge trees.
const MAX_ENTRIES: usize = 5000;

/// Maximum directory depth to descend during the walk.
const MAX_DEPTH: usize = 32;

/// Collect relative paths under `root`.
/// Skip hidden entries, ignored build directories, and symlinks.
/// Return directories with a trailing `/`.
pub fn collect_paths(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    walk(root, root, 0, &mut out);
    out.sort();
    out
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > MAX_DEPTH || out.len() >= MAX_ENTRIES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<_> = entries.flatten().collect();
    children.sort_by_key(std::fs::DirEntry::file_name);
    for entry in children {
        if out.len() >= MAX_ENTRIES {
            return;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // Skip symlinks so symlink cycles cannot loop forever.
        if file_type.is_symlink() {
            continue;
        }
        let is_dir = file_type.is_dir();
        if is_dir && SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        let mut display = rel.to_string_lossy().replace('\\', "/");
        if is_dir {
            display.push('/');
            out.push(display);
            walk(root, &path, depth + 1, out);
        } else {
            out.push(display);
        }
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use crate::modes::list_select::{self, MatchMode};
    use std::fs;
    use tempfile::tempdir;

    fn rank<'a>(paths: &'a [String], query: &str, limit: usize) -> Vec<&'a str> {
        list_select::rank_indices(
            paths,
            query,
            MatchMode::Subsequence,
            |p| p.as_str().into(),
            limit,
        )
        .into_iter()
        .map(|(i, _)| paths[i].as_str())
        .collect()
    }

    #[test]
    fn collect_skips_hidden_and_build_dirs() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::create_dir_all(dir.path().join("target/debug")).unwrap();
        fs::create_dir_all(sawyer_gitdir::dot_git(dir.path())).unwrap();
        fs::write(dir.path().join("src/lexer.rs"), "").unwrap();
        fs::write(dir.path().join("README.md"), "").unwrap();
        fs::write(dir.path().join("target/debug/out"), "").unwrap();

        let paths = collect_paths(dir.path());
        assert!(paths.iter().any(|p| p == "src/lexer.rs"));
        assert!(paths.iter().any(|p| p == "README.md"));
        assert!(paths.iter().any(|p| p == "src/"));
        assert!(!paths.iter().any(|p| p.contains("target")));
        assert!(!paths.iter().any(|p| p.contains(sawyer_gitdir::DOT_GIT)));
    }

    #[cfg(unix)]
    #[test]
    fn platform_collect_skips_symlink_cycles() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("ok.txt"), "").unwrap();
        symlink(dir.path(), sub.join("loop")).unwrap();

        let paths = collect_paths(dir.path());
        assert!(paths.iter().any(|p| p == "sub/ok.txt"));
        assert!(!paths.iter().any(|p| p.contains("loop")));
    }

    #[test]
    fn platform_collect_respects_depth_cap() {
        let dir = tempdir().unwrap();
        let mut current = dir.path().to_path_buf();
        for level in 0..=(MAX_DEPTH + 3) {
            current = current.join(format!("d{level}"));
            fs::create_dir(&current).unwrap();
        }
        fs::write(current.join("too_deep.txt"), "").unwrap();

        let paths = collect_paths(dir.path());
        assert!(!paths.iter().any(|p| p.ends_with("too_deep.txt")));
    }

    #[test]
    fn rank_returns_best_first() {
        let paths = vec![
            "src/lexer.rs".to_string(),
            "docs/complex.md".to_string(),
            "src/lib.rs".to_string(),
        ];
        let ranked = rank(&paths, "lex", 10);
        assert_eq!(ranked.first(), Some(&"src/lexer.rs"));
    }

    #[test]
    fn rank_empty_query_keeps_order() {
        let paths = vec!["a".to_string(), "b".to_string()];
        assert_eq!(rank(&paths, "", 10), vec!["a", "b"]);
    }
}
