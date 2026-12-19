//! Shared list-selection primitives for the four interactive "pickers" — the
//! command popup, the `@file` mention band, the modal model picker, and the
//! `--resume` session picker (M11's M1 unification). Before this, each rolled its
//! own ranker, selection cursor, and list render; they now share:
//!
//! - a [`MatchMode`] ranker ([`rank_indices`] / [`fuzzy_match`]) covering the
//!   three filter flavors the pickers need (prefix, substring, subsequence);
//! - a clamped [`Selection`] cursor (and, for the model picker, a bundled
//!   query+cursor [`ListSelect`]);
//! - a [`render_list`] helper that draws the reversed-highlight list all four
//!   hand-rolled, borderless (inline band) or bordered (modal), plus a
//!   [`render_list_styled`] variant that takes an explicit [`HighlightStyle`]
//!   (the resume picker's cyan `› ` selected row);
//! - a [`highlight_spans`] helper that bolds the matched characters of a row;
//! - a [`split_with_preview`] layout splitter for the modal pickers' preview pane.
//!
//! The module is **theme-agnostic**: every render fn takes explicit
//! [`ratatui::style::Style`] args, so both `picker.rs` (raw [`Color`]s) and the
//! `interactive/` TUI (theme tokens) drive it without either importing the
//! other's palette.
//!
//! [`Color`]: ratatui::style::Color
//!
//! Like `theme.rs`, this is a shared widget surface: it exposes the full
//! selection API (e.g. [`Selection::index`]) even where a given picker doesn't
//! yet wire every accessor, so the `dead_code` lint is relaxed module-wide.
#![allow(dead_code)]

use std::borrow::Cow;

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, Clear, List, ListItem, ListState};
use ratatui::Frame;

// === Ranking ===

/// How [`rank_indices`] filters candidate rows against the query.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MatchMode {
    /// Case-insensitive `starts_with`; matches keep **input order** (the command
    /// popup, whose builtins-then-skills ordering must be preserved).
    #[default]
    Prefix,
    /// Case-insensitive `contains`; matches keep **input order** (the model
    /// picker, whose rows follow the models-list order).
    Substring,
    /// In-order fuzzy subsequence. Matches are reordered best-first
    /// (used by the `@file` mention band).
    Subsequence,
}

/// Result of a match: a `score` (lower = better) and the char indices of `text`
/// that the query matched (for [`highlight_spans`]).
#[derive(Clone, Debug)]
pub struct Hit {
    pub score: f64,
    pub positions: Vec<usize>,
}

/// In-order subsequence fuzzy match of `query` against `text`.
///
/// Scoring favors consecutive runs and word-boundary hits (lower score is
/// better) and records matched character indices. Returns `None` when `query`
/// is not a subsequence of `text`.
pub fn fuzzy_match(query: &str, text: &str) -> Option<Hit> {
    let query_lower = query.to_lowercase();
    let text_lower = text.to_lowercase();
    let q: Vec<char> = query_lower.chars().collect();
    let t: Vec<char> = text_lower.chars().collect();

    if q.is_empty() {
        return Some(Hit {
            score: 0.0,
            positions: Vec::new(),
        });
    }
    if q.len() > t.len() {
        return None;
    }

    let mut query_index = 0usize;
    let mut score = 0.0f64;
    let mut last_match: i64 = -1;
    let mut consecutive = 0i64;
    let mut positions: Vec<usize> = Vec::with_capacity(q.len());

    for (i, &tc) in t.iter().enumerate() {
        if query_index >= q.len() {
            break;
        }
        if tc == q[query_index] {
            let is_boundary =
                i == 0 || matches!(t[i - 1], ' ' | '\t' | '-' | '_' | '.' | '/' | ':');
            if last_match == i as i64 - 1 {
                consecutive += 1;
                score -= (consecutive * 5) as f64;
            } else {
                consecutive = 0;
                if last_match >= 0 {
                    score += ((i as i64 - last_match - 1) * 2) as f64;
                }
            }
            if is_boundary {
                score -= 10.0;
            }
            score += i as f64 * 0.1;
            last_match = i as i64;
            positions.push(i);
            query_index += 1;
        }
    }

    if query_index < q.len() {
        return None;
    }
    if query_lower == text_lower {
        score -= 100.0;
    }
    Some(Hit { score, positions })
}

/// Char offset (not byte offset) of `needle`'s first occurrence in `hay`.
fn substring_char_offset(hay: &str, needle: &str) -> Option<usize> {
    let byte_pos = hay.find(needle)?;
    Some(hay[..byte_pos].chars().count())
}

/// Rank `items` against `query` under `mode`, returning `(index_into_items, hit)`
/// pairs (at most `limit`). `project` maps an item to the string it matches on.
///
/// - An **empty query** yields the first `limit` items in input order, each with
///   an empty [`Hit`] (score `0.0`, no positions).
/// - [`MatchMode::Prefix`]/[`MatchMode::Substring`] filter and **keep input
///   order**; positions are the contiguous run at the match offset.
/// - [`MatchMode::Subsequence`] filters via [`fuzzy_match`] then stable-sorts by
///   score ascending (best first).
pub fn rank_indices<T>(
    items: &[T],
    query: &str,
    mode: MatchMode,
    project: impl Fn(&T) -> Cow<'_, str>,
    limit: usize,
) -> Vec<(usize, Hit)> {
    if query.is_empty() {
        return items
            .iter()
            .take(limit)
            .enumerate()
            .map(|(i, _)| {
                (
                    i,
                    Hit {
                        score: 0.0,
                        positions: Vec::new(),
                    },
                )
            })
            .collect();
    }
    match mode {
        MatchMode::Prefix | MatchMode::Substring => {
            let needle = query.to_lowercase();
            let needle_len = needle.chars().count();
            items
                .iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    let hay = project(item).to_lowercase();
                    let offset = match mode {
                        MatchMode::Prefix => hay.starts_with(&needle).then_some(0usize),
                        _ => substring_char_offset(&hay, &needle),
                    }?;
                    let positions = (offset..offset + needle_len).collect();
                    Some((
                        i,
                        Hit {
                            score: 0.0,
                            positions,
                        },
                    ))
                })
                .take(limit)
                .collect()
        }
        MatchMode::Subsequence => {
            let mut scored: Vec<(usize, Hit)> = items
                .iter()
                .enumerate()
                .filter_map(|(i, item)| fuzzy_match(query, &project(item)).map(|h| (i, h)))
                .collect();
            // Stable sort: equal scores keep input order.
            scored.sort_by(|a, b| {
                a.1.score
                    .partial_cmp(&b.1.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            scored.truncate(limit);
            scored
        }
    }
}

// === Selection cursor ===

/// A saturating, clamp-on-read selection index over a list of `len` items. Shared
/// by all four pickers so up/down and clamping behave identically.
#[derive(Clone, Copy, Debug, Default)]
pub struct Selection {
    index: usize,
}

impl Selection {
    /// The raw stored index (may exceed the current list length until [`clamped`]
    /// or [`down`] pulls it back — callers read through [`clamped`]).
    ///
    /// [`clamped`]: Selection::clamped
    /// [`down`]: Selection::down
    pub fn index(&self) -> usize {
        self.index
    }

    /// Move up one (saturating at 0).
    pub fn up(&mut self) {
        self.index = self.index.saturating_sub(1);
    }

    /// Move down one, clamped to the last valid index of a `len`-item list.
    pub fn down(&mut self, len: usize) {
        self.index = (self.index + 1).min(len.saturating_sub(1));
    }

    /// Jump to a specific index.
    pub fn set(&mut self, i: usize) {
        self.index = i;
    }

    /// Return to the top.
    pub fn reset(&mut self) {
        self.index = 0;
    }

    /// The stored index clamped into `[0, len)` (or 0 when empty) — the value to
    /// pass to a `ListState` / to index the matched list.
    pub fn clamped(&self, len: usize) -> usize {
        self.index.min(len.saturating_sub(1))
    }
}

// === Bundled query + cursor (model picker) ===

/// A filter query bundled with a [`Selection`] and a [`MatchMode`] — the model
/// picker's whole overlay state. Items are **borrowed at call time**, never owned,
/// because the model list outlives the picker (Ctrl-P cycles it while closed) and
/// can be swapped mid-pick by a background `RefreshModels`. The command / `@file` /
/// resume pickers use a bare [`Selection`] instead, so their `j`/`k`/`q` keys are
/// never captured as query input.
#[derive(Default)]
pub struct ListSelect {
    pub query: String,
    cursor: Selection,
    mode: MatchMode,
}

impl ListSelect {
    /// A fresh, empty selector filtering under `mode`.
    pub fn new(mode: MatchMode) -> Self {
        Self {
            query: String::new(),
            cursor: Selection::default(),
            mode,
        }
    }

    /// The `items` matching the current query (best-first for
    /// [`MatchMode::Subsequence`], else input order), paired with their [`Hit`].
    pub fn matches<'a, T>(
        &self,
        items: &'a [T],
        project: impl Fn(&T) -> Cow<'_, str>,
        limit: usize,
    ) -> Vec<(&'a T, Hit)> {
        rank_indices(items, &self.query, self.mode, project, limit)
            .into_iter()
            .map(|(i, hit)| (&items[i], hit))
            .collect()
    }

    /// The selected index clamped into an `n`-length match list.
    pub fn selected_index(&self, n: usize) -> usize {
        self.cursor.clamped(n)
    }

    /// Move the highlight up one.
    pub fn up(&mut self) {
        self.cursor.up();
    }

    /// Move the highlight down one within an `n`-length match list.
    pub fn down(&mut self, n: usize) {
        self.cursor.down(n);
    }

    /// Append `c` to the query and reset the highlight to the top (the match set
    /// changed).
    pub fn type_char(&mut self, c: char) {
        self.query.push(c);
        self.cursor.reset();
    }

    /// Drop the last query char and reset the highlight.
    pub fn backspace(&mut self) {
        self.query.pop();
        self.cursor.reset();
    }

    /// Pin the highlight to a specific match index (e.g. after a refresh).
    pub fn set_index(&mut self, i: usize) {
        self.cursor.set(i);
    }

    /// Clear the query and reset the highlight.
    pub fn clear_query(&mut self) {
        self.query.clear();
        self.cursor.reset();
    }
}

// === Render + layout helpers ===

/// The selected-row treatment for [`render_list_styled`]: `style` is applied to
/// the highlighted row, and `symbol` is ratatui's `highlight_symbol` gutter
/// (blank-padded on unselected rows so their text stays aligned). Both fields
/// are public so a caller builds a literal directly — no constructor, keeping the
/// surface minimal.
#[derive(Clone, Debug)]
pub struct HighlightStyle {
    pub style: Style,
    pub symbol: Option<&'static str>,
}

/// Draw `items` into `area` with `selected` marked using an explicit
/// [`HighlightStyle`]. Clears `area` first (overlays paint over whatever is
/// beneath). `block = None` renders a borderless band; `Some(block)` renders a
/// bordered box. [`render_list`] delegates here with the default reversed
/// highlight; the resume picker passes its cyan `› ` treatment.
pub fn render_list_styled(
    frame: &mut Frame,
    area: Rect,
    items: Vec<ListItem<'static>>,
    selected: usize,
    block: Option<Block<'static>>,
    highlight: HighlightStyle,
) {
    let mut list = List::new(items).highlight_style(highlight.style);
    if let Some(sym) = highlight.symbol {
        list = list.highlight_symbol(sym);
    }
    if let Some(block) = block {
        list = list.block(block);
    }
    let mut state = ListState::default();
    state.select(Some(selected));
    frame.render_widget(Clear, area);
    frame.render_stateful_widget(list, area, &mut state);
}

/// Draw `items` as a reversed-highlight list into `area` with `selected` marked.
/// Clears `area` first (overlays paint over whatever is beneath). `block = None`
/// renders a borderless band (the inline `/`/`@` popups); `Some(block)` renders a
/// bordered box (the modal pickers). This is the exact list-render the command
/// popup, `@file` band, and model picker share; it delegates to
/// [`render_list_styled`] with the reversed-no-symbol default.
pub fn render_list(
    frame: &mut Frame,
    area: Rect,
    items: Vec<ListItem<'static>>,
    selected: usize,
    block: Option<Block<'static>>,
) {
    render_list_styled(
        frame,
        area,
        items,
        selected,
        block,
        HighlightStyle {
            style: Style::default().add_modifier(Modifier::REVERSED),
            symbol: None,
        },
    );
}

/// Style the characters of `text` at `positions` with `hit` and the rest with
/// `base`, coalescing adjacent same-style runs into single spans. Empty
/// `positions` yields exactly one `base`-styled span — byte-identical to a plain
/// (un-highlighted) row.
pub fn highlight_spans(
    text: &str,
    positions: &[usize],
    base: Style,
    hit: Style,
) -> Vec<Span<'static>> {
    if positions.is_empty() {
        return vec![Span::styled(text.to_string(), base)];
    }
    let matched: std::collections::HashSet<usize> = positions.iter().copied().collect();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_hit: Option<bool> = None;
    for (i, ch) in text.chars().enumerate() {
        let is_hit = matched.contains(&i);
        if run_hit != Some(is_hit) {
            if let Some(was_hit) = run_hit {
                let style = if was_hit { hit } else { base };
                spans.push(Span::styled(std::mem::take(&mut run), style));
            }
            run_hit = Some(is_hit);
        }
        run.push(ch);
    }
    if let Some(was_hit) = run_hit {
        let style = if was_hit { hit } else { base };
        spans.push(Span::styled(run, style));
    }
    spans
}

/// Split `area` into a list pane and an optional preview pane for the modal
/// pickers. Below `min_total` columns the preview is dropped and the list takes
/// the whole area (so narrow host panes render as before M1). Otherwise the
/// preview takes `preview_cols` columns (clamped to at most half the width) on the
/// right and the list takes the remainder on the left.
pub fn split_with_preview(area: Rect, min_total: u16, preview_cols: u16) -> (Rect, Option<Rect>) {
    if area.width < min_total {
        return (area, None);
    }
    let preview_w = preview_cols.min(area.width / 2);
    let list_w = area.width - preview_w;
    let list = Rect {
        width: list_w,
        ..area
    };
    let preview = Rect {
        x: area.x + list_w,
        width: preview_w,
        ..area
    };
    (list, Some(preview))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rank_indices_prefix_filters_and_keeps_input_order() {
        let items = ["/model", "/thinking", "/clear"];
        let hits = rank_indices(&items, "/c", MatchMode::Prefix, |i: &&str| (*i).into(), 10);
        let picked: Vec<usize> = hits.iter().map(|(i, _)| *i).collect();
        assert_eq!(picked, vec![2], "only /clear starts with /c");

        // Two `/c*` items keep input order (no reordering under Prefix).
        let items2 = ["/copy", "/clear", "/compact"];
        let hits2 = rank_indices(&items2, "/c", MatchMode::Prefix, |i: &&str| (*i).into(), 10);
        let picked2: Vec<usize> = hits2.iter().map(|(i, _)| *i).collect();
        assert_eq!(picked2, vec![0, 1, 2]);
    }

    #[test]
    fn rank_indices_substring_keeps_order() {
        let items = ["claude-opus/local", "gpt/openai"];
        let only = rank_indices(
            &items,
            "local",
            MatchMode::Substring,
            |i: &&str| (*i).into(),
            10,
        );
        assert_eq!(only.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![0]);

        // `o` appears in both; input order is preserved (not reordered).
        let both = rank_indices(
            &items,
            "o",
            MatchMode::Substring,
            |i: &&str| (*i).into(),
            10,
        );
        assert_eq!(both.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![0, 1]);
    }

    #[test]
    fn rank_indices_subsequence_reorders_best_first() {
        let items = ["docs/complex.md", "src/lexer.rs", "src/lib.rs"];
        let hits = rank_indices(
            &items,
            "lex",
            MatchMode::Subsequence,
            |i: &&str| (*i).into(),
            10,
        );
        // The consecutive/boundary match in lexer.rs outranks the scattered one in
        // complex.md, even though complex.md is earlier in input order.
        assert_eq!(items[hits[0].0], "src/lexer.rs");
        assert!(hits.iter().any(|(i, _)| items[*i] == "docs/complex.md"));
    }

    #[test]
    fn rank_indices_empty_query_first_n_in_order() {
        let items = ["a", "b", "c", "d"];
        let hits = rank_indices(
            &items,
            "",
            MatchMode::Subsequence,
            |i: &&str| (*i).into(),
            2,
        );
        assert_eq!(
            hits.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
            vec![0, 1],
            "identity order, capped at limit"
        );
        assert!(hits.iter().all(|(_, h)| h.positions.is_empty()));
    }

    #[test]
    fn fuzzy_match_records_positions() {
        let hit = fuzzy_match("lex", "lexer.rs").expect("matches");
        assert_eq!(hit.positions, vec![0, 1, 2]);
        assert!(fuzzy_match("abc", "axbxc").is_some());
        assert!(fuzzy_match("abc", "acb").is_none());
        // Consecutive/boundary run scores better (lower) than a scattered match.
        let consec = fuzzy_match("lex", "lexer.rs").unwrap().score;
        let scattered = fuzzy_match("lex", "alpha_extra.rs").unwrap().score;
        assert!(consec < scattered);
    }

    #[test]
    fn selection_up_down_clamp() {
        let mut sel = Selection::default();
        assert_eq!(sel.index(), 0);
        sel.up(); // saturate at 0
        assert_eq!(sel.index(), 0);
        sel.down(3);
        sel.down(3);
        sel.down(3); // clamp at len-1
        assert_eq!(sel.index(), 2);
        // Clamped read against a shrunk list pulls the index back in range.
        assert_eq!(sel.clamped(1), 0);
        assert_eq!(sel.clamped(0), 0, "empty list clamps to 0");
    }

    #[test]
    fn highlight_spans_styles_matched_chars() {
        let base = Style::default();
        let hit = Style::default().add_modifier(Modifier::BOLD);
        let spans = highlight_spans("abc", &[0, 2], base, hit);
        // Coalesced into a-hit / b-base / c-hit.
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].content.as_ref(), "a");
        assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(spans[1].content.as_ref(), "b");
        assert!(!spans[1].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(spans[2].content.as_ref(), "c");
        assert!(spans[2].style.add_modifier.contains(Modifier::BOLD));

        // Empty positions => a single base span (identical to a plain row).
        let plain = highlight_spans("abc", &[], base, hit);
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].content.as_ref(), "abc");
        assert!(!plain[0].style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn split_with_preview_collapses_below_min() {
        let narrow = Rect {
            x: 0,
            y: 0,
            width: 50,
            height: 10,
        };
        let (whole, preview) = split_with_preview(narrow, 60, 34);
        assert_eq!(whole, narrow);
        assert!(preview.is_none(), "below min_total => list only");

        let wide = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 10,
        };
        let (list, preview) = split_with_preview(wide, 60, 34);
        let preview = preview.expect("wide enough for a preview");
        assert_eq!(preview.width, 34);
        assert!(preview.width <= wide.width / 2);
        assert_eq!(list.width + preview.width, wide.width);
        assert_eq!(preview.x, list.x + list.width);
    }

    /// Two-row `ListItem` list for the render tests.
    fn sample_items() -> Vec<ListItem<'static>> {
        vec![ListItem::new("alpha"), ListItem::new("beta")]
    }

    #[test]
    fn render_list_default_is_reversed() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let mut terminal = Terminal::new(TestBackend::new(20, 4)).unwrap();
        terminal
            .draw(|frame| render_list(frame, frame.area(), sample_items(), 0, None))
            .unwrap();
        let buf = terminal.backend().buffer().clone();

        // A cell in the selected row (row 0) carries REVERSED.
        assert!(
            (0..buf.area.width).any(|x| buf[(x, 0)].modifier.contains(Modifier::REVERSED)),
            "selected row is reversed by default"
        );
        // No highlight symbol glyph anywhere.
        let mut text = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                text.push_str(buf[(x, y)].symbol());
            }
        }
        assert!(
            !text.contains('›'),
            "default render has no highlight symbol"
        );
    }

    #[test]
    fn render_list_styled_applies_cyan_and_symbol() {
        use ratatui::backend::TestBackend;
        use ratatui::style::Color;
        use ratatui::Terminal;

        let highlight = HighlightStyle {
            style: Style::default().fg(Color::Black).bg(Color::Cyan),
            symbol: Some("› "),
        };
        let mut terminal = Terminal::new(TestBackend::new(20, 4)).unwrap();
        terminal
            .draw(|frame| {
                render_list_styled(
                    frame,
                    frame.area(),
                    sample_items(),
                    0,
                    None,
                    highlight.clone(),
                )
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();

        // A selected-row cell has the cyan background.
        assert!(
            (0..buf.area.width).any(|x| buf[(x, 0)].bg == Color::Cyan),
            "selected row is painted cyan"
        );
        // The highlight symbol glyph renders in the buffer.
        let mut text = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                text.push_str(buf[(x, y)].symbol());
            }
        }
        assert!(text.contains('›'), "highlight symbol renders");
    }
}
