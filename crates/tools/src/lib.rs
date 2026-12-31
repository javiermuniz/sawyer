//! `sawyer-tools` provides the built-in tools and the native [`ExecutionEnv`].
//!
//! Each tool implements [`crate::AgentTool`] and runs against an
//! `Arc<dyn ExecutionEnv>` (for example [`NativeEnv`]).
//!
//! Built-in tools include `read`, `bash`, `write`, `edit`, `grep`, `find`, and
//! `ls`. Each returns plain text and optional structured details.
//!
//! `find` and `grep` walk the workspace in-process via [`ExecutionEnv`] and the
//! `regex` crate. Both skip the directories listed in [`SKIP_DIRS`] rather than
//! parsing `.gitignore`. `grep` searches hidden files (except `.git`) and skips
//! binary files that contain a NUL byte in the first 8 KiB. `find` skips hidden
//! dotfiles.

pub mod ask_user;
pub mod bash;
pub mod edit;
pub mod find;
pub mod grep;
pub mod ls;
pub mod malloc;
pub mod mime;
pub mod native_env;
pub mod present_plan;
pub mod read;
pub mod read_only_bash;
pub mod truncate;
pub mod write;

pub mod env;
pub use env::{
    EnvError, EnvErrorKind, ExecOptions, ExecResult, ExecutionEnv, FileInfo, FileKind, OnData,
};
pub mod native_tool;
mod tool;
pub use sawyer_runtime_interfaces::{
    NestedCalls, TimeoutPolicy, ToolBehavior, ToolExecutionMode, ToolOutput as AgentToolResult,
};
pub use tool::{AgentTool, ToolError, ToolProgressSender, ABORTED_MESSAGE};

pub use ask_user::{AskBroker, AskUserTool};
pub use bash::BashTool;
pub use edit::EditTool;
pub use find::FindTool;
pub use grep::GrepTool;
pub use ls::LsTool;
pub use native_env::NativeEnv;
pub use present_plan::PresentPlanTool;
pub use read::ReadTool;
pub use read_only_bash::{classify_read_only, ReadOnlyBashTool};
pub use write::WriteTool;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::native_tool::SelectedTool;
use regex::Regex;

/// Built-ins that operate entirely in the local execution environment.
pub fn local_tools(env: Arc<dyn ExecutionEnv>) -> Vec<Arc<dyn AgentTool>> {
    vec![
        Arc::new(ReadTool::new(env.clone())),
        Arc::new(ls::LsTool::new(env.clone())),
        Arc::new(find::FindTool::new(env.clone())),
        Arc::new(grep::GrepTool::new(env.clone())),
        Arc::new(WriteTool::new(env.clone())),
        Arc::new(EditTool::new(env.clone())),
        Arc::new(BashTool::new(env)),
    ]
}

/// Apply this policy only after filtering out tools that the user disabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalToolMode {
    Default,
    Explicit,
    ReadOnlyBash,
}

impl LocalToolMode {
    /// Reserve native search for Plan mode when unrestricted Bash can handle searches.
    pub fn take_plan_search(self, tools: &mut Vec<SelectedTool>) -> Vec<SelectedTool> {
        if self != Self::Default || !tools.iter().any(|t| t.name() == "bash") {
            return Vec::new();
        }
        tools
            .extract_if(.., |tool| {
                matches!(tool, SelectedTool::Native(t) if matches!(t.name(), "ls" | "find" | "grep"))
            })
            .collect()
    }
}

/// Restrict an already-bound tool list for interactive plan mode.
pub fn read_only_view(tools: &[SelectedTool], env: Arc<dyn ExecutionEnv>) -> Vec<SelectedTool> {
    let mut out: Vec<SelectedTool> = Vec::with_capacity(tools.len());
    for tool in tools {
        if let SelectedTool::Bound(remote) = tool {
            if remote.plan_allowed() {
                out.push(tool.clone());
            }
            continue;
        }
        match tool.name() {
            "write" | "edit" => continue,
            "bash" => out.push(SelectedTool::Native(Arc::new(ReadOnlyBashTool::new(
                env.clone(),
            )))),
            _ => out.push(tool.clone()),
        }
    }
    out
}

/// The main loop's plan-mode tool set: [`read_only_view`] plus the
/// plan-mode-only `present_plan` tool (the gate's entry point).
///
/// `derived` makes a tool from the read-only view, for example a tool that
/// calls the tools of the run. Such a tool must come from `derived`, and
/// not from `tools`: then it has only the tools of the view.
pub fn plan_mode_tools(
    tools: &[SelectedTool],
    env: Arc<dyn ExecutionEnv>,
    derived: impl FnOnce(&[SelectedTool]) -> Option<SelectedTool>,
) -> Vec<SelectedTool> {
    let mut out = read_only_view(tools, env);
    out.extend(derived(&out));
    out.push(SelectedTool::Native(Arc::new(PresentPlanTool)));
    out
}

/// Directories skipped during recursive walks (VCS, build outputs, deps).
/// `.git` is always skipped, even when hidden entries are otherwise included.
pub(crate) const SKIP_DIRS: &[&str] = &[
    sawyer_gitdir::DOT_GIT,
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "__pycache__",
    ".next",
];

/// Expand a leading `~` or `~/` to the home directory and strip a `file://`
/// prefix. Leave all other paths unchanged.
pub(crate) fn expand_user_path(path: &str) -> String {
    // Drop a `file://` scheme so `file:///a/b` becomes `/a/b`.
    let path = path.strip_prefix("file://").unwrap_or(path);
    if path == "~" {
        if let Some(home) = dirs::home_dir() {
            return home.to_string_lossy().into_owned();
        }
    } else if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    path.to_string()
}

/// Resolve a possibly-relative path against `cwd` (absolute paths pass through).
/// A leading `~` and a `file://` scheme are expanded first.
pub(crate) fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let expanded = expand_user_path(path);
    let p = Path::new(&expanded);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

/// NARROW NO-BREAK SPACE — what macOS puts before AM/PM in screenshot names.
const NARROW_NO_BREAK_SPACE: char = '\u{202F}';
/// RIGHT SINGLE QUOTATION MARK — what macOS uses where users type `'`.
const RIGHT_SINGLE_QUOTE: char = '\u{2019}';

/// Resolve a path for a tool that expects an existing file, with fallbacks for
/// macOS filename variants.
///
/// Resolves like [`resolve`]. If that path does not exist, probes macOS
/// screenshot filename variants via `env.exists` and returns the first match.
/// Falls back to the plain resolved path when none match so genuine misses
/// report the caller's path.
///
/// macOS screenshots put a NARROW NO-BREAK SPACE (U+202F) before AM/PM, which
/// models often normalize to a plain ASCII space. This helper also checks NFD
/// decomposition and the curly apostrophe U+2019.
pub(crate) async fn resolve_existing_path(env: &dyn ExecutionEnv, path: &str) -> PathBuf {
    let resolved = resolve(env.cwd(), path);
    if env.exists(&resolved).await.unwrap_or(false) {
        return resolved;
    }
    for candidate in screenshot_path_variants(&resolved) {
        if env.exists(&candidate).await.unwrap_or(false) {
            return candidate;
        }
    }
    resolved
}

/// Ordered, de-duplicated filename variants tried when an exact path is missing
/// (see [`resolve_existing_path`]): macOS AM/PM narrow space, NFD, curly quote,
/// and NFD+curly combined (French screenshots like `Capture d'écran`). Variants
/// equal to the original are dropped.
fn screenshot_path_variants(resolved: &Path) -> Vec<PathBuf> {
    use unicode_normalization::UnicodeNormalization;

    let base = resolved.to_string_lossy().into_owned();
    let nfd: String = base.nfd().collect();
    let mut seen: Vec<String> = vec![base.clone()];
    let mut out: Vec<PathBuf> = Vec::new();
    for candidate in [
        macos_ampm_variant(&base),
        nfd.clone(),
        curly_quote_variant(&base),
        curly_quote_variant(&nfd),
    ] {
        if !seen.contains(&candidate) {
            seen.push(candidate.clone());
            out.push(PathBuf::from(candidate));
        }
    }
    out
}

/// Replace a plain ASCII space with U+202F before `AM.` or `PM.` (case-insensitive).
///
/// `find(' ')` only lands on an ASCII space, so slicing around it stays
/// UTF-8-safe even when the path contains multibyte characters.
fn macos_ampm_variant(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find(' ') {
        let (before, after) = rest.split_at(pos);
        let tail = &after[1..]; // everything past the space
        let bytes = tail.as_bytes();
        let is_ampm = bytes.len() >= 3
            && matches!(bytes[0], b'A' | b'a' | b'P' | b'p')
            && matches!(bytes[1], b'M' | b'm')
            && bytes[2] == b'.';
        out.push_str(before);
        out.push(if is_ampm { NARROW_NO_BREAK_SPACE } else { ' ' });
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Replace straight apostrophes with U+2019 (macOS screenshot names use it).
fn curly_quote_variant(s: &str) -> String {
    s.replace('\'', &RIGHT_SINGLE_QUOTE.to_string())
}

/// Recursively walk `root`, returning files (and dirs when `include_dirs`) up to
/// `limit` entries. Always skips [`SKIP_DIRS`]; dotfile entries are skipped
/// unless `include_hidden` is set (ripgrep `--hidden`, minus the always-skipped
/// `.git`). Results are sorted by path for deterministic output.
pub(crate) async fn walk(
    env: &dyn ExecutionEnv,
    root: &Path,
    include_dirs: bool,
    include_hidden: bool,
    limit: usize,
) -> Result<Vec<FileInfo>, EnvError> {
    let mut out: Vec<FileInfo> = Vec::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= limit {
            break;
        }
        let entries = match env.list_dir(&dir).await {
            Ok(entries) => entries,
            // A directory we cannot read (permissions, races) is skipped.
            Err(_) => continue,
        };
        for entry in entries {
            // `.git` and other heavy dirs are always skipped (it lives in
            // SKIP_DIRS); other dotfiles only when not including hidden.
            if SKIP_DIRS.contains(&entry.name.as_str()) {
                continue;
            }
            if !include_hidden && entry.name.starts_with('.') {
                continue;
            }
            match entry.kind {
                FileKind::Dir => {
                    stack.push(entry.path.clone());
                    if include_dirs {
                        out.push(entry);
                    }
                }
                _ => out.push(entry),
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.truncate(limit);
    Ok(out)
}

/// Compile a glob (`*`, `**`, `?`) to an anchored regex. `*` matches within a
/// path segment; `**` matches across segments.
pub(crate) fn glob_to_regex(glob: &str) -> Result<Regex, regex::Error> {
    let mut re = String::from("^");
    let mut chars = glob.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    // Consume an immediately following '/' so `**/x` matches `x`.
                    if chars.peek() == Some(&'/') {
                        chars.next();
                    }
                    re.push_str(".*");
                } else {
                    re.push_str("[^/]*");
                }
            }
            '?' => re.push('.'),
            '.' | '+' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' | '\\' => {
                re.push('\\');
                re.push(c);
            }
            _ => re.push(c),
        }
    }
    re.push('$');
    Regex::new(&re)
}

/// Display `path` relative to `root` (falls back to the full path if `path` is
/// not under `root`, or to the absolute path when they are equal). On Windows
/// the separators are normalized to `/`: these strings feed glob matching
/// (whose regexes use `/`) and model/user-facing labels, and Windows APIs
/// accept forward slashes anyway. Unix is untouched — backslash is a legal
/// filename character there.
pub(crate) fn display_rel(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let s = rel.to_string_lossy();
    let s = if s.is_empty() {
        path.to_string_lossy().into_owned()
    } else {
        s.into_owned()
    };
    #[cfg(windows)]
    let s = s.replace('\\', "/");
    s
}

/// Crate version, sourced from Cargo metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod platform_path_variant_tests {
    use super::*;

    #[test]
    fn ampm_variant_swaps_space_for_narrow_no_break_space() {
        assert_eq!(
            macos_ampm_variant("/a/Screenshot at 3.57.53 PM.png"),
            "/a/Screenshot at 3.57.53\u{202f}PM.png"
        );
        // Case-insensitive, and only the AM/PM space is touched.
        assert_eq!(
            macos_ampm_variant("/a/note 9.00.00 am.txt"),
            "/a/note 9.00.00\u{202f}am.txt"
        );
    }

    #[test]
    fn ampm_variant_leaves_unrelated_spaces_alone() {
        // "PM" not followed by a dot, and plain words, are untouched.
        assert_eq!(
            macos_ampm_variant("/a/the PM signed off.txt"),
            "/a/the PM signed off.txt"
        );
        assert_eq!(macos_ampm_variant("/a/b c d.txt"), "/a/b c d.txt");
    }

    #[test]
    fn curly_quote_variant_swaps_straight_apostrophe() {
        assert_eq!(
            curly_quote_variant("/a/Capture d'écran.png"),
            "/a/Capture d\u{2019}écran.png"
        );
    }

    #[test]
    fn variants_drop_no_op_candidates_and_keep_order() {
        // A path with none of the quirks yields no variants.
        assert!(screenshot_path_variants(Path::new("/a/plain.txt")).is_empty());

        // AM/PM path yields the narrow-space variant first.
        let v = screenshot_path_variants(Path::new("/a/x 1.00.00 PM.png"));
        assert_eq!(v[0], PathBuf::from("/a/x 1.00.00\u{202f}PM.png"));
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod platform_tests;

#[cfg(test)]
mod write_effect_tests;

#[cfg(test)]
mod platform_plan_view_tests {
    use super::*;
    use crate::native_env::NativeEnv;

    #[test]
    fn remote_plan_access_is_explicit_and_not_a_name_check() {
        let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(std::env::temp_dir()));
        let tool = local_tools(env.clone())
            .into_iter()
            .find(|tool| tool.name() == "read")
            .unwrap();
        let (inner, _) = native_tool::adapt_native_tool(tool, ToolExecutionMode::Sequential);
        for allowed in [false, true] {
            let remote = native_tool::RemoteTool::new(inner.clone()).with_plan_access(allowed);
            let tools = [SelectedTool::Bound(Arc::new(remote))];
            assert_eq!(
                read_only_view(&tools, env.clone()).len(),
                usize::from(allowed)
            );
        }
    }

    #[test]
    fn read_only_view_drops_writers_and_restricts_bash() {
        let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(std::env::temp_dir()));
        let full: Vec<_> = local_tools(env.clone())
            .into_iter()
            .map(SelectedTool::Native)
            .collect();
        let ro = read_only_view(&full, env);
        let names: Vec<&str> = ro.iter().map(|t| t.name()).collect();
        assert!(
            !names.contains(&"write") && !names.contains(&"edit"),
            "writers dropped: {names:?}"
        );
        assert!(
            names.contains(&"read") && names.contains(&"grep"),
            "read tools kept: {names:?}"
        );
        let bash = ro
            .iter()
            .find(|t| t.name() == "bash")
            .expect("bash present");
        assert!(
            matches!(bash, SelectedTool::Native(tool) if tool.description().contains("READ-ONLY")),
            "bash is the restricted variant"
        );
    }

    #[test]
    fn present_plan_is_plan_mode_only() {
        let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(std::env::temp_dir()));
        let full: Vec<_> = local_tools(env.clone())
            .into_iter()
            .map(SelectedTool::Native)
            .collect();
        let full_names: Vec<&str> = full.iter().map(|t| t.name()).collect();
        assert!(
            !full_names.contains(&"present_plan"),
            "never in the build-mode set: {full_names:?}"
        );

        // read_only_view stays a pure filter — it does not add the tool.
        let ro = read_only_view(&full, env.clone());
        assert!(!ro.iter().any(|t| t.name() == "present_plan"));

        // plan_mode_tools = read_only_view + present_plan.
        let plan = plan_mode_tools(&full, env, |_| None);
        let plan_names: Vec<&str> = plan.iter().map(|t| t.name()).collect();
        assert!(plan_names.contains(&"present_plan"), "{plan_names:?}");
        assert!(
            !plan_names.contains(&"write") && !plan_names.contains(&"edit"),
            "still read-only: {plan_names:?}"
        );
        let bash = plan
            .iter()
            .find(|t| t.name() == "bash")
            .expect("bash present");
        assert!(
            matches!(bash, SelectedTool::Native(tool) if tool.description().contains("READ-ONLY")),
            "bash stays restricted in plan mode"
        );
    }
}
