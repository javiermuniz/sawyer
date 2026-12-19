//! Multi-line input editor for the interactive TUI.
//!
//! A logical buffer of lines with a `(row, col)` cursor (`col` is a char index),
//! input history, emacs-style edits, a kill ring with yank and yank-pop, undo
//! and redo, and grapheme-aware cursor movement. The reducer logic is pure state
//! and unit-tested. The view in `view.rs` handles cursor placement and scroll by
//! calling [`Editor::visual_lines`] and [`Editor::cursor_visual`] for wrapping.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::kill_ring::KillRing;
use super::word_nav::{find_word_backward, find_word_forward};

/// Byte offset of char index `col` within `s` (clamped to the end).
fn byte_at(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map(|(i, _)| i).unwrap_or(s.len())
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// Char length of the first grapheme cluster in `s` (≥1 when non-empty).
fn first_grapheme_chars(s: &str) -> usize {
    s.graphemes(true)
        .next()
        .map(|g| g.chars().count())
        .unwrap_or(0)
}

/// Char length of the last grapheme cluster in `s` (≥1 when non-empty).
fn last_grapheme_chars(s: &str) -> usize {
    s.graphemes(true)
        .next_back()
        .map(|g| g.chars().count())
        .unwrap_or(0)
}

/// What the last edit was, for kill-ring accumulation, yank-pop gating, and
/// undo coalescing of consecutive inserts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LastAction {
    Kill,
    Yank,
    Insert,
    Other,
}

/// A restorable editor snapshot for undo/redo.
#[derive(Clone)]
struct Snapshot {
    lines: Vec<String>,
    row: usize,
    col: usize,
}

/// One on-screen segment of a (possibly wrapped) logical line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualLine {
    /// The segment text.
    pub text: String,
    /// Logical line this segment belongs to.
    pub row: usize,
    /// Char index in the logical line where this segment starts.
    pub start_col: usize,
}

/// Max undo snapshots retained (bounds memory on long sessions).
const MAX_UNDO: usize = 200;

/// Editor buffer + cursor + history + kill ring + undo stacks.
pub struct Editor {
    lines: Vec<String>,
    row: usize,
    col: usize,
    history: Vec<String>,
    /// Index into `history` while browsing; `None` when editing live text.
    hist: Option<usize>,
    /// Live draft saved when history browsing starts, restored on the way back.
    stash: Option<String>,
    kill_ring: KillRing,
    last_action: LastAction,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            lines: vec![String::new()],
            row: 0,
            col: 0,
            history: Vec::new(),
            hist: None,
            stash: None,
            kill_ring: KillRing::default(),
            last_action: LastAction::Other,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }
}

impl Editor {
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.col)
    }

    /// Whether the buffer is empty (no text on any line).
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(String::is_empty)
    }

    pub fn clear(&mut self) {
        self.lines = vec![String::new()];
        self.row = 0;
        self.col = 0;
        self.hist = None;
        self.stash = None;
        self.last_action = LastAction::Other;
        self.undo.clear();
        self.redo.clear();
    }

    /// Replace the whole buffer and place the cursor at the end. Does not push
    /// an undo snapshot (used for history browsing / programmatic resets).
    pub fn set_text(&mut self, text: &str) {
        self.lines = text.split('\n').map(str::to_string).collect();
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.row = self.lines.len() - 1;
        self.col = char_len(&self.lines[self.row]);
    }

    fn line(&self) -> &str {
        &self.lines[self.row]
    }

    /// Push the current state for undo, dropping any redo future.
    fn snapshot(&mut self) {
        self.undo.push(Snapshot {
            lines: self.lines.clone(),
            row: self.row,
            col: self.col,
        });
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn insert_char(&mut self, c: char) {
        // Coalesce a run of typed characters into a single undo group.
        if self.last_action != LastAction::Insert {
            self.snapshot();
        }
        let idx = byte_at(self.line(), self.col);
        self.lines[self.row].insert(idx, c);
        self.col += 1;
        self.last_action = LastAction::Insert;
    }

    /// Insert a (possibly multi-line) string atomically — embedded newlines split
    /// the current line but never submit. Control bytes other than `\n` are
    /// stripped and `\r\n` / `\r` normalized to `\n`. Used for bracketed paste.
    pub fn insert_str(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let cleaned: String = normalized
            .chars()
            .filter(|c| *c == '\n' || !c.is_control())
            .collect();
        if cleaned.is_empty() {
            return;
        }
        self.snapshot();
        self.last_action = LastAction::Other;

        let idx = byte_at(self.line(), self.col);
        let before = self.lines[self.row][..idx].to_string();
        let after = self.lines[self.row][idx..].to_string();
        let parts: Vec<&str> = cleaned.split('\n').collect();

        if parts.len() == 1 {
            let mut merged = before;
            merged.push_str(parts[0]);
            self.col = char_len(&merged);
            merged.push_str(&after);
            self.lines[self.row] = merged;
        } else {
            let mut first = before;
            first.push_str(parts[0]);
            self.lines[self.row] = first;
            for (k, part) in parts[1..].iter().enumerate() {
                self.lines.insert(self.row + 1 + k, (*part).to_string());
            }
            let last_row = self.row + parts.len() - 1;
            self.col = char_len(&self.lines[last_row]);
            self.lines[last_row].push_str(&after);
            self.row = last_row;
        }
    }

    pub fn insert_newline(&mut self) {
        self.snapshot();
        let idx = byte_at(self.line(), self.col);
        let tail = self.lines[self.row].split_off(idx);
        self.lines.insert(self.row + 1, tail);
        self.row += 1;
        self.col = 0;
        self.last_action = LastAction::Other;
    }

    pub fn backspace(&mut self) {
        self.snapshot();
        self.last_action = LastAction::Other;
        if self.col > 0 {
            let before = &self.lines[self.row][..byte_at(self.line(), self.col)];
            let g = last_grapheme_chars(before).max(1);
            let start = byte_at(self.line(), self.col - g);
            let end = byte_at(self.line(), self.col);
            self.lines[self.row].replace_range(start..end, "");
            self.col -= g;
        } else if self.row > 0 {
            let cur = self.lines.remove(self.row);
            self.row -= 1;
            self.col = char_len(&self.lines[self.row]);
            self.lines[self.row].push_str(&cur);
        } else {
            // Nothing to delete; drop the snapshot we just pushed.
            self.undo.pop();
        }
    }

    pub fn delete(&mut self) {
        self.last_action = LastAction::Other;
        let len = char_len(self.line());
        if self.col < len {
            self.snapshot();
            let after = &self.lines[self.row][byte_at(self.line(), self.col)..];
            let g = first_grapheme_chars(after).max(1);
            let start = byte_at(self.line(), self.col);
            let end = byte_at(self.line(), self.col + g);
            self.lines[self.row].replace_range(start..end, "");
        } else if self.row + 1 < self.lines.len() {
            self.snapshot();
            let next = self.lines.remove(self.row + 1);
            self.lines[self.row].push_str(&next);
        }
    }

    pub fn move_left(&mut self) {
        self.last_action = LastAction::Other;
        if self.col > 0 {
            let before = &self.lines[self.row][..byte_at(self.line(), self.col)];
            self.col -= last_grapheme_chars(before).max(1);
        } else if self.row > 0 {
            self.row -= 1;
            self.col = char_len(self.line());
        }
    }

    pub fn move_right(&mut self) {
        self.last_action = LastAction::Other;
        if self.col < char_len(self.line()) {
            let after = &self.lines[self.row][byte_at(self.line(), self.col)..];
            self.col += first_grapheme_chars(after).max(1);
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = 0;
        }
    }

    /// Move the cursor one word left (Alt/Ctrl-Left, Alt-B).
    pub fn move_word_left(&mut self) {
        self.last_action = LastAction::Other;
        if self.col == 0 {
            if self.row > 0 {
                self.row -= 1;
                self.col = char_len(self.line());
            }
            return;
        }
        let chars: Vec<char> = self.line().chars().collect();
        self.col = find_word_backward(&chars, self.col);
    }

    /// Move the cursor one word right (Alt/Ctrl-Right, Alt-F).
    pub fn move_word_right(&mut self) {
        self.last_action = LastAction::Other;
        if self.col >= char_len(self.line()) {
            if self.row + 1 < self.lines.len() {
                self.row += 1;
                self.col = 0;
            }
            return;
        }
        let chars: Vec<char> = self.line().chars().collect();
        self.col = find_word_forward(&chars, self.col);
    }

    /// Move one displayed row, before the caller falls back to history.
    /// Columns are measured in terminal cells and land on grapheme boundaries.
    pub fn move_visual_up(&mut self, width: usize) -> bool {
        let (row, col) = self.cursor_visual(width);
        let Some(target) = row.checked_sub(1) else {
            return false;
        };
        self.move_to_visual_row(width, target, col);
        true
    }

    pub fn move_visual_down(&mut self, width: usize) -> bool {
        let (row, col) = self.cursor_visual(width);
        if row + 1 >= self.visual_lines(width).len() {
            return false;
        }
        self.move_to_visual_row(width, row + 1, col);
        true
    }

    fn move_to_visual_row(&mut self, width: usize, target: usize, column: usize) {
        self.last_action = LastAction::Other;
        let visual = self.visual_lines(width);
        let line = &visual[target];
        let continued = visual
            .get(target + 1)
            .is_some_and(|next| next.row == line.row);
        let line_chars = char_len(&line.text);
        let mut chars = 0;
        let mut cells = 0;
        for grapheme in line.text.graphemes(true) {
            let next_chars = chars + grapheme.chars().count();
            let next_cells = cells + grapheme.width();
            if next_cells > column || (continued && next_chars == line_chars) {
                break;
            }
            chars = next_chars;
            cells = next_cells;
        }
        self.row = line.row;
        self.col = line.start_col + chars;
    }

    pub fn home(&mut self) {
        self.last_action = LastAction::Other;
        self.col = 0;
    }

    pub fn end(&mut self) {
        self.last_action = LastAction::Other;
        self.col = char_len(self.line());
    }

    /// Ctrl-K: kill from the cursor to the end of the line (onto the kill ring).
    pub fn kill_to_end(&mut self) {
        let len = char_len(self.line());
        if self.col >= len {
            return;
        }
        self.snapshot();
        let start = byte_at(self.line(), self.col);
        let killed = self.lines[self.row][start..].to_string();
        self.kill_ring
            .push(&killed, false, self.last_action == LastAction::Kill);
        self.lines[self.row].truncate(start);
        self.last_action = LastAction::Kill;
    }

    /// Ctrl-U: kill from the start of the line to the cursor (onto the kill ring).
    pub fn kill_to_start(&mut self) {
        if self.col == 0 {
            return;
        }
        self.snapshot();
        let idx = byte_at(self.line(), self.col);
        let killed = self.lines[self.row][..idx].to_string();
        self.kill_ring
            .push(&killed, true, self.last_action == LastAction::Kill);
        self.lines[self.row].replace_range(0..idx, "");
        self.col = 0;
        self.last_action = LastAction::Kill;
    }

    /// Ctrl-W: kill the word before the cursor (onto the kill ring).
    pub fn kill_word(&mut self) {
        if self.col == 0 {
            // At line start: join with the previous line (no kill text).
            if self.row > 0 {
                self.snapshot();
                let cur = self.lines.remove(self.row);
                self.row -= 1;
                self.col = char_len(&self.lines[self.row]);
                self.lines[self.row].push_str(&cur);
                self.last_action = LastAction::Other;
            }
            return;
        }
        self.snapshot();
        let was_kill = self.last_action == LastAction::Kill;
        let chars: Vec<char> = self.line().chars().collect();
        let start = find_word_backward(&chars, self.col);
        let b0 = byte_at(self.line(), start);
        let b1 = byte_at(self.line(), self.col);
        let killed = self.lines[self.row][b0..b1].to_string();
        self.kill_ring.push(&killed, true, was_kill);
        self.lines[self.row].replace_range(b0..b1, "");
        self.col = start;
        self.last_action = LastAction::Kill;
    }

    /// Alt-D: delete the word after the cursor (onto the kill ring).
    pub fn delete_word_forward(&mut self) {
        let len = char_len(self.line());
        if self.col >= len {
            if self.row + 1 < self.lines.len() {
                self.snapshot();
                let next = self.lines.remove(self.row + 1);
                self.lines[self.row].push_str(&next);
                self.last_action = LastAction::Other;
            }
            return;
        }
        self.snapshot();
        let was_kill = self.last_action == LastAction::Kill;
        let chars: Vec<char> = self.line().chars().collect();
        let end = find_word_forward(&chars, self.col);
        let b0 = byte_at(self.line(), self.col);
        let b1 = byte_at(self.line(), end);
        let killed = self.lines[self.row][b0..b1].to_string();
        self.kill_ring.push(&killed, false, was_kill);
        self.lines[self.row].replace_range(b0..b1, "");
        self.last_action = LastAction::Kill;
    }

    /// Ctrl-Y: yank (insert) the most recent kill-ring entry at the cursor.
    pub fn yank(&mut self) {
        let Some(text) = self.kill_ring.peek().map(str::to_string) else {
            return;
        };
        self.snapshot();
        self.insert_yanked(&text);
        self.last_action = LastAction::Yank;
    }

    /// Alt-Y: yank-pop — replace the just-yanked text with the previous ring
    /// entry. Only valid immediately after a yank / yank-pop.
    pub fn yank_pop(&mut self) {
        if self.last_action != LastAction::Yank || !self.kill_ring.can_rotate() {
            return;
        }
        self.snapshot();
        if let Some(prev) = self.kill_ring.peek().map(str::to_string) {
            self.delete_yanked(&prev);
        }
        self.kill_ring.rotate();
        if let Some(text) = self.kill_ring.peek().map(str::to_string) {
            self.insert_yanked(&text);
        }
        self.last_action = LastAction::Yank;
    }

    /// Insert `text` (possibly multi-line) at the cursor, moving the cursor to
    /// its end. Shared by yank / yank-pop (no snapshot — the caller pushed one).
    fn insert_yanked(&mut self, text: &str) {
        let idx = byte_at(self.line(), self.col);
        let before = self.lines[self.row][..idx].to_string();
        let after = self.lines[self.row][idx..].to_string();
        let parts: Vec<&str> = text.split('\n').collect();
        if parts.len() == 1 {
            let mut merged = before;
            merged.push_str(parts[0]);
            self.col = char_len(&merged);
            merged.push_str(&after);
            self.lines[self.row] = merged;
        } else {
            let mut first = before;
            first.push_str(parts[0]);
            self.lines[self.row] = first;
            for (k, part) in parts[1..].iter().enumerate() {
                self.lines.insert(self.row + 1 + k, (*part).to_string());
            }
            let last_row = self.row + parts.len() - 1;
            self.col = char_len(&self.lines[last_row]);
            self.lines[last_row].push_str(&after);
            self.row = last_row;
        }
    }

    /// Delete `text` immediately before the cursor (inverse of [`insert_yanked`]).
    fn delete_yanked(&mut self, text: &str) {
        let parts: Vec<&str> = text.split('\n').collect();
        if parts.len() == 1 {
            let del = char_len(parts[0]);
            let start = self.col.saturating_sub(del);
            let b0 = byte_at(self.line(), start);
            let b1 = byte_at(self.line(), self.col);
            self.lines[self.row].replace_range(b0..b1, "");
            self.col = start;
        } else {
            let start_row = self.row.saturating_sub(parts.len() - 1);
            let start_line_len = char_len(&self.lines[start_row]);
            let start_col = start_line_len.saturating_sub(char_len(parts[0]));
            let after =
                self.lines[self.row][byte_at(&self.lines[self.row], self.col)..].to_string();
            let before =
                self.lines[start_row][..byte_at(&self.lines[start_row], start_col)].to_string();
            let merged = format!("{before}{after}");
            self.lines.splice(start_row..=self.row, [merged]);
            self.row = start_row;
            self.col = start_col;
        }
    }

    /// Undo the last edit group; returns true if anything was undone.
    pub fn undo(&mut self) -> bool {
        let Some(snap) = self.undo.pop() else {
            return false;
        };
        self.redo.push(Snapshot {
            lines: self.lines.clone(),
            row: self.row,
            col: self.col,
        });
        self.lines = snap.lines;
        self.row = snap.row.min(self.lines.len().saturating_sub(1));
        self.col = snap.col.min(char_len(&self.lines[self.row]));
        self.hist = None;
        self.last_action = LastAction::Other;
        true
    }

    /// Redo the last undone edit group; returns true if anything was redone.
    pub fn redo(&mut self) -> bool {
        let Some(snap) = self.redo.pop() else {
            return false;
        };
        self.undo.push(Snapshot {
            lines: self.lines.clone(),
            row: self.row,
            col: self.col,
        });
        self.lines = snap.lines;
        self.row = snap.row.min(self.lines.len().saturating_sub(1));
        self.col = snap.col.min(char_len(&self.lines[self.row]));
        self.last_action = LastAction::Other;
        true
    }

    // --- visual wrapping (display only) ---

    /// Wrap the buffer into on-screen segments for a transcript column `width`.
    /// Each logical line yields at least one segment; long lines break on word
    /// boundaries (hard-breaking words longer than `width`).
    pub fn visual_lines(&self, width: usize) -> Vec<VisualLine> {
        let width = width.max(1);
        let mut out = Vec::new();
        for (row, line) in self.lines.iter().enumerate() {
            for (start, end) in wrap_ranges(line, width) {
                let s = byte_at(line, start);
                let e = byte_at(line, end);
                out.push(VisualLine {
                    text: line[s..e].to_string(),
                    row,
                    start_col: start,
                });
            }
        }
        out
    }

    /// The cursor's position as `(visual_row, visual_col)` for `width`, matching
    /// [`Editor::visual_lines`]. `visual_col` is a display-column offset.
    pub fn cursor_visual(&self, width: usize) -> (usize, usize) {
        let width = width.max(1);
        let mut vrow = 0usize;
        for (row, line) in self.lines.iter().enumerate() {
            let ranges = wrap_ranges(line, width);
            if row == self.row {
                for (index, (start, end)) in ranges.iter().enumerate() {
                    let is_last = index + 1 == ranges.len();
                    if self.col >= *start && (self.col < *end || (is_last && self.col == *end)) {
                        let seg: String =
                            line.chars().skip(*start).take(self.col - *start).collect();
                        return (vrow, seg.width());
                    }
                    vrow += 1;
                }
                // Fallback (shouldn't happen): end of last segment.
                return (vrow.saturating_sub(1), 0);
            }
            vrow += ranges.len();
        }
        (vrow, 0)
    }

    // --- history ---

    /// Record a submitted entry for history (most recent last).
    pub fn push_history(&mut self, text: String) {
        if text.trim().is_empty() {
            return;
        }
        if self.history.last().map(String::as_str) != Some(text.as_str()) {
            self.history.push(text);
        }
        self.hist = None;
        self.stash = None;
    }

    /// Step to an older history entry; returns true if it changed the buffer.
    pub fn history_prev(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        let next = match self.hist {
            None => {
                self.stash = Some(self.text());
                self.history.len() - 1
            }
            Some(0) => return false,
            Some(i) => i - 1,
        };
        self.hist = Some(next);
        let entry = self.history[next].clone();
        self.set_text(&entry);
        true
    }

    /// Step to a newer history entry (or back to the live draft).
    pub fn history_next(&mut self) -> bool {
        match self.hist {
            None => false,
            Some(i) if i + 1 < self.history.len() => {
                self.hist = Some(i + 1);
                let entry = self.history[i + 1].clone();
                self.set_text(&entry);
                true
            }
            Some(_) => {
                let draft = self.stash.take().unwrap_or_default();
                self.hist = None;
                self.set_text(&draft);
                true
            }
        }
    }
}

/// Word-aware wrap of `line` into char-index ranges `[(start, end), …]` each
/// fitting in `width` display columns. Always returns ≥1 range (an empty line
/// yields `(0, 0)`).
fn wrap_ranges(line: &str, width: usize) -> Vec<(usize, usize)> {
    let width = width.max(1);
    // Keep terminal graphemes intact: summing scalar widths overcounts ZWJ
    // emoji and can split their components onto different display rows.
    let graphemes: Vec<&str> = line.graphemes(true).collect();
    let mut offsets = Vec::with_capacity(graphemes.len() + 1);
    offsets.push(0);
    for grapheme in &graphemes {
        offsets.push(offsets.last().copied().unwrap_or(0) + grapheme.chars().count());
    }
    let mut ranges = Vec::new();
    let mut start = 0usize;
    let mut last_break = None;
    let mut wcol = 0usize;
    let mut i = 0usize;
    while i < graphemes.len() {
        let cw = graphemes[i].width();
        if wcol + cw > width && i > start {
            let brk = last_break.filter(|b| *b > start).unwrap_or(i);
            ranges.push((offsets[start], offsets[brk]));
            start = brk;
            last_break = None;
            wcol = 0;
            i = start;
            continue;
        }
        if graphemes[i] == " " {
            last_break = Some(i + 1);
        }
        wcol += cw;
        i += 1;
    }
    ranges.push((offsets[start], offsets[i]));
    // A full final row needs a real insertion cell on the next row. Otherwise
    // the view has to clamp the cursor onto the last character of the draft.
    if wcol >= width {
        ranges.push((offsets[i], offsets[i]));
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_and_backspace() {
        let mut e = Editor::default();
        for c in "abc".chars() {
            e.insert_char(c);
        }
        assert_eq!(e.text(), "abc");
        assert_eq!(e.cursor(), (0, 3));
        e.backspace();
        assert_eq!(e.text(), "ab");
    }

    #[test]
    fn newline_splits_and_joins() {
        let mut e = Editor::default();
        e.set_text("ab");
        e.move_left(); // cursor before 'b'
        e.insert_newline();
        assert_eq!(e.text(), "a\nb");
        assert_eq!(e.cursor(), (1, 0));
        e.backspace(); // join back
        assert_eq!(e.text(), "ab");
        assert_eq!(e.cursor(), (0, 1));
    }

    #[test]
    fn up_down_edges_report_false() {
        let mut e = Editor::default();
        e.set_text("one\ntwo");
        assert!(e.move_visual_up(80)); // from row1 to row0
        assert!(!e.move_visual_up(80)); // already top
        assert!(e.move_visual_down(80));
        assert!(!e.move_visual_down(80)); // already bottom
    }

    #[test]
    fn kill_word_removes_previous_token() {
        let mut e = Editor::default();
        e.set_text("hello world");
        e.kill_word();
        assert_eq!(e.text(), "hello ");
    }

    #[test]
    fn history_browses_and_restores_draft() {
        let mut e = Editor::default();
        e.push_history("first".into());
        e.push_history("second".into());
        e.set_text("draft");
        assert!(e.history_prev());
        assert_eq!(e.text(), "second");
        assert!(e.history_prev());
        assert_eq!(e.text(), "first");
        assert!(!e.history_prev()); // oldest
        assert!(e.history_next());
        assert_eq!(e.text(), "second");
        assert!(e.history_next()); // back to draft
        assert_eq!(e.text(), "draft");
    }

    #[test]
    fn insert_str_multiline_does_not_submit() {
        let mut e = Editor::default();
        e.set_text("ab");
        e.move_left(); // before 'b'
        e.insert_str("X\nY\nZ");
        assert_eq!(e.text(), "aX\nY\nZb");
        // Cursor sits just after the pasted "Z", before "b".
        assert_eq!(e.cursor(), (2, 1));
    }

    #[test]
    fn insert_str_strips_control_but_keeps_newlines() {
        let mut e = Editor::default();
        e.insert_str("a\r\nb\tc\x07");
        assert_eq!(e.text(), "a\nbc");
    }

    #[test]
    fn kill_and_yank_round_trip() {
        let mut e = Editor::default();
        e.set_text("hello world");
        e.home(); // col 0
        e.kill_to_end(); // kill "hello world"
        assert_eq!(e.text(), "");
        e.yank();
        assert_eq!(e.text(), "hello world");
    }

    #[test]
    fn yank_pop_cycles_ring() {
        let mut e = Editor::default();
        // Kill two separate entries.
        e.set_text("aaa");
        e.home();
        e.kill_to_end(); // ring: ["aaa"]
        e.set_text("bbb");
        e.home();
        e.kill_to_end(); // ring: ["aaa","bbb"]
        e.clear();
        e.yank(); // inserts "bbb"
        assert_eq!(e.text(), "bbb");
        e.yank_pop(); // replaces with "aaa"
        assert_eq!(e.text(), "aaa");
    }

    #[test]
    fn undo_redo_typing() {
        let mut e = Editor::default();
        for c in "hi".chars() {
            e.insert_char(c);
        }
        // A separate edit group: a kill.
        e.home();
        e.kill_to_end();
        assert_eq!(e.text(), "");
        assert!(e.undo()); // undo the kill
        assert_eq!(e.text(), "hi");
        assert!(e.undo()); // undo the typing run
        assert_eq!(e.text(), "");
        assert!(e.redo());
        assert_eq!(e.text(), "hi");
    }

    #[test]
    fn word_navigation_moves_by_word() {
        let mut e = Editor::default();
        e.set_text("foo bar baz");
        e.home();
        e.move_word_right();
        assert_eq!(e.cursor(), (0, 3)); // end of "foo"
        e.move_word_right();
        assert_eq!(e.cursor(), (0, 7)); // end of "bar"
        e.move_word_left();
        assert_eq!(e.cursor(), (0, 4)); // start of "bar"
    }

    #[test]
    fn delete_word_forward_removes_next_word() {
        let mut e = Editor::default();
        e.set_text("foo bar");
        e.home();
        e.delete_word_forward();
        assert_eq!(e.text(), " bar");
    }

    #[test]
    fn grapheme_aware_movement_over_emoji() {
        let mut e = Editor::default();
        // Family emoji is one grapheme made of multiple scalars.
        e.set_text("a👨‍👩‍👧b");
        e.home();
        e.move_right(); // past 'a'
        assert_eq!(e.cursor().1, 1);
        e.move_right(); // past the whole family grapheme in one step
        let after = e.cursor().1;
        e.move_right(); // past 'b'
        assert_eq!(e.cursor().1, after + 1);
        // And back over the grapheme as a unit.
        e.move_left();
        e.move_left();
        assert_eq!(e.cursor().1, 1);
    }

    #[test]
    fn visual_lines_wrap_long_line_with_cursor() {
        let mut e = Editor::default();
        e.set_text("the quick brown fox");
        let vls = e.visual_lines(10);
        assert!(vls.len() >= 2, "long line must wrap");
        // Reconstruct: concatenating segment texts (sans wrap-inserted breaks)
        // yields the original words in order.
        let joined: String = vls.iter().map(|v| v.text.clone()).collect();
        assert!(joined.contains("quick"));
        // Cursor at end maps onto the last visual row.
        e.end();
        let (vrow, _vcol) = e.cursor_visual(10);
        assert_eq!(vrow, vls.len() - 1);
    }

    #[test]
    fn short_line_is_one_visual_line() {
        let e = {
            let mut e = Editor::default();
            e.set_text("short");
            e
        };
        let vls = e.visual_lines(80);
        assert_eq!(vls.len(), 1);
        assert_eq!(vls[0].text, "short");
    }

    #[test]
    fn wrapping_preserves_graphemes_and_text_at_narrow_widths() {
        for text in ["a👨‍👩‍👧b", "🇵🇷🇺🇸", "e\u{301}cole", "你好世界", "one two three"]
        {
            let mut e = Editor::default();
            e.set_text(text);
            let boundaries: Vec<usize> = std::iter::once(0)
                .chain(
                    text.grapheme_indices(true)
                        .map(|(byte, _)| text[..byte].chars().count()),
                )
                .chain(std::iter::once(text.chars().count()))
                .collect();
            for width in 1..=8 {
                let visual = e.visual_lines(width);
                assert_eq!(
                    visual.iter().map(|v| v.text.as_str()).collect::<String>(),
                    text
                );
                for row in &visual {
                    assert!(boundaries.contains(&row.start_col));
                    // A single wide grapheme cannot fit a one-cell terminal,
                    // but must remain intact for the renderer to clip safely.
                    assert!(row.text.width() <= width || row.text.graphemes(true).count() == 1);
                }
                let (row, col) = e.cursor_visual(width);
                assert_eq!(row, visual.len() - 1);
                assert!(col < width || visual[row].text.graphemes(true).count() == 1);
            }
        }
    }

    #[test]
    fn full_width_end_has_an_insertion_row_after_resize() {
        let mut e = Editor::default();
        e.set_text("abcd");
        assert_eq!(e.cursor_visual(4), (1, 0));
        assert_eq!(e.visual_lines(4).last().unwrap().text, "");
        assert_eq!(e.cursor_visual(5), (0, 4));
        assert_eq!(e.cursor_visual(2), (2, 0));
        e.move_left();
        assert_eq!(e.cursor_visual(4), (0, 3));
        e.end();
        assert_eq!(e.cursor_visual(4), (1, 0));
    }

    #[test]
    fn vertical_navigation_tracks_display_rows_and_grapheme_boundaries() {
        let mut e = Editor::default();
        e.set_text("ab👨‍👩‍👧cd");
        assert_eq!(e.cursor_visual(4), (1, 2));
        assert!(e.move_visual_up(4));
        assert_eq!(e.cursor(), (0, 2));
        assert_eq!(e.cursor_visual(4), (0, 2));
        assert!(!e.move_visual_up(4));
        assert!(e.move_visual_down(4));
        assert_eq!(e.cursor_visual(4), (1, 2));
        assert!(!e.move_visual_down(4));
        // Resizing recomputes the displayed rows before the next movement.
        assert!(e.move_visual_up(2));
        assert_eq!(e.cursor_visual(2), (2, 0));
    }
}
