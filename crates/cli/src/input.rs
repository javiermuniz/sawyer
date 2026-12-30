//! Input assembly for non-interactive runs: project context-file discovery,
//! `@file` mention expansion, piped-stdin capture, and the initial-message
//! combination.
//!
//! Input assembly covers three steps:
//! - Context files: walk from `cwd` to root plus the global config dir, taking
//!   the first match of `[AGENTS.md, CLAUDE.md]` (case-insensitive) per dir.
//! - `@file` mentions: inline text files as `<file name="..">..</file>` and
//!   attach detected images.
//! - Initial message: combine piped stdin, `@file` text, and the CLI prompt.

use std::collections::HashSet;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};

use sawyer_ai::ImageContent;

use crate::config::paths;

/// Context filenames tried per directory, in priority order.
/// Matched case-insensitively (`AGENTS.md`, `AGENTS.MD`, `CLAUDE.md`, `CLAUDE.MD`).
const CONTEXT_FILE_NAMES: &[&str] = &["AGENTS.md", "CLAUDE.md"];

/// Read piped (non-TTY) stdin.
/// Returns `Some(content)` only when stdin is not a terminal and trimmed text is
/// non-empty.
pub fn read_piped_stdin() -> Option<String> {
    if std::io::stdin().is_terminal() {
        return None;
    }
    let mut buf = String::new();
    if std::io::stdin().read_to_string(&mut buf).is_ok() && !buf.trim().is_empty() {
        Some(buf.trim().to_string())
    } else {
        None
    }
}

/// The first context file in `dir` matching [`CONTEXT_FILE_NAMES`]
/// case-insensitively (AGENTS over CLAUDE), as `(absolute_path, content)`. An
/// empty or unreadable match falls through to the next candidate so an empty
/// marker doesn't shadow a populated one.
fn load_context_file_from_dir(dir: &Path) -> Option<(PathBuf, String)> {
    let entries: Vec<std::fs::DirEntry> = std::fs::read_dir(dir).ok()?.flatten().collect();
    for candidate in CONTEXT_FILE_NAMES {
        let Some(entry) = entries.iter().find(|e| {
            e.file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(candidate)
        }) else {
            continue;
        };
        let path = entry.path();
        if let Ok(content) = std::fs::read_to_string(&path) {
            if !content.trim().is_empty() {
                return Some((path, content));
            }
        }
    }
    None
}

/// Load project context files for `cwd` as `(display_path, content)`.
///
/// Loads the global config dir (`~/.sawyer`) first, then every ancestor of `cwd`
/// from root down to `cwd`. Deduplicates by absolute path and keeps absolute
/// display paths.
pub fn load_context_files(cwd: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(PathBuf, String)> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    if let Some((path, content)) = load_context_file_from_dir(&paths::config_dir()) {
        if seen.insert(path.clone()) {
            out.push((path, content));
        }
    }

    // Collect ancestors root-first while walking up.
    let mut ancestors: Vec<(PathBuf, String)> = Vec::new();
    let mut current = cwd.to_path_buf();
    loop {
        if let Some((path, content)) = load_context_file_from_dir(&current) {
            if seen.insert(path.clone()) {
                ancestors.insert(0, (path, content));
            }
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => break,
        }
    }
    out.extend(ancestors);

    out.into_iter()
        .map(|(path, content)| (path.to_string_lossy().into_owned(), content))
        .collect()
}

/// `@file` expansion result: inlined text plus any image attachments.
#[derive(Debug, Default)]
pub struct ProcessedFiles {
    /// `<file name="..">..</file>` blocks for every (non-empty) file.
    pub text: String,
    /// Image attachments for files detected as supported images.
    pub images: Vec<ImageContent>,
}

/// Resolve a `@file` argument to an absolute path.
/// Strips a `file://` scheme, expands a leading `~`, and resolves relative to `cwd`.
fn resolve_read_path(cwd: &Path, arg: &str) -> PathBuf {
    let arg = arg.strip_prefix("file://").unwrap_or(arg);
    let expanded: PathBuf = if arg == "~" {
        paths::home_dir().unwrap_or_else(|| PathBuf::from(arg))
    } else if let Some(rest) = arg.strip_prefix("~/") {
        match paths::home_dir() {
            Some(home) => home.join(rest),
            None => PathBuf::from(arg),
        }
    } else {
        PathBuf::from(arg)
    };
    if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    }
}

/// Expand `@file` arguments into inlined text and image attachments.
///
/// A missing file returns an error. An empty file is skipped. A detected image
/// attaches raw base64 bytes with a `<file name="..">` marker. Other files
/// inline verbatim.
pub fn process_file_mentions(cwd: &Path, file_args: &[String]) -> Result<ProcessedFiles, String> {
    use base64::Engine;

    let mut out = ProcessedFiles::default();
    for file_arg in file_args {
        let abs = resolve_read_path(cwd, file_arg);
        let display = abs.to_string_lossy();

        let metadata = std::fs::metadata(&abs).map_err(|_| format!("file not found: {display}"))?;
        if metadata.len() == 0 {
            continue; // Skip empty files.
        }

        let bytes =
            std::fs::read(&abs).map_err(|e| format!("could not read file {display}: {e}"))?;

        if let Some(mime) = sawyer_tools::mime::detect_supported_image_mime_type(&bytes) {
            let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
            out.images.push(ImageContent {
                data,
                mime_type: mime.to_string(),
            });
            out.text
                .push_str(&format!("<file name=\"{display}\"></file>\n"));
        } else {
            let content = String::from_utf8(bytes)
                .map_err(|_| format!("could not read file {display}: not valid UTF-8"))?;
            out.text
                .push_str(&format!("<file name=\"{display}\">\n{content}\n</file>\n"));
        }
    }
    Ok(out)
}

/// Combine piped stdin, `@file` text, and the CLI prompt into one message.
/// Concatenates stdin, file text, and prompt in that order with no separator.
pub fn build_initial_message(stdin: Option<String>, file_text: String, prompt: String) -> String {
    let parts = [stdin.unwrap_or_default(), file_text, prompt];
    let len = parts.iter().map(String::len).sum::<usize>();
    let mut parts = parts.into_iter().filter(|part| !part.is_empty());
    let mut message = parts.next().unwrap_or_default();
    message.reserve_exact(len - message.len());
    for part in parts {
        message.push_str(&part);
    }
    // File expansion can leave spare capacity. Keep only the assembled prompt
    // through the run, including when it came from a single file.
    message.into_boxed_str().into_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn lone_headless_text_reuses_its_allocation() {
        for source in 0..3 {
            let text = "한🪶".repeat(8192);
            let allocation = text.as_ptr();
            let mut parts = [String::new(), String::new(), String::new()];
            parts[source] = text;
            let [stdin, file, prompt] = parts;
            let message = build_initial_message(Some(stdin), file, prompt);
            assert_eq!(message.as_ptr(), allocation, "source {source}");
        }
    }

    #[test]
    fn build_initial_message_joins_in_order() {
        assert_eq!(
            build_initial_message(Some("STDIN".into()), "FILES".into(), "MSG".into()),
            "STDINFILESMSG"
        );
        assert_eq!(
            build_initial_message(None, String::new(), "just the prompt".into()),
            "just the prompt"
        );
        assert_eq!(
            build_initial_message(Some("only stdin".into()), String::new(), String::new()),
            "only stdin"
        );
        assert_eq!(
            build_initial_message(None, String::new(), String::new()),
            ""
        );
    }

    #[test]
    fn build_initial_message_preserves_literal_prompt_bytes() {
        let prompt = "- item\n";
        assert_eq!(
            build_initial_message(None, String::new(), prompt.into()),
            prompt
        );
    }

    #[test]
    fn prompt_drops_spare_capacity_from_file_expansion() {
        let mut file_text = String::with_capacity(65_536);
        file_text.push_str("file");
        let message = build_initial_message(None, file_text, " and prompt".into());
        assert_eq!(message, "file and prompt");
        assert_eq!(message.capacity(), message.len());
    }

    #[test]
    fn context_files_walk_ancestors_root_first() {
        let root = tempdir().unwrap();
        let nested = root.path().join("a/b/c");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.path().join("AGENTS.md"), "root rules").unwrap();
        fs::write(nested.join("CLAUDE.md"), "leaf rules").unwrap();

        let files = load_context_files(&nested);
        // Root ancestor precedes the leaf (root-first ordering).
        let joined: Vec<&str> = files.iter().map(|(_, c)| c.as_str()).collect();
        let root_idx = joined.iter().position(|c| *c == "root rules");
        let leaf_idx = joined.iter().position(|c| *c == "leaf rules");
        assert!(root_idx.is_some() && leaf_idx.is_some());
        assert!(root_idx < leaf_idx, "root should come before leaf");
    }

    #[test]
    fn context_file_prefers_agents_over_claude_case_insensitive() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("agents.md"), "agents wins").unwrap();
        fs::write(dir.path().join("CLAUDE.md"), "claude loses").unwrap();
        let (_, content) = load_context_file_from_dir(dir.path()).unwrap();
        assert_eq!(content, "agents wins");
    }

    #[test]
    fn empty_context_file_is_skipped() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("AGENTS.md"), "   \n").unwrap();
        fs::write(dir.path().join("CLAUDE.md"), "fallback").unwrap();
        let (_, content) = load_context_file_from_dir(dir.path()).unwrap();
        assert_eq!(content, "fallback");
    }

    #[test]
    fn process_mentions_inlines_text_and_skips_empty() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "hello").unwrap();
        fs::write(dir.path().join("empty.txt"), "").unwrap();
        let processed =
            process_file_mentions(dir.path(), &["a.txt".to_string(), "empty.txt".to_string()])
                .unwrap();
        assert!(processed.images.is_empty());
        let abs = dir.path().join("a.txt");
        assert_eq!(
            processed.text,
            format!("<file name=\"{}\">\nhello\n</file>\n", abs.display())
        );
    }

    #[test]
    fn process_mentions_attaches_images() {
        let dir = tempdir().unwrap();
        // Minimal valid PNG header recognized by the mime sniffer.
        let mut png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend_from_slice(&[0, 0, 0, 13]); // IHDR length
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&[0u8; 16]);
        fs::write(dir.path().join("img.png"), &png).unwrap();

        let processed = process_file_mentions(dir.path(), &["img.png".to_string()]).unwrap();
        assert_eq!(processed.images.len(), 1);
        assert_eq!(processed.images[0].mime_type, "image/png");
        assert!(processed.text.contains("img.png\"></file>"));
    }

    #[test]
    fn process_mentions_missing_file_is_error() {
        let dir = tempdir().unwrap();
        let err = process_file_mentions(dir.path(), &["nope.txt".to_string()]).unwrap_err();
        assert!(err.contains("file not found"));
    }
}
