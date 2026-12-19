//! `edit` applies exact-text (with fuzzy fallback) find-and-replace edits to a file.
//!
//! Each `oldText` must match a unique, non-overlapping region of the
//! BOM-stripped file. Edits match against the original content and apply in
//! reverse byte-offset order so unmatched bytes stay unchanged.
//!
//! Exact matching runs first. If it fails, a fuzzy pass normalizes line
//! endings, smart quotes, Unicode dashes, special spaces, and trailing
//! whitespace, then maps match boundaries back to original byte offsets.
//!
//! Runs with [`ToolExecutionMode::Sequential`] so same-file edits in one turn
//! cannot race or lose updates.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ExecutionEnv;
use crate::{AgentTool, AgentToolResult, ToolError, ToolExecutionMode, ToolProgressSender};
use sawyer_runtime_interfaces::AbortSignal;

use crate::resolve_existing_path;

pub struct EditTool {
    env: Arc<dyn ExecutionEnv>,
}

impl EditTool {
    pub fn new(env: Arc<dyn ExecutionEnv>) -> Self {
        Self { env }
    }
}

#[derive(Deserialize)]
struct EditOp {
    #[serde(rename = "oldText")]
    old_text: String,
    #[serde(rename = "newText")]
    new_text: String,
}

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    edits: Vec<EditOp>,
}

/// Normalize loose argument shapes into `{ path, edits: [{oldText, newText}] }`.
///
/// Parses `edits` when passed as a JSON string and folds legacy top-level
/// `oldText` and `newText` fields into the `edits` array.
fn prepare_edit_arguments(mut value: Value) -> Value {
    let Some(map) = value.as_object_mut() else {
        return value;
    };

    // Some models (e.g. Opus 4.6, GLM-5.1) send `edits` as a JSON string.
    if let Some(Value::String(s)) = map.get("edits") {
        if let Ok(parsed) = serde_json::from_str::<Value>(s) {
            if parsed.is_array() {
                map.insert("edits".to_string(), parsed);
            }
        }
    }

    // Legacy top-level oldText/newText: append as one more edit.
    let old = map
        .get("oldText")
        .and_then(Value::as_str)
        .map(str::to_string);
    let new = map
        .get("newText")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let (Some(old), Some(new)) = (old, new) {
        let mut edits = match map.get("edits") {
            Some(Value::Array(a)) => a.clone(),
            _ => Vec::new(),
        };
        edits.push(json!({ "oldText": old, "newText": new }));
        map.insert("edits".to_string(), Value::Array(edits));
        map.remove("oldText");
        map.remove("newText");
    }

    value
}

fn normalize_lf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// Strip a leading UTF-8 BOM, returning `(bom, rest)`.
fn strip_bom(content: &str) -> (&str, &str) {
    match content.strip_prefix('\u{FEFF}') {
        Some(rest) => ("\u{FEFF}", rest),
        None => ("", content),
    }
}

/// Detect the file's first line ending. Only the first newline decides.
fn detect_line_ending(content: &str) -> &'static str {
    let lf = content.find('\n');
    let crlf = content.find("\r\n");
    match (lf, crlf) {
        (None, _) => "\n",
        (Some(_), None) => "\n",
        (Some(lf_i), Some(crlf_i)) => {
            if crlf_i < lf_i {
                "\r\n"
            } else {
                "\n"
            }
        }
    }
}

fn restore_line_endings(text: &str, ending: &str) -> String {
    if ending == "\r\n" {
        text.replace('\n', "\r\n")
    } else {
        text.to_string()
    }
}

/// Map a single char to its fuzzy-normalized form (smart quotes/dashes/spaces).
fn map_fuzzy_char(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
        | '\u{2212}' => '-',
        '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
        other => other,
    }
}

#[derive(Debug)]
struct NormalizedText {
    text: String,
    start_offsets: Vec<usize>,
    end_offsets: Vec<usize>,
}

impl NormalizedText {
    fn new() -> Self {
        Self {
            text: String::new(),
            start_offsets: vec![0],
            end_offsets: vec![0],
        }
    }

    fn push(&mut self, c: char, original_start: usize, original_end: usize) {
        let normalized_start = self.text.len();
        self.start_offsets[normalized_start] = original_start;
        self.text.push(c);
        let normalized_end = self.text.len();
        self.start_offsets
            .resize(normalized_end + 1, original_start);
        self.end_offsets.resize(normalized_end + 1, original_start);
        self.end_offsets[normalized_end] = original_end;
    }

    fn original_range(&self, start: usize, len: usize) -> std::ops::Range<usize> {
        self.start_offsets[start]..self.end_offsets[start + len]
    }
}

/// Normalize text for fuzzy matching and retain original byte boundaries.
fn normalize_for_fuzzy_with_offsets(text: &str) -> NormalizedText {
    let mut normalized = NormalizedText::new();
    let mut line_start = 0;

    while line_start < text.len() {
        let remaining = &text[line_start..];
        let newline = remaining
            .char_indices()
            .find(|(_, c)| matches!(c, '\r' | '\n'));
        let (line_end, newline_end) = match newline {
            Some((relative, '\r')) if remaining[relative..].starts_with("\r\n") => {
                (line_start + relative, Some(line_start + relative + 2))
            }
            Some((relative, _)) => (line_start + relative, Some(line_start + relative + 1)),
            None => (text.len(), None),
        };
        let line = &text[line_start..line_end];
        let trimmed_len = line.trim_end().len();
        for (relative, c) in line[..trimmed_len].char_indices() {
            let original_start = line_start + relative;
            normalized.push(
                map_fuzzy_char(c),
                original_start,
                original_start + c.len_utf8(),
            );
        }
        let Some(newline_end) = newline_end else {
            break;
        };
        normalized.push('\n', line_end, newline_end);
        line_start = newline_end;
    }

    normalized
}

/// Normalize an edit value without retaining offsets.
fn normalize_for_fuzzy(text: &str) -> String {
    normalize_for_fuzzy_with_offsets(text).text
}

/// Find `old` in `content`, using exact matching before fuzzy matching.
/// Returned offsets always address the original `content` bytes.
fn fuzzy_find(content: &str, old: &str) -> Option<(usize, usize, bool)> {
    if let Some(index) = content.find(old) {
        return Some((index, old.len(), false));
    }

    let normalized_content = normalize_for_fuzzy_with_offsets(content);
    let normalized_old = normalize_for_fuzzy(old);
    if normalized_old.is_empty() {
        return None;
    }
    normalized_content.text.find(&normalized_old).map(|index| {
        let range = normalized_content.original_range(index, normalized_old.len());
        (range.start, range.len(), true)
    })
}

/// Count occurrences at all valid UTF-8 boundaries, including overlaps.
fn count_overlapping_occurrences(content: &str, old: &str) -> usize {
    if old.is_empty() {
        return 0;
    }
    content
        .char_indices()
        .filter(|(index, _)| content[*index..].starts_with(old))
        .count()
}

/// Count occurrences in fuzzy space.
fn count_fuzzy_occurrences(content: &str, old: &str) -> usize {
    let normalized_old = normalize_for_fuzzy(old);
    if normalized_old.is_empty() {
        return 0;
    }
    count_overlapping_occurrences(&normalize_for_fuzzy(content), &normalized_old)
}

fn empty_msg(path: &str, index: usize, total: usize) -> String {
    if total == 1 {
        format!("oldText must not be empty in {path}.")
    } else {
        format!("edits[{index}].oldText must not be empty in {path}.")
    }
}

fn not_found_msg(path: &str, index: usize, total: usize) -> String {
    if total == 1 {
        format!("Could not find the exact text in {path}. The old text must match exactly including all whitespace and newlines.")
    } else {
        format!("Could not find edits[{index}] in {path}. The oldText must match exactly including all whitespace and newlines.")
    }
}

fn duplicate_msg(path: &str, index: usize, total: usize, occurrences: usize) -> String {
    if total == 1 {
        format!("Found {occurrences} occurrences of the text in {path}. The text must be unique. Please provide more context to make it unique.")
    } else {
        format!("Found {occurrences} occurrences of edits[{index}] in {path}. Each oldText must be unique. Please provide more context to make it unique.")
    }
}

fn no_change_msg(path: &str, total: usize) -> String {
    if total == 1 {
        format!("No changes made to {path}. The replacement produced identical content. This might indicate an issue with special characters or the text not existing as expected.")
    } else {
        format!("No changes made to {path}. The replacements produced identical content.")
    }
}

/// Apply edits to original content and return the old and new values.
fn apply_edits(content: &str, edits: &[EditOp], path: &str) -> Result<(String, String), ToolError> {
    let total = edits.len();

    for (index, edit) in edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(ToolError::new(empty_msg(path, index, total)));
        }
    }

    let ending = detect_line_ending(content);
    // (edit_index, original_byte_index, original_byte_len, new_text)
    let mut matched: Vec<(usize, usize, usize, String)> = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        let Some((match_index, match_len, used_fuzzy)) = fuzzy_find(content, &edit.old_text) else {
            return Err(ToolError::new(not_found_msg(path, index, total)));
        };
        let occurrences = if used_fuzzy {
            count_fuzzy_occurrences(content, &edit.old_text)
        } else {
            count_overlapping_occurrences(content, &edit.old_text)
        };
        if occurrences > 1 {
            return Err(ToolError::new(duplicate_msg(
                path,
                index,
                total,
                occurrences,
            )));
        }
        let replacement = restore_line_endings(&normalize_lf(&edit.new_text), ending);
        matched.push((index, match_index, match_len, replacement));
    }

    // Reject overlapping edits.
    matched.sort_by_key(|m| m.1);
    for pair in matched.windows(2) {
        let (prev_i, prev_index, prev_len, _) = (pair[0].0, pair[0].1, pair[0].2, ());
        let (cur_i, cur_index) = (pair[1].0, pair[1].1);
        if prev_index + prev_len > cur_index {
            return Err(ToolError::new(format!(
                "edits[{prev_i}] and edits[{cur_i}] overlap in {path}. Merge them into one edit or target disjoint regions."
            )));
        }
    }

    let base = content.to_string();
    let mut new_content = base.clone();
    for (_, index, match_len, new) in matched.iter().rev() {
        new_content.replace_range(*index..*index + *match_len, new);
    }

    if base == new_content {
        return Err(ToolError::new(no_change_msg(path, total)));
    }

    Ok((base, new_content))
}

/// Build a compact line-numbered diff and return the first changed line
/// (1-based in the new file). Collapses matching prefix and suffix lines for
/// compact UI display in `details`.
fn compute_diff(old: &str, new: &str) -> (String, Option<usize>) {
    let old_lines: Vec<&str> = old.split('\n').collect();
    let new_lines: Vec<&str> = new.split('\n').collect();

    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let removed = &old_lines[prefix..old_lines.len() - suffix];
    let added = &new_lines[prefix..new_lines.len() - suffix];
    let first_changed = if removed.is_empty() && added.is_empty() {
        None
    } else {
        Some(prefix + 1)
    };

    const CONTEXT: usize = 3;
    let mut out: Vec<String> = Vec::new();
    let ctx_start = prefix.saturating_sub(CONTEXT);
    for (i, line) in new_lines[ctx_start..prefix].iter().enumerate() {
        out.push(format!("  {} {line}", ctx_start + i + 1));
    }
    for (i, line) in removed.iter().enumerate() {
        out.push(format!("- {} {line}", prefix + i + 1));
    }
    for (i, line) in added.iter().enumerate() {
        out.push(format!("+ {} {line}", prefix + i + 1));
    }
    let trail_start = new_lines.len() - suffix;
    let trail_end = (trail_start + CONTEXT).min(new_lines.len());
    for (i, line) in new_lines[trail_start..trail_end].iter().enumerate() {
        out.push(format!("  {} {line}", trail_start + i + 1));
    }

    (out.join("\n"), first_changed)
}

#[async_trait]
impl AgentTool for EditTool {
    fn name(&self) -> &str {
        "edit"
    }

    fn description(&self) -> &str {
        "Edit a single file using exact text replacement. Every edits[].oldText \
         must match a unique, non-overlapping region of the file. If two changes \
         affect the same block or nearby lines, merge them into one edit. Keep \
         oldText as small as possible while still unique."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to the file to edit (relative or absolute)" },
                "edits": {
                    "type": "array",
                    "description": "One or more exact-text replacements.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "oldText": { "type": "string", "description": "Exact text to replace; must be unique in the file." },
                            "newText": { "type": "string", "description": "Replacement text." }
                        },
                        "required": ["oldText", "newText"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["path", "edits"],
            "additionalProperties": false
        })
    }

    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }

    async fn execute(
        &self,
        _tool_call_id: &str,
        args: Value,
        _signal: Option<AbortSignal>,
        _on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let prepared = prepare_edit_arguments(args);
        let args: EditArgs = serde_json::from_value(prepared)
            .map_err(|e| ToolError::new(format!("invalid edit arguments: {e}")))?;
        if args.edits.is_empty() {
            return Err(ToolError::new(
                "Edit tool input is invalid. edits must contain at least one replacement.",
            ));
        }
        let abs = resolve_existing_path(self.env.as_ref(), &args.path).await;
        let raw = self
            .env
            .read_text_file(&abs)
            .await
            .map_err(|e| ToolError::new(format!("Could not edit file: {}. {e}.", args.path)))?;

        // Strip BOM before matching (the model won't include an invisible BOM in
        // oldText); restore it on write.
        let (bom, content) = strip_bom(&raw);
        let (base, new_content) = apply_edits(content, &args.edits, &args.path)?;

        let final_content = format!("{bom}{new_content}");
        self.env
            .write_file(&abs, final_content.as_bytes())
            .await
            .map_err(crate::EnvError::into_write_error)?;

        let (diff, first_changed) = compute_diff(&base, &new_content);
        let mut result = AgentToolResult::text(format!(
            "Successfully replaced {} block(s) in {}.",
            args.edits.len(),
            args.path
        ));
        result.details = json!({ "diff": diff, "firstChangedLine": first_changed });
        Ok(result)
    }
}
