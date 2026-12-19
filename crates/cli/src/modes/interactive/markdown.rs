//! Markdown → ratatui rendering for the interactive transcript.
//!
//! Parses with `pulldown-cmark` and emits owned [`Line<'static>`]s styled with
//! the TUI dark theme. Fenced code blocks use `syntect` (pure-Rust `fancy-regex`
//! backend), with syntax and theme sets loaded once into a [`OnceLock`].
//! Pure functions, unit-tested below.

use std::str::FromStr;
use std::sync::OnceLock;

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::{
    Color as SynColor, FontStyle, ScopeSelectors, Style as SynStyle, StyleModifier, Theme,
    ThemeItem, ThemeSettings,
};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;
use unicode_width::UnicodeWidthStr;

use super::theme;

/// `(syntaxes, dark_theme, light_theme)` for code highlighting, loaded once.
static ASSETS: OnceLock<(SyntaxSet, Theme, Theme)> = OnceLock::new();

#[cfg(test)]
thread_local! {
    /// Count of `assets()` calls on this thread, so a test can show that a
    /// render did not ask for them.
    pub(super) static ASSET_REQUESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn assets() -> &'static (SyntaxSet, Theme, Theme) {
    #[cfg(test)]
    ASSET_REQUESTS.with(|n| n.set(n.get() + 1));
    ASSETS.get_or_init(|| {
        (
            SyntaxSet::load_defaults_newlines(),
            build_code_theme("sawyer-dark", theme::DARK_PALETTE.syntax),
            build_code_theme("sawyer-light", theme::LIGHT_PALETTE.syntax),
        )
    })
}

fn active_code_assets() -> (&'static SyntaxSet, &'static Theme) {
    let (syntaxes, dark, light) = assets();
    let theme = match theme::current() {
        theme::ThemeKind::Light => light,
        theme::ThemeKind::Dark | theme::ThemeKind::Ansi => dark,
    };
    (syntaxes, theme)
}

/// Build a `syntect` theme from a `SyntaxPalette`.
fn build_code_theme(name: &str, palette: theme::SyntaxPalette) -> Theme {
    fn col(rgb: (u8, u8, u8)) -> SynColor {
        SynColor {
            r: rgb.0,
            g: rgb.1,
            b: rgb.2,
            a: 0xff,
        }
    }
    fn item(scope: &str, rgb: (u8, u8, u8)) -> ThemeItem {
        ThemeItem {
            scope: ScopeSelectors::from_str(scope).unwrap_or_default(),
            style: StyleModifier {
                foreground: Some(col(rgb)),
                background: None,
                font_style: None,
            },
        }
    }
    Theme {
        name: Some(name.to_string()),
        author: None,
        settings: ThemeSettings {
            foreground: Some(col(palette.default)),
            ..ThemeSettings::default()
        },
        scopes: vec![
            item("comment", palette.comment),
            item(
                "keyword, storage, storage.type, storage.modifier",
                palette.keyword,
            ),
            item(
                "entity.name.function, support.function, meta.function-call",
                palette.function,
            ),
            item(
                "variable, variable.other, meta.definition.variable",
                palette.variable,
            ),
            item("string, string.quoted, constant.character", palette.string),
            item(
                "constant.numeric, constant.language, constant.other",
                palette.number,
            ),
            item(
                "entity.name.type, entity.name.class, support.type, support.class",
                palette.type_name,
            ),
            item("keyword.operator", palette.operator),
            item("punctuation", palette.punctuation),
        ],
    }
}

/// Syntax-highlight `code` using the syntax detected from `path` (if any).
/// Returns one [`Line<'static>`] per source line without adding gutters.
pub(super) fn highlight_code_for_path(path: Option<&str>, code: &str) -> Vec<Line<'static>> {
    let ext = path
        .and_then(|p| std::path::Path::new(p).extension())
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty());
    let highlighted = ext.and_then(|ext| {
        let (syntaxes, theme_set) = active_code_assets();
        let syntax = syntaxes.find_syntax_by_extension(ext)?;
        Some((syntaxes, theme_set, syntax))
    });
    let Some((syntaxes, theme_set, syntax)) = highlighted else {
        return code
            .lines()
            .map(|line| {
                Line::from(Span::styled(
                    line.to_string(),
                    Style::default().fg(theme::MD_CODE_BLOCK),
                ))
            })
            .collect();
    };
    let mut hl = HighlightLines::new(syntax, theme_set);
    let mut out = Vec::new();
    for line in LinesWithEndings::from(code) {
        let mut spans = Vec::new();
        match hl.highlight_line(line, syntaxes) {
            Ok(ranges) => {
                for (sty, piece) in ranges {
                    let text = piece.trim_end_matches(['\n', '\r']);
                    if text.is_empty() {
                        continue;
                    }
                    spans.push(Span::styled(text.to_string(), syn_style(sty)));
                }
            }
            Err(_) => spans.push(Span::styled(
                line.trim_end_matches(['\n', '\r']).to_string(),
                Style::default().fg(theme::MD_CODE_BLOCK),
            )),
        }
        out.push(Line::from(spans));
    }
    out
}

/// Inline style flags accumulated while walking events.
#[derive(Clone, Copy, Default)]
struct Inline {
    bold: bool,
    italic: bool,
    code: bool,
}

impl Inline {
    fn style(self) -> Style {
        let mut s = Style::default();
        if self.bold {
            s = s.add_modifier(Modifier::BOLD);
        }
        if self.italic {
            s = s.add_modifier(Modifier::ITALIC);
        }
        if self.code {
            s = s.fg(theme::MD_CODE);
        }
        s
    }
}

/// Find the latest byte offset in `buf` where one or more completed top-level
/// markdown blocks can commit to native scrollback without changing how later
/// deltas parse or render.
///
/// Always returns a valid UTF-8 newline boundary, or `None` when no completed
/// block is stable yet.
pub(super) fn find_stable_markdown_split(buf: &str, definitions: &str) -> Option<usize> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        None,
        Paragraph,
        Heading,
        FenceClosed,
        List,
        Quote,
        Table,
    }

    let mut fence: Option<(char, usize)> = None;
    let mut seen_content = false;
    let mut prev_kind = Kind::None;
    let mut pending_split: Option<usize> = None;
    let mut last_stable: Option<usize> = None;
    let mut offset = 0usize;

    for chunk in buf.split_inclusive('\n') {
        let end = offset + chunk.len();
        let ended_nl = chunk.ends_with('\n');
        let line = chunk.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();

        if let Some((ch, min_len)) = fence {
            if ended_nl && is_closing_fence(line, ch, min_len) {
                fence = None;
                prev_kind = Kind::FenceClosed;
                pending_split = Some(end);
            } else {
                pending_split = None;
            }
            offset = end;
            continue;
        }

        if trimmed.is_empty() {
            if ended_nl && seen_content {
                pending_split = Some(end);
            }
            offset = end;
            continue;
        }

        if let Some(split_pos) = pending_split.take() {
            let continues = match prev_kind {
                Kind::List => is_list_item(line) || is_indented_continuation(line),
                Kind::Quote => trimmed.starts_with('>'),
                Kind::None | Kind::Paragraph | Kind::Heading | Kind::FenceClosed | Kind::Table => {
                    false
                }
            };
            if !continues {
                last_stable = Some(split_pos);
            }
        }

        seen_content = true;
        if let Some((ch, len)) = opening_fence(line) {
            fence = Some((ch, len));
            prev_kind = Kind::Paragraph;
        } else if ended_nl && is_atx_heading(line) {
            prev_kind = Kind::Heading;
            pending_split = Some(end);
        } else if is_list_item(line) {
            prev_kind = Kind::List;
        } else if trimmed.starts_with('>') {
            prev_kind = Kind::Quote;
        } else if trimmed.contains('|') {
            prev_kind = Kind::Table;
        } else if prev_kind == Kind::List && is_indented_continuation(line) {
            prev_kind = Kind::List;
        } else {
            prev_kind = Kind::Paragraph;
        }

        offset = end;
    }

    let split = last_stable?;
    let prefix = &buf[..split];
    if prefix.trim().is_empty() || has_unresolved_ref_link(&with_definitions(prefix, definitions)) {
        return None;
    }
    Some(split)
}

fn opening_fence(line: &str) -> Option<(char, usize)> {
    let lead_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if lead_spaces > 3 {
        return None;
    }
    let rest = &line[lead_spaces..];
    let ch = rest.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = rest.chars().take_while(|&c| c == ch).count();
    if len < 3 {
        return None;
    }
    // Backtick fence info strings cannot contain backticks.
    if ch == '`' && rest[len..].contains('`') {
        return None;
    }
    Some((ch, len))
}

fn is_closing_fence(line: &str, ch: char, min_len: usize) -> bool {
    let lead_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if lead_spaces > 3 {
        return false;
    }
    let rest = &line[lead_spaces..];
    let len = rest.chars().take_while(|&c| c == ch).count();
    len >= min_len && rest[len..].trim().is_empty()
}

fn is_atx_heading(line: &str) -> bool {
    let lead_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if lead_spaces > 3 {
        return false;
    }
    let rest = &line[lead_spaces..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return false;
    }
    let after = &rest[hashes..];
    after.is_empty() || after.starts_with(' ') || after.starts_with('\t')
}

fn is_list_item(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
        return true;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && digits <= 9 {
        let rest = &trimmed[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return true;
        }
    }
    false
}

fn is_indented_continuation(line: &str) -> bool {
    line.starts_with("  ") || line.starts_with('\t')
}

fn options() -> Options {
    Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS
}

/// Prepend earlier definitions so the first definition wins, just as in a
/// single parse. Keep them separate from the raw reply used by /copy.
pub(super) fn with_definitions<'a>(src: &'a str, definitions: &str) -> std::borrow::Cow<'a, str> {
    if definitions.is_empty() || !src.contains('[') {
        src.into()
    } else {
        format!("{definitions}{src}").into()
    }
}

pub(super) fn remember_definitions(src: &str, definitions: &mut String) {
    if !src.contains("]:") {
        return;
    }
    let src = super::sanitize::for_display(src);
    let parser = Parser::new_ext(&src, options());
    for (_, def) in parser.reference_definitions().iter() {
        definitions.push_str(&src[def.span.clone()]);
        definitions.push_str("\n\n");
    }
}

/// Let the renderer's parser identify unresolved full, collapsed and shortcut
/// links, ignoring bracketed text in code and other non-link contexts.
fn has_unresolved_ref_link(prefix: &str) -> bool {
    if !prefix.contains('[') {
        return false;
    }
    let prefix = super::sanitize::for_display(prefix);
    let mut unresolved = false;
    let callback = |_: pulldown_cmark::BrokenLink<'_>| {
        unresolved = true;
        None
    };
    for _ in Parser::new_with_broken_link_callback(&prefix, options(), Some(callback)) {}
    unresolved
}

/// Render markdown `src` into styled lines, with syntect-highlighted code fences.
/// Use for finalized messages (rendered once and cached).
pub fn render(src: &str) -> Vec<Line<'static>> {
    render_with(src, true)
}

/// Like [`render`], but code fences are drawn plainly (no syntect). Used for the
/// live streaming turn so the expensive highlighter stays off the per-frame hot
/// path; the message is fully highlighted once it finalizes.
pub fn render_streaming(src: &str) -> Vec<Line<'static>> {
    render_with(src, false)
}

fn render_with(src: &str, highlight: bool) -> Vec<Line<'static>> {
    // Strip escape sequences / control bytes before parsing so they can't leak
    // through to the real terminal as a cursor move or mode change (see
    // `super::sanitize`). The model still gets the raw text via the agent path.
    let src = super::sanitize::for_display(src);
    let src = src.as_ref();
    let mut r = Renderer {
        highlight,
        ..Renderer::default()
    };
    for event in Parser::new_ext(src, options()) {
        r.event(event);
    }
    r.finish()
}

/// Accumulates GFM table structure between `Tag::Table` and `TagEnd::Table`.
/// Cells are collected as plain text (inline styling inside cells is dropped),
/// then laid out as a box-drawing grid by [`Renderer::emit_table`].
#[derive(Default)]
struct TableBuilder {
    aligns: Vec<Alignment>,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
    in_head: bool,
    cur_row: Vec<String>,
    cur_cell: String,
}

#[derive(Default)]
struct Renderer {
    out: Vec<Line<'static>>,
    cur: Vec<Span<'static>>,
    inline: Inline,
    /// `None` = unordered, `Some(n)` = next ordered marker.
    lists: Vec<Option<u64>>,
    /// Set right after a list item's marker is pushed, so the item's first
    /// paragraph (loose lists wrap item content in a paragraph) continues on the
    /// marker line instead of flushing the bare `1. ` / `• ` onto its own row.
    item_marker_pending: bool,
    quote: usize,
    heading: Option<HeadingLevel>,
    /// `Some(lang)` while inside a code block; collects its text.
    code_lang: Option<String>,
    /// True when the active code block is fenced rather than indented.
    code_fenced: bool,
    code_buf: String,
    /// Destination of the link currently open, appended dim on close.
    link: Option<String>,
    /// Whether to syntax-highlight code fences (off during live streaming).
    highlight: bool,
    /// Active GFM table being collected, if any.
    table: Option<TableBuilder>,
}

impl Renderer {
    /// Prefix (quote bars + list indent) for a freshly started line.
    fn line_prefix(&self) -> Vec<Span<'static>> {
        let mut spans = Vec::new();
        for _ in 0..self.quote {
            spans.push(Span::styled(
                "│ ".to_string(),
                Style::default().fg(theme::MD_QUOTE_BORDER),
            ));
        }
        // Two spaces per nesting level above the first.
        let indent = self.lists.len().saturating_sub(1) * 2;
        if indent > 0 {
            spans.push(Span::raw(" ".repeat(indent)));
        }
        spans
    }

    /// Move the current spans into a finished line (with prefix), even if empty.
    fn flush(&mut self) {
        let mut spans = self.line_prefix();
        spans.append(&mut self.cur);
        self.out.push(Line::from(spans));
    }

    /// End the current line only if it has content.
    fn flush_if_content(&mut self) {
        if !self.cur.is_empty() {
            self.flush();
        }
    }

    fn blank(&mut self) {
        // Avoid stacking blank lines.
        if self.out.last().is_some_and(|l| !l.spans.is_empty()) {
            self.out.push(Line::default());
        }
    }

    fn push_text(&mut self, text: &str) {
        if let Some(table) = self.table.as_mut() {
            table.cur_cell.push_str(text);
            return;
        }
        if self.code_lang.is_some() {
            self.code_buf.push_str(text);
            return;
        }
        let mut style = self.inline.style();
        if self.link.is_some() {
            style = style.fg(theme::MD_LINK).add_modifier(Modifier::UNDERLINED);
        }
        if let Some(level) = self.heading {
            let fg = match level {
                HeadingLevel::H1 | HeadingLevel::H2 => theme::MD_HEADING,
                _ => theme::MD_HEADING_SUB,
            };
            style = style.fg(fg).add_modifier(Modifier::BOLD);
            if matches!(level, HeadingLevel::H1) {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
        }
        // Plain body text uses `theme::TEXT`. Other spans set their own color.
        if style.fg.is_none() {
            style = style.fg(theme::TEXT);
        }
        self.cur.push(Span::styled(text.to_string(), style));
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                self.flush_if_content();
                self.heading = Some(level);
            }
            Event::End(TagEnd::Heading(_)) => {
                self.flush_if_content();
                self.heading = None;
                self.blank();
            }
            Event::Start(Tag::Paragraph) => {
                // A list item's first paragraph joins its marker line; every
                // other paragraph starts fresh.
                if !self.item_marker_pending {
                    self.flush_if_content();
                }
                self.item_marker_pending = false;
            }
            Event::End(TagEnd::Paragraph) => {
                self.flush_if_content();
                self.blank();
            }
            Event::Start(Tag::Strong) => self.inline.bold = true,
            Event::End(TagEnd::Strong) => self.inline.bold = false,
            Event::Start(Tag::Emphasis) => self.inline.italic = true,
            Event::End(TagEnd::Emphasis) => self.inline.italic = false,
            Event::Code(text) => {
                let prev = self.inline.code;
                self.inline.code = true;
                self.push_text(&text);
                self.inline.code = prev;
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                self.flush_if_content();
                let (lang, fenced) = match kind {
                    CodeBlockKind::Fenced(info) => (
                        info.split_whitespace().next().unwrap_or("").to_string(),
                        true,
                    ),
                    CodeBlockKind::Indented => (String::new(), false),
                };
                self.code_lang = Some(lang);
                self.code_fenced = fenced;
                self.code_buf.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                let lang = self.code_lang.take().unwrap_or_default();
                let fenced = self.code_fenced;
                self.code_fenced = false;
                let code = std::mem::take(&mut self.code_buf);
                self.emit_code_block(&lang, fenced, &code);
                self.blank();
            }
            Event::Start(Tag::List(start)) => self.lists.push(start),
            Event::End(TagEnd::List(_)) => {
                self.lists.pop();
                if self.lists.is_empty() {
                    self.blank();
                }
            }
            Event::Start(Tag::Item) => {
                self.flush_if_content();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = format!("{n}. ");
                        *n += 1;
                        m
                    }
                    _ => "• ".to_string(),
                };
                self.cur.push(Span::styled(
                    marker,
                    Style::default().fg(theme::MD_LIST_BULLET),
                ));
                self.item_marker_pending = true;
            }
            Event::End(TagEnd::Item) => self.flush_if_content(),
            Event::Start(Tag::BlockQuote(_)) => {
                self.flush_if_content();
                self.quote += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                self.flush_if_content();
                self.quote = self.quote.saturating_sub(1);
                if self.quote == 0 {
                    self.blank();
                }
            }
            Event::Start(Tag::Link { dest_url, .. }) => self.link = Some(dest_url.to_string()),
            Event::End(TagEnd::Link) => {
                if let Some(url) = self.link.take() {
                    self.cur.push(Span::styled(
                        format!(" ({url})"),
                        Style::default().fg(theme::MD_LINK_URL),
                    ));
                }
            }
            Event::Text(text) => self.push_text(&text),
            Event::SoftBreak => self.push_text(" "),
            Event::HardBreak => self.flush(),
            Event::Rule => {
                self.flush_if_content();
                self.out.push(Line::from(Span::styled(
                    "─".repeat(40),
                    Style::default().fg(theme::MD_HR),
                )));
                self.blank();
            }
            Event::TaskListMarker(checked) => {
                let (glyph, color) = if checked {
                    ("[x] ", theme::SUCCESS)
                } else {
                    ("[ ] ", theme::MUTED)
                };
                self.cur
                    .push(Span::styled(glyph.to_string(), Style::default().fg(color)));
            }
            Event::Start(Tag::Table(aligns)) => {
                self.flush_if_content();
                self.table = Some(TableBuilder {
                    aligns,
                    ..TableBuilder::default()
                });
            }
            Event::End(TagEnd::Table) => {
                if let Some(table) = self.table.take() {
                    self.emit_table(&table);
                    self.blank();
                }
            }
            Event::Start(Tag::TableHead) => {
                if let Some(t) = self.table.as_mut() {
                    t.in_head = true;
                    t.cur_row.clear();
                }
            }
            Event::End(TagEnd::TableHead) => {
                if let Some(t) = self.table.as_mut() {
                    t.header = std::mem::take(&mut t.cur_row);
                    t.in_head = false;
                }
            }
            Event::Start(Tag::TableRow) => {
                if let Some(t) = self.table.as_mut() {
                    t.cur_row.clear();
                }
            }
            Event::End(TagEnd::TableRow) => {
                if let Some(t) = self.table.as_mut() {
                    if !t.in_head {
                        let row = std::mem::take(&mut t.cur_row);
                        t.rows.push(row);
                    }
                }
            }
            Event::Start(Tag::TableCell) => {
                if let Some(t) = self.table.as_mut() {
                    t.cur_cell.clear();
                }
            }
            Event::End(TagEnd::TableCell) => {
                if let Some(t) = self.table.as_mut() {
                    let cell = std::mem::take(&mut t.cur_cell).trim().to_string();
                    t.cur_row.push(cell);
                }
            }
            _ => {}
        }
    }

    fn emit_code_block(&mut self, lang: &str, fenced: bool, code: &str) {
        let code_bg = theme::surface(theme::palette().code_block_bg);
        let apply_bg = |mut style: Style| -> Style {
            if let Some(bg) = code_bg {
                style = style.bg(bg);
            }
            style
        };
        let border = apply_bg(Style::default().fg(theme::MD_CODE_BLOCK_BORDER));
        let gutter = || Span::styled("│ ".to_string(), border);

        if fenced {
            let mut top = vec![Span::styled("╭─".to_string(), border)];
            if !lang.is_empty() {
                top.push(Span::styled(
                    format!(" {lang}"),
                    apply_bg(
                        Style::default()
                            .fg(theme::MD_CODE)
                            .add_modifier(Modifier::DIM),
                    ),
                ));
            }
            self.out.push(Line::from(top));
        }

        // Load syntax assets only when a block uses highlighting.
        let highlighted = (self.highlight && !lang.is_empty())
            .then(active_code_assets)
            .and_then(|(syntaxes, theme_set)| {
                let syntax = syntaxes.find_syntax_by_token(lang)?;
                Some((syntaxes, theme_set, syntax))
            });
        // Streaming output or an unrecognized language uses `MD_CODE_BLOCK`.
        if let Some((syntaxes, theme_set, syntax)) = highlighted {
            let mut hl = HighlightLines::new(syntax, theme_set);
            for line in LinesWithEndings::from(code) {
                let mut spans = vec![gutter()];
                match hl.highlight_line(line, syntaxes) {
                    Ok(ranges) => {
                        for (sty, piece) in ranges {
                            let text = piece.trim_end_matches('\n');
                            if text.is_empty() {
                                continue;
                            }
                            spans.push(Span::styled(text.to_string(), apply_bg(syn_style(sty))));
                        }
                    }
                    Err(_) => spans.push(Span::styled(
                        line.trim_end_matches('\n').to_string(),
                        apply_bg(Style::default().fg(theme::MD_CODE_BLOCK)),
                    )),
                }
                self.out.push(Line::from(spans));
            }
        } else {
            let plain = apply_bg(Style::default().fg(theme::MD_CODE_BLOCK));
            for line in code.lines() {
                self.out.push(Line::from(vec![
                    gutter(),
                    Span::styled(line.to_string(), plain),
                ]));
            }
        }

        if fenced {
            self.out
                .push(Line::from(Span::styled("╰─".to_string(), border)));
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        self.flush_if_content();
        // Trim a trailing blank line.
        while self.out.last().is_some_and(|l| l.spans.is_empty()) {
            self.out.pop();
        }
        self.out
    }

    /// Render a GFM table as a box-drawing grid without truncating cell text.
    ///
    /// Columns use their natural width when the table fits within
    /// [`TABLE_TARGET_WIDTH`]. Wider tables shrink wide columns proportionally
    /// and wrap cell text across multiple lines inside the row.
    fn emit_table(&mut self, table: &TableBuilder) {
        let ncols = table
            .header
            .len()
            .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
        if ncols == 0 {
            return;
        }
        fn cell(row: &[String], i: usize) -> &str {
            row.get(i).map(String::as_str).unwrap_or("")
        }

        let mut natural = vec![1usize; ncols];
        for (i, w) in natural.iter_mut().enumerate() {
            let mut max = cell(&table.header, i).width();
            for row in &table.rows {
                max = max.max(cell(row, i).width());
            }
            *w = max.max(1);
        }
        let widths = distribute_table_widths(&natural, TABLE_TARGET_WIDTH);

        let border = Style::default().fg(theme::MD_CODE_BLOCK_BORDER);
        let rule = |left: &str, mid: &str, right: &str| -> Line<'static> {
            let segs: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
            Span::styled(
                format!("{left}─{}─{right}", segs.join(&format!("─{mid}─"))),
                border,
            )
            .into()
        };

        let header_lines = self.table_row_lines(&table.header, &widths, &table.aligns, true);
        let data_rows: Vec<Vec<Line<'static>>> = table
            .rows
            .iter()
            .map(|row| self.table_row_lines(row, &widths, &table.aligns, false))
            .collect();
        let any_multiline = data_rows.iter().any(|lines| lines.len() > 1);

        self.out.push(rule("┌", "┬", "┐"));
        self.out.extend(header_lines);
        self.out.push(rule("├", "┼", "┤"));
        for (idx, lines) in data_rows.into_iter().enumerate() {
            if idx > 0 && any_multiline {
                self.out.push(rule("├", "┼", "┤"));
            }
            self.out.extend(lines);
        }
        self.out.push(rule("└", "┴", "┘"));
    }

    /// Build one or more bordered table lines for a row, wrapping wide cells
    /// across stacked lines without losing characters.
    fn table_row_lines(
        &self,
        cells: &[String],
        widths: &[usize],
        aligns: &[Alignment],
        header: bool,
    ) -> Vec<Line<'static>> {
        let border = Style::default().fg(theme::MD_CODE_BLOCK_BORDER);
        let cell_style = if header {
            Style::default()
                .fg(theme::MD_HEADING)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::TEXT)
        };
        let wrapped: Vec<Vec<String>> = widths
            .iter()
            .enumerate()
            .map(|(i, &w)| {
                let raw = cells.get(i).map(String::as_str).unwrap_or("");
                wrap_cell(raw, w)
            })
            .collect();
        let row_height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        let mut out = Vec::with_capacity(row_height);
        for line_idx in 0..row_height {
            let mut spans: Vec<Span<'static>> = vec![Span::styled("│ ".to_string(), border)];
            for (col_idx, &w) in widths.iter().enumerate() {
                let text = wrapped[col_idx]
                    .get(line_idx)
                    .map(String::as_str)
                    .unwrap_or("");
                let align = aligns.get(col_idx).copied().unwrap_or(Alignment::None);
                spans.push(Span::styled(pad_cell(text, w, align), cell_style));
                spans.push(Span::styled(
                    if col_idx + 1 == widths.len() {
                        " │".to_string()
                    } else {
                        " │ ".to_string()
                    },
                    border,
                ));
            }
            out.push(Line::from(spans));
        }
        out
    }
}

/// Target outer display width for box-drawing tables (fits inside an 80-col
/// terminal with transcript inset).
const TABLE_TARGET_WIDTH: usize = 76;

/// Minimum width for a shrunk column before wrapping, so narrow columns stay legible.
const TABLE_MIN_COL: usize = 8;

/// Distribute column widths to fit `target_width` when possible, shrinking only
/// the widest columns so short columns stay unwrapped.
fn distribute_table_widths(natural: &[usize], target_width: usize) -> Vec<usize> {
    let ncols = natural.len();
    let mut widths = natural.to_vec();
    let overhead = ncols * 3 + 1;
    let budget = target_width.saturating_sub(overhead);
    let mut total: usize = widths.iter().sum();
    if total <= budget {
        return widths;
    }
    while total > budget {
        let Some((idx, &max_w)) = widths.iter().enumerate().max_by_key(|&(_, w)| *w) else {
            break;
        };
        if max_w <= TABLE_MIN_COL {
            break;
        }
        widths[idx] -= 1;
        total -= 1;
    }
    widths
}

/// Wrap `text` into lines of at most `width` display columns without dropping
/// characters. Prefers word boundaries and hard-wraps single over-wide tokens.
fn wrap_cell(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    for raw_line in text.split('\n') {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for word in trimmed.split_whitespace() {
            let word_w = word.width();
            if cur_w == 0 {
                if word_w <= width {
                    cur.push_str(word);
                    cur_w = word_w;
                } else {
                    push_broken_word(word, width, &mut lines, &mut cur, &mut cur_w);
                }
            } else if cur_w + 1 + word_w <= width {
                cur.push(' ');
                cur.push_str(word);
                cur_w += 1 + word_w;
            } else {
                lines.push(std::mem::take(&mut cur));
                cur_w = 0;
                if word_w <= width {
                    cur.push_str(word);
                    cur_w = word_w;
                } else {
                    push_broken_word(word, width, &mut lines, &mut cur, &mut cur_w);
                }
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Split a single token wider than `width` across lines by character display width.
fn push_broken_word(
    word: &str,
    width: usize,
    lines: &mut Vec<String>,
    cur: &mut String,
    cur_w: &mut usize,
) {
    for ch in word.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if *cur_w > 0 && *cur_w + cw > width {
            lines.push(std::mem::take(cur));
            *cur_w = 0;
        }
        cur.push(ch);
        *cur_w += cw;
    }
}

/// Pad `text` to `width` display columns, honoring `align`.
fn pad_cell(text: &str, width: usize, align: Alignment) -> String {
    let w = text.width();
    let pad = width.saturating_sub(w);
    match align {
        Alignment::Right => format!("{}{text}", " ".repeat(pad)),
        Alignment::Center => {
            let left = pad / 2;
            let right = pad - left;
            format!("{}{text}{}", " ".repeat(left), " ".repeat(right))
        }
        _ => format!("{text}{}", " ".repeat(pad)),
    }
}

/// Map a syntect style to a ratatui style (truecolor + bold/italic).
fn syn_style(s: SynStyle) -> Style {
    let mut style = Style::default().fg(Color::Rgb(s.foreground.r, s.foreground.g, s.foreground.b));
    if s.font_style.contains(FontStyle::BOLD) {
        style = style.add_modifier(Modifier::BOLD);
    }
    if s.font_style.contains(FontStyle::ITALIC) {
        style = style.add_modifier(Modifier::ITALIC);
    }
    style
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The syntax assets stay in memory once loaded. Only a finished block
    /// with a language may load them.
    #[test]
    fn syntax_assets_load_only_for_a_highlighted_block() {
        let requests = || ASSET_REQUESTS.with(std::cell::Cell::get);
        let before = requests();
        let rust = "```rust\nfn main() {}\n```\n";
        assert!(!render_streaming(rust).is_empty());
        assert!(!render("```\nplain text\n```\n").is_empty());
        assert!(!render("no code here").is_empty());
        assert_eq!(
            requests(),
            before,
            "a render with no highlighting asked for the assets"
        );
        assert!(!render(rust).is_empty());
        assert_eq!(requests(), before + 1);
    }

    /// Concatenate a line's span contents.
    fn text_of(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn heading_is_bold_and_colored() {
        let lines = render("# Title");
        assert_eq!(text_of(&lines[0]), "Title");
        let span = &lines[0].spans[0];
        assert!(span.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(span.style.fg, Some(theme::MD_HEADING));
    }

    #[test]
    fn bold_and_inline_code_styled() {
        let lines = render("a **b** `c`");
        let joined: String = lines.iter().map(text_of).collect();
        assert!(joined.contains('b'));
        // The inline code span carries the code color.
        let has_code = lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.style.fg == Some(theme::MD_CODE));
        assert!(has_code);
        let has_bold = lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.style.add_modifier.contains(Modifier::BOLD));
        assert!(has_bold);
    }

    #[test]
    fn bullet_list_gets_markers() {
        let lines = render("- one\n- two");
        let joined: String = lines.iter().map(text_of).collect();
        assert!(joined.contains("• one"));
        assert!(joined.contains("• two"));
    }

    #[test]
    fn ordered_list_numbers() {
        let lines = render("1. a\n2. b");
        let joined: String = lines.iter().map(text_of).collect();
        assert!(joined.contains("1. a"));
        assert!(joined.contains("2. b"));
    }

    #[test]
    fn loose_list_item_text_stays_on_the_marker_line() {
        // Blank lines between items make a "loose" list: pulldown-cmark wraps each
        // item's content in a paragraph. The item text must stay on the marker
        // line, not flush the bare `1. ` onto its own row (regression guard).
        let lines = render("1. first item\n\n2. second item");
        assert!(
            lines.iter().any(|l| text_of(l).contains("1. first item")),
            "marker joins text: {:?}",
            lines.iter().map(text_of).collect::<Vec<_>>()
        );
        assert!(
            lines.iter().any(|l| text_of(l).contains("2. second item")),
            "second marker joins text"
        );
        // And no line is just the dangling marker.
        assert!(
            !lines.iter().any(|l| text_of(l).trim() == "1."),
            "no bare-marker line"
        );
    }

    #[test]
    fn loose_bullet_item_text_stays_on_the_marker_line() {
        let lines = render("- first\n\n- second");
        assert!(
            lines.iter().any(|l| text_of(l).contains("• first")),
            "bullet joins text"
        );
    }

    #[test]
    fn blockquote_prefixed() {
        let lines = render("> quoted");
        let joined: String = lines.iter().map(text_of).collect();
        assert!(joined.contains("│ "));
        assert!(joined.contains("quoted"));
    }

    #[test]
    fn rust_code_block_is_highlighted_with_multiple_colors() {
        let lines = render("```rust\nfn main() { let x = 1; }\n```");
        // The code line carries the gutter bar plus >1 distinctly-colored span.
        let code_line = lines
            .iter()
            .find(|l| text_of(l).contains("fn main"))
            .expect("a code line");
        let colors: std::collections::HashSet<_> =
            code_line.spans.iter().filter_map(|s| s.style.fg).collect();
        assert!(colors.len() > 1, "expected syntax highlighting colors");
    }

    #[test]
    fn gfm_table_renders_box_grid() {
        let src = "| Name | Age |\n|------|-----|\n| Alice | 30 |\n| Bob | 25 |";
        let lines = render(src);
        let joined: String = lines.iter().map(text_of).collect::<Vec<_>>().join("\n");
        // Box-drawing borders + header + cell content all present.
        assert!(joined.contains('┌') && joined.contains('┐'));
        assert!(joined.contains('├') && joined.contains('┤'));
        assert!(joined.contains('└') && joined.contains('┘'));
        assert!(joined.contains("Name"));
        assert!(joined.contains("Alice"));
        assert!(joined.contains("Bob"));
        // Header cell is bold.
        let has_bold_header = lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.content.contains("Name") && s.style.add_modifier.contains(Modifier::BOLD));
        assert!(has_bold_header);
    }

    #[test]
    fn task_list_renders_checkboxes() {
        let lines = render("- [x] done\n- [ ] todo");
        let joined: String = lines.iter().map(text_of).collect::<Vec<_>>().join("\n");
        assert!(joined.contains("[x] done"));
        assert!(joined.contains("[ ] todo"));
    }

    #[test]
    fn headings_use_blue_for_h1_h2_and_cyan_for_h3_plus() {
        let h1 = render("# Top");
        let h2 = render("## Sub");
        let h3 = render("### Detail");
        assert_eq!(h1[0].spans[0].style.fg, Some(theme::MD_HEADING));
        assert!(h1[0].spans[0]
            .style
            .add_modifier
            .contains(Modifier::UNDERLINED));
        assert_eq!(h2[0].spans[0].style.fg, Some(theme::MD_HEADING));
        assert!(!h2[0].spans[0]
            .style
            .add_modifier
            .contains(Modifier::UNDERLINED));
        assert_eq!(h3[0].spans[0].style.fg, Some(theme::MD_HEADING_SUB));
        assert!(h3[0].spans[0].style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn fenced_code_block_renders_header_and_footer_frame() {
        let lines = render("```rust\nlet x = 1;\n```");
        let texts: Vec<String> = lines.iter().map(text_of).collect();
        assert_eq!(texts[0], "╭─ rust");
        assert!(texts[1].starts_with("│ "));
        assert_eq!(texts[2], "╰─");
    }

    #[test]
    fn gfm_table_wraps_long_cells_without_ellipsis_truncation() {
        let src = "\
| Component | Path | Behavior |
|-----------|------|----------|
| Color | crates/cli/src/modes/interactive/theme.rs | Truecolor surfaces for dark and light themes plus reset fills for ansi mode |
| Tables | crates/cli/src/modes/interactive/markdown.rs | Wraps every cell across multiple rows without dropping any characters |";
        let lines = render(src);
        let texts: Vec<String> = lines.iter().map(text_of).collect();
        let joined = texts.join("\n");
        assert!(
            !joined.contains('…'),
            "table cells must never truncate with ellipsis:\n{joined}"
        );
        // Every word and the unbroken file path tail must survive intact.
        for expected in [
            "Color",
            "Tables",
            "Truecolor",
            "ansi",
            "mode",
            "dropping",
            "characters",
        ] {
            assert!(
                joined.contains(expected),
                "missing {expected:?} in wrapped table:\n{joined}"
            );
        }
        // Reconstructing all non-border text contains the full unbroken path.
        let stripped: String = texts
            .iter()
            .filter(|l| l.starts_with('│'))
            .map(|l| l.replace(['│', ' '], ""))
            .collect();
        assert!(
            stripped.contains("crates/cli/src/modes/interactive/markdown.rs")
                || texts
                    .iter()
                    .filter(|l| l.starts_with('│'))
                    .map(|l| l.split('│').nth(2).unwrap_or("").trim())
                    .collect::<String>()
                    .contains("crates/cli/src/modes/interactive/markdown.rs"),
            "full file path preserved across wrapped cell lines:\n{joined}"
        );
        // Every rendered row fits within TABLE_TARGET_WIDTH.
        assert!(
            texts.iter().all(|l| l.width() <= TABLE_TARGET_WIDTH),
            "all table rows fit target width:\n{joined}"
        );
    }

    #[test]
    fn stable_markdown_split_respects_fences_lists_tables_and_ref_links() {
        // Incomplete single paragraph does not split.
        let split_at_stable_block = |src: &str| find_stable_markdown_split(src, "");
        assert_eq!(split_at_stable_block("Hello world"), None);
        assert_eq!(split_at_stable_block("Hello world\n\n"), None);

        // Two paragraphs split right before the second paragraph.
        let two = "First para.\n\nSecond para";
        let split = split_at_stable_block(two).expect("splits between paragraphs");
        assert_eq!(&two[..split], "First para.\n\n");
        assert_eq!(&two[split..], "Second para");

        // Blank line inside an open code fence must NOT split.
        let open_fence = "```rust\nfn a() {}\n\nfn b() {}";
        assert_eq!(split_at_stable_block(open_fence), None);

        // Closed code fence followed by next block DOES split.
        let closed_fence = "```rust\nfn a() {}\n\nfn b() {}\n```\nAfter";
        let split = split_at_stable_block(closed_fence).expect("splits after closed fence");
        assert_eq!(
            &closed_fence[..split],
            "```rust\nfn a() {}\n\nfn b() {}\n```\n"
        );
        assert_eq!(&closed_fence[split..], "After");

        // Loose list stays intact until a non-list block follows.
        let loose_open = "- one\n\n- two";
        assert_eq!(split_at_stable_block(loose_open), None);
        let loose_done = "- one\n\n- two\n\nDone.";
        let split = split_at_stable_block(loose_done).expect("splits after loose list");
        assert_eq!(&loose_done[..split], "- one\n\n- two\n\n");
        assert_eq!(&loose_done[split..], "Done.");

        // Unresolved reference link defers split until definition arrives.
        let unresolved = "See [café][guide].\n\nNext para";
        assert_eq!(split_at_stable_block(unresolved), None);
        let resolved = "See [café][guide].\n\n[guide]: https://example.com\n\nNext para";
        let split = split_at_stable_block(resolved).expect("splits once ref is defined");
        assert_eq!(
            &resolved[..split],
            "See [café][guide].\n\n[guide]: https://example.com\n\n"
        );
    }
}
