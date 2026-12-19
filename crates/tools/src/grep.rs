//! `grep` searches file contents for a regex using an in-process workspace walk.

use std::sync::Arc;

use async_trait::async_trait;
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{AgentTool, AgentToolResult, ToolError, ToolProgressSender};
use crate::{ExecutionEnv, FileKind};
use sawyer_runtime_interfaces::AbortSignal;

use crate::truncate::{truncate_head, truncate_line, DEFAULT_MAX_BYTES, GREP_MAX_LINE_LENGTH};
use crate::{display_rel, glob_to_regex, resolve, walk};

const DEFAULT_LIMIT: usize = 100;
const WALK_CAP: usize = 100_000;
/// A file with a NUL byte in its first bytes is binary, and `grep` skips it.
/// ripgrep and git use the same test. A text file has no size limit.
const BINARY_HEAD_BYTES: usize = 8 * 1024;

pub struct GrepTool {
    env: Arc<dyn ExecutionEnv>,
}

impl GrepTool {
    pub fn new(env: Arc<dyn ExecutionEnv>) -> Self {
        Self { env }
    }
}

#[derive(Deserialize)]
struct GrepArgs {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(rename = "ignoreCase")]
    ignore_case: Option<bool>,
    literal: Option<bool>,
    context: Option<usize>,
    limit: Option<usize>,
}

#[async_trait]
impl AgentTool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn abort_by_drop(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Search file contents for a regex (or literal) pattern, recursively from \
         the given path. Skips VCS/build/dependency directories and dotfiles. \
         Optionally filter files by glob and show surrounding context lines."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Search pattern (regex or literal string)" },
                "path": { "type": "string", "description": "Directory or file to search (default: current directory)" },
                "glob": { "type": "string", "description": "Filter files by glob pattern, e.g. '*.rs' or '**/*.test.ts'" },
                "ignoreCase": { "type": "boolean", "description": "Case-insensitive search (default: false)" },
                "literal": { "type": "boolean", "description": "Treat pattern as a literal string instead of regex (default: false)" },
                "context": { "type": "number", "description": "Lines of context to show before and after each match (default: 0)" },
                "limit": { "type": "number", "description": "Maximum number of matches to return (default: 100)" }
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        _signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let args: GrepArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::new(format!("invalid grep arguments: {e}")))?;
        let root = resolve(self.env.cwd(), args.path.as_deref().unwrap_or("."));
        let limit = args.limit.unwrap_or(DEFAULT_LIMIT);
        let context = args.context.unwrap_or(0);

        let raw_pattern = if args.literal.unwrap_or(false) {
            regex::escape(&args.pattern)
        } else {
            args.pattern.clone()
        };
        let regex = RegexBuilder::new(&raw_pattern)
            .case_insensitive(args.ignore_case.unwrap_or(false))
            .build()
            .map_err(|e| ToolError::new(format!("invalid pattern: {e}")))?;

        // Resolve the set of files to search: a single file, or a recursive walk.
        let info = self
            .env
            .file_info(&root)
            .await
            .map_err(|e| ToolError::new(e.to_string()))?;
        let files: Vec<std::path::PathBuf> = if info.kind == FileKind::File {
            vec![root.clone()]
        } else {
            let glob_re = match &args.glob {
                Some(g) => Some(
                    glob_to_regex(g).map_err(|e| ToolError::new(format!("invalid glob: {e}")))?,
                ),
                None => None,
            };
            let glob_full_path = args.glob.as_deref().is_some_and(|g| g.contains('/'));
            // grep searches hidden dotfiles like ripgrep --hidden (except .git,
            // which stays in SKIP_DIRS); include_hidden = true.
            walk(self.env.as_ref(), &root, false, true, WALK_CAP)
                .await
                .map_err(|e| ToolError::new(e.to_string()))?
                .into_iter()
                .filter(|f| match &glob_re {
                    None => true,
                    Some(re) => {
                        let rel = display_rel(&root, &f.path);
                        let hay = if glob_full_path {
                            rel.as_str()
                        } else {
                            f.name.as_str()
                        };
                        re.is_match(hay)
                    }
                })
                .map(|f| f.path)
                .collect()
        };

        let mut out: Vec<String> = Vec::new();
        let mut matches = 0usize;
        // Long lines are clipped so a single huge line can't dominate output.
        let lines_truncated = std::sync::atomic::AtomicBool::new(false);
        let clip = |line: &str| {
            let (text, was) = truncate_line(line, GREP_MAX_LINE_LENGTH);
            if was {
                lines_truncated.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            text
        };
        for file in &files {
            if matches >= limit {
                break;
            }
            // Skip a binary file before the whole read. A wasm module or an
            // image can be many MB, and the read would only fail UTF-8
            // validation at its end.
            match self.env.read_file_head(file, BINARY_HEAD_BYTES).await {
                Ok(head) if head.contains(&0) => continue,
                Ok(_) => {}
                // Skip an unreadable file.
                Err(_) => continue,
            }
            let text = match self.env.read_text_file(file).await {
                Ok(t) => t,
                // Skip a file that is unreadable or not valid UTF-8.
                Err(_) => continue,
            };
            let rel = display_rel(&root, file);
            let lines: Vec<&str> = text.lines().collect();

            // Match line indices in this file, in ascending order, capped at the
            // remaining global match budget. `matches < limit` here (guarded
            // above), so `remaining >= 1`.
            let remaining = limit - matches;
            let mut matched: Vec<usize> = Vec::new();
            for (i, line) in lines.iter().enumerate() {
                if regex.is_match(line) {
                    if matched.len() == remaining {
                        break;
                    }
                    matched.push(i);
                }
            }
            if matched.is_empty() {
                continue;
            }

            // Merge each match's [i-context, i+context] line window into
            // contiguous, non-overlapping runs. Windows that touch or overlap
            // (gap <= 1) join into one run; a wider gap starts a new run, which
            // renders with a "--" separator. Built forward-only over ascending
            // match indices, so a run's end never precedes its start.
            let last = lines.len().saturating_sub(1);
            let mut runs: Vec<(usize, usize)> = Vec::new();
            for &m in &matched {
                let start = m.saturating_sub(context);
                let end = m.saturating_add(context).min(last);
                match runs.last_mut() {
                    Some((_, prev_end)) if start <= prev_end.saturating_add(1) => {
                        *prev_end = (*prev_end).max(end);
                    }
                    _ => runs.push((start, end)),
                }
            }

            // Emit each run in line order: a line renders as a match (":") if its
            // index is in `matched`, otherwise as surrounding context ("-").
            // Every line read goes through `lines.get`, so an out-of-range index
            // can only skip a line — it can never panic.
            for (run_idx, &(start, end)) in runs.iter().enumerate() {
                if run_idx > 0 {
                    out.push("--".to_string());
                }
                for j in start..=end {
                    let Some(content) = lines.get(j) else {
                        continue;
                    };
                    let line_no = j + 1;
                    if matched.binary_search(&j).is_ok() {
                        out.push(format!("{rel}:{line_no}:{}", clip(content)));
                    } else {
                        out.push(format!("{rel}-{line_no}-{}", clip(content)));
                    }
                }
            }

            matches += matched.len();
        }

        if matches == 0 {
            return Ok(AgentToolResult::text("No matches found."));
        }

        // Cap total output bytes (drop whole trailing lines past ~50KB).
        let truncation = truncate_head(&out.join("\n"), usize::MAX, DEFAULT_MAX_BYTES);
        let mut body = truncation.text;

        let mut notices: Vec<String> = Vec::new();
        if matches >= limit {
            notices.push(format!(
                "{limit} matches limit reached. Use limit={} for more, or refine pattern",
                limit * 2
            ));
        }
        if truncation.truncated {
            notices.push("50KB limit reached".to_string());
        }
        if lines_truncated.load(std::sync::atomic::Ordering::Relaxed) {
            notices.push(format!(
                "Some lines truncated to {GREP_MAX_LINE_LENGTH} chars. Use read for full lines"
            ));
        }
        if !notices.is_empty() {
            body.push_str(&format!("\n\n[{}]", notices.join(". ")));
        }
        Ok(AgentToolResult::text(body))
    }
}
