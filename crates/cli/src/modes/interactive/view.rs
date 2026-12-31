//! Rendering for the interactive TUI: framed transcript, tool/diff blocks, the
//! status footer, the multi-line editor (with a real cursor), and the model
//! picker + command-autocomplete overlays. Pure drawing over [`App`] state.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, ListItem, Paragraph};
use ratatui::Frame;

use super::app::{
    grep_lines, split_read_notice, thinking_label, ActiveTask, ActiveTurn, AgentMode, App, Item,
    JobView, LedgerEntry, Mode, NestedRow, NoticeTone, PendingPlan, ToolDetail,
};
use super::ask::AskState;
use super::markdown;
use super::spans::{hard_wrap_line, spans_width, truncate_spans, wrap_spans};
use super::theme;
use super::word_diff::push_diff;
use crate::modes::list_select;
use sawyer_agent::composition::NestedStatus;

use super::tool_frame::ToolFrame;
use sawyer_ai::{Modality, Model};
use sawyer_subagents::SubagentStatus;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// How many trailing reasoning lines the live `Scroll` view keeps in the dock
/// band (a scrolling peek, not the whole block — see [`live_preview_rows`]).
const THINKING_TAIL: usize = 3;

/// Max lines of tool output shown before collapsing (Ctrl-O expands).
const TOOL_OUTPUT_CAP: usize = 8;

/// Max rendered body lines shown by default for `open_skill` before collapsing.
const SKILL_PREVIEW_LINES: usize = 6;

/// Max trailing logical lines of an error shown by default before collapsing
/// (Ctrl-O expands the full error text).
const ERROR_PREVIEW_LINES: usize = 6;

/// Max visible editor rows in the inline dock; longer drafts scroll internally
/// (`draw_editor` keeps the cursor row in view).
const EDITOR_ROWS: u16 = 4;

/// Max trailing non-empty output lines shown in a collapsed succeeded job card.
const JOB_PREVIEW_LINES: usize = 3;

fn footer_extra_rows(app: &App) -> u16 {
    u16::from(!app.running_jobs.is_empty()) + u16::from(app.has_active_subagents())
}

/// Measure the content currently owned by the live dock. Transcript rows stay
/// outside this reservation; an idle one-line composer needs only four rows.
/// Live output and overlays may use up to half the terminal, while very short
/// panes prioritize the composer and clamp everything to the available rows.
pub fn dock_height(app: &App, term_rows: u16, term_width: u16) -> u16 {
    if term_rows == 0 {
        return 0;
    }
    let extra = footer_extra_rows(app);
    let footer = 1 + extra;
    let ceiling = (term_rows / 2).max(4 + extra).min(term_rows);
    let modal_rows = match &app.mode {
        Mode::Ask(state) => {
            let bordered = term_width >= 4 && ceiling >= 3;
            let inner_w = if bordered {
                term_width.saturating_sub(2) as usize
            } else {
                term_width as usize
            };
            let inner_h = if bordered {
                ceiling.saturating_sub(2) as usize
            } else {
                ceiling as usize
            };
            let rows = ask_panel_rows(state, inner_w, inner_h);
            let total = if bordered {
                rows.len().saturating_add(2)
            } else {
                rows.len().saturating_add(1)
            };
            return (total as u16).min(ceiling).max(1);
        }
        Mode::Held(_) => return ceiling,
        Mode::ProtocolPicker(_) => Some(4),
        Mode::PlanGate(_) => Some(2),
        Mode::ModelPicker => {
            Some((app.picker_matches().len().max(1) + 2).max(if term_width >= 60 { 8 } else { 0 }))
        }
        Mode::Ledger => Some(app.ledger_matches().len().max(1) + 2),
        Mode::Tasks => {
            Some((app.active_task_count().max(1) + 4).max(if term_width >= 60 { 10 } else { 5 }))
        }
        Mode::Normal => None,
    };
    if let Some(rows) = modal_rows {
        return rows.saturating_add(footer as usize).min(ceiling as usize) as u16;
    }
    let editor = app
        .editor
        .visual_lines(composer_text_width(term_width))
        .len()
        .clamp(1, EDITOR_ROWS as usize) as u16;
    let base = editor + 2 + footer;
    let budget = ceiling.saturating_sub(base) as usize;
    let overlay = if app.popup_open() {
        app.command_matches(&app.editor.text()).len().min(6)
    } else if app.mention_open() {
        app.mention.as_ref().map_or(0, |m| m.matches.len().min(8))
    } else if has_live_preview(app) {
        live_preview_rows(app, budget, term_width as usize).len()
    } else {
        usize::from(!app.queued.is_empty()) + usize::from(!app.queued_messages.is_empty())
    };
    base.saturating_add(overlay.min(budget) as u16)
        .min(term_rows)
}

fn has_live_preview(app: &App) -> bool {
    app.active_turn.is_some() || app.is_compacting()
}

/// Mutable render caches owned by the IO shell and passed into draw calls.
#[derive(Default)]
pub struct ViewCache {
    pub transcript: TranscriptCache,
    pub(super) held: super::held::HeldWrapCache,
}

impl ViewCache {
    /// Return the wrapped row count cached by the most recent held-dialog draw.
    pub(super) fn held_row_count(&self) -> usize {
        self.held.row_count()
    }
}

/// Render state for the transcript, owned by the IO shell (keeps [`App`] pure).
/// Finalized items are folded once into `logical` and then pushed into the
/// terminal's native scrollback via `insert_before`; the dock itself never
/// repaints history. See [`drain_to_scrollback`] and [`draw_dock`].
#[derive(Default)]
pub struct TranscriptCache {
    /// `render_item` output for every finalized item folded so far.
    logical: Vec<Line<'static>>,
    /// Number of `app.items` already folded into `logical`.
    processed: usize,
    /// Number of `logical` rows already pushed into native scrollback. The dock
    /// never re-draws these — the terminal owns them — so a redraw is cheap and a
    /// selection over them survives (they are real primary-screen scrollback).
    flushed: usize,
    /// Terminal width the scrollback was last emitted at. `insert_before` hard-wraps
    /// each line to the width at emit time, so on a width change the whole transcript
    /// is re-emitted at the new width (it can't reflow in place). 0 before first flush.
    last_width: u16,
    /// Expand-tools state last emitted into scrollback. A Ctrl-O toggle triggers
    /// a clear and full re-emit so collapsed and expanded blocks update live.
    last_expand_tools: Option<bool>,
    session_generation: u64,
    clear_generation: u64,
}

/// Fold any newly-appended finalized items into `cache.logical`, and return the
/// rows to push into native scrollback now plus whether the screen + scrollback
/// must be cleared first.
///
/// On a **width change** or **Ctrl-O toggle**, the whole transcript is returned
/// (and the bool is true) so the caller clears and re-emits it cleanly. A
/// successful `/clear` also clears the screen, even if the replacement
/// transcript has the same length.
pub fn drain_to_scrollback(
    app: &App,
    cache: &mut TranscriptCache,
    width: u16,
) -> (Vec<Line<'static>>, bool) {
    let reset = cache.clear_generation != app.clear_generation
        || (cache.last_width != 0 && cache.last_width != width)
        || cache
            .last_expand_tools
            .is_some_and(|prev| prev != app.expand_tools);
    cache.clear_generation = app.clear_generation;
    cache.last_width = width;
    cache.last_expand_tools = Some(app.expand_tools);
    if reset
        || cache.session_generation != app.session_generation
        || app.items.len() < cache.processed
    {
        cache.session_generation = app.session_generation;
        cache.logical.clear();
        cache.processed = 0;
        cache.flushed = 0;
    }
    for item in &app.items[cache.processed..] {
        render_item_at(item, app.expand_tools, width as usize, &mut cache.logical);
    }
    cache.processed = app.items.len();

    if cache.flushed >= cache.logical.len() {
        return (Vec::new(), reset);
    }
    let out = cache.logical[cache.flushed..].to_vec();
    cache.flushed = cache.logical.len();
    (out, reset)
}

/// A single muted summary line of the queued follow-up chips for the dock's
/// overlay band (M9): `⧗ N queued: text · text …`, truncated to `width`
/// columns. `None` when nothing is queued. Rendered inside [`live_preview_rows`]
/// mid-turn (just above the status spinner, so it survives the band's tail cap)
/// and, when the chips are kept after an aborted turn, directly in the idle
/// overlay band. Reads only [`App::queued`].
fn queued_summary_line(app: &App, width: usize) -> Option<Line<'static>> {
    if app.queued.is_empty() {
        return None;
    }
    // Violet `⧗ N queued:` marker (the queued-item accent), then the muted chip
    // text truncated to the remaining columns — Unicode-aware, since chip text is
    // verbatim user input and may contain wide glyphs.
    let prefix = format!("⧗ {} queued: ", app.queued.len());
    let body = app.queued.join(" · ");
    let avail = width.saturating_sub(UnicodeWidthStr::width(prefix.as_str()));
    let body = if UnicodeWidthStr::width(body.as_str()) > avail {
        let mut acc = String::new();
        let mut w = 0usize;
        for ch in body.chars() {
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if w + cw > avail.saturating_sub(1) {
                break;
            }
            w += cw;
            acc.push(ch);
        }
        acc.push('…');
        acc
    } else {
        body
    };
    Some(Line::from(vec![
        Span::styled(prefix, Style::default().fg(theme::THINKING_TEXT)),
        Span::styled(
            body,
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ),
    ]))
}

/// Compact dock indicator for queued host-delivered agent messages.
///
/// Distinct from human-typed follow-up chips (`⧗ N queued:`) in both wording
/// (`⧗ 1 msg queued: feat/api-claude`) and cyan accent color.
fn queued_messages_summary_line(app: &App, width: usize) -> Option<Line<'static>> {
    if app.queued_messages.is_empty() {
        return None;
    }
    let count = app.queued_messages.len();
    let noun = if count == 1 { "msg" } else { "msgs" };
    let prefix = format!("⧗ {count} {noun} queued: ");
    let body = app
        .queued_messages
        .iter()
        .map(|m| super::tool_format::oneline(&super::sanitize::for_display(&m.queue_label())))
        .collect::<Vec<_>>()
        .join(", ");
    let avail = width.saturating_sub(UnicodeWidthStr::width(prefix.as_str()));
    let body = if UnicodeWidthStr::width(body.as_str()) > avail {
        let mut acc = String::new();
        let mut w = 0usize;
        for ch in body.chars() {
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if w + cw > avail.saturating_sub(1) {
                break;
            }
            w += cw;
            acc.push(ch);
        }
        acc.push('…');
        acc
    } else {
        body
    };
    Some(Line::from(vec![
        Span::styled(prefix, Style::default().fg(theme::CYAN)),
        Span::styled(
            body,
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ),
    ]))
}

/// Mutable in-progress content stays in the dock until message completion.
/// Render without syntax highlighting, wrap to physical rows, then keep the
/// latest `max` rows. Finalized content is emitted once to native scrollback.
pub fn live_preview_rows(app: &App, max: usize, width: usize) -> Vec<Line<'static>> {
    if max == 0 || width == 0 {
        return Vec::new();
    }
    let (mut rows, status) = if let Some(started) = app.manual_compaction {
        let status = spinner_line(
            started.elapsed().as_secs_f64(),
            "compacting context",
            None,
            "cancel",
            width,
        );
        (Vec::new(), status)
    } else if let Some(turn) = &app.active_turn {
        (
            turn_preview_rows(app, turn, width),
            status_spinner_line(turn, width),
        )
    } else {
        return Vec::new();
    };
    rows.extend(queued_summary_line(app, width));
    rows.extend(queued_messages_summary_line(app, width));
    rows.push(Line::from(truncate_spans(status.spans, width)));
    if rows.len() > max {
        rows.drain(0..rows.len() - max);
    }
    rows
}

fn turn_preview_rows(app: &App, turn: &ActiveTurn, width: usize) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    if app.expand_tools {
        if let Some(thinking) = &turn.thinking {
            let elapsed = turn
                .started
                .map(|t| t.elapsed().as_secs_f64())
                .unwrap_or(0.0);
            let mut body: Vec<Line<'static>> = markdown::render_streaming(thinking)
                .into_iter()
                .map(thinking_line)
                .collect();
            if body.len() > THINKING_TAIL {
                body.drain(0..body.len() - THINKING_TAIL);
            }
            if !body.is_empty() {
                rows.push(thinking_header(Some(elapsed)));
                rows.extend(body);
            }
        }
    }
    if let Some(tool) = app.live_tool_item() {
        render_item_at(&tool, app.expand_tools, width, &mut rows);
    }
    // The nested calls of each tool that runs, with their current states.
    for nested in app.live_nested_items() {
        render_item_at(&nested, app.expand_tools, width, &mut rows);
    }
    if let Some(streaming) = &turn.text {
        if !streaming.is_empty() {
            let inset = transcript_inset(width);
            let content_width = width.saturating_sub(inset * 2).max(1);
            rows.extend(
                markdown::render_streaming(&markdown::with_definitions(
                    streaming,
                    &turn.definitions,
                ))
                .into_iter()
                .flat_map(|line| hard_wrap_line(line, content_width))
                .map(|line| pad_shaded_line(line, content_width))
                .map(|mut line| {
                    if inset > 0 && !line.spans.is_empty() {
                        line.spans.insert(0, Span::raw(" ".repeat(inset)));
                    }
                    line
                }),
            );
        }
    }
    rows.into_iter()
        .flat_map(|line| hard_wrap_line(line, width))
        .collect()
}

/// Draw the content-sized inline dock directly after the committed transcript: an
/// overlay band (popup / model picker / live streaming preview / agents widget),
/// a rule, the multi-line editor, a rule, and the shortcut footer.
pub fn draw_dock(frame: &mut Frame, app: &App, cache: &mut ViewCache) {
    let area = frame.area();
    if let Mode::Held(dialog) = &app.mode {
        dialog.draw(frame, area, &mut cache.held);
        return;
    }
    if let Mode::Ask(state) = &app.mode {
        draw_ask_panel(frame, state, area);
        return;
    }
    let width = composer_text_width(area.width);
    let extra = footer_extra_rows(app);
    let max_editor = area.height.saturating_sub(3 + extra).max(1);
    let editor_h =
        (app.editor.visual_lines(width).len() as u16).clamp(1, EDITOR_ROWS.min(max_editor));

    let [overlay, rule_top, editor_area, rule_bot, footer_area] =
        composer_areas(area, editor_h, extra);

    let above = Rect {
        height: area.height.saturating_sub(footer_area.height),
        ..area
    };
    match &app.mode {
        Mode::ProtocolPicker(model) => {
            let mut lines = vec![Line::from(Span::styled(
                format!("Choose API protocol for {}", model.id),
                Style::default()
                    .fg(theme::BLUE)
                    .add_modifier(Modifier::BOLD),
            ))];
            lines.extend(super::protocol::OPTIONS.iter().enumerate().map(|(i, api)| {
                Line::from(vec![
                    Span::styled(
                        format!("{}. ", i + 1),
                        Style::default()
                            .fg(theme::CYAN)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(api.to_string(), Style::default().fg(theme::TEXT)),
                ])
            }));
            frame.render_widget(Paragraph::new(lines), above);
            draw_footer(frame, app, footer_area);
            return;
        }
        Mode::ModelPicker => {
            draw_model_picker(frame, app, above);
            draw_footer(frame, app, footer_area);
            return;
        }
        Mode::Ledger => {
            draw_ledger(frame, app, above);
            draw_footer(frame, app, footer_area);
            return;
        }
        Mode::Tasks => {
            draw_tasks_workbench(frame, app, above);
            draw_footer(frame, app, footer_area);
            return;
        }
        Mode::PlanGate(plan) => {
            draw_plan_gate(frame, plan, above);
            draw_footer(frame, app, footer_area);
            return;
        }
        Mode::Held(_) | Mode::Ask(_) => return,
        Mode::Normal => {}
    }

    draw_composer_border(frame, Some(app), rule_top, true);
    draw_editor(frame, app, editor_area);
    draw_composer_border(frame, Some(app), rule_bot, false);
    draw_footer(frame, app, footer_area);

    if app.popup_open() {
        draw_command_popup(frame, app, overlay);
    } else if app.mention_open() {
        draw_mention_popup(frame, app, overlay);
    } else if has_live_preview(app) {
        let rows = live_preview_rows(app, overlay.height as usize, overlay.width as usize);
        let live_area = Rect {
            y: overlay.bottom().saturating_sub(rows.len() as u16),
            height: (rows.len() as u16).min(overlay.height),
            ..overlay
        };
        frame.render_widget(Paragraph::new(rows), live_area);
    } else if !app.queued.is_empty() || !app.queued_messages.is_empty() {
        let mut rows = Vec::new();
        if let Some(line) = queued_summary_line(app, overlay.width as usize) {
            rows.push(line);
        }
        if let Some(line) = queued_messages_summary_line(app, overlay.width as usize) {
            rows.push(line);
        }
        if !rows.is_empty() {
            frame.render_widget(Paragraph::new(rows), overlay);
        }
    }
}

/// The rounded composer uses two cells of chrome padding plus the two-cell
/// prompt prefix. Tiny panes fall back to an unboxed editor so decoration does
/// not hide the insertion cursor. Shared with the input shell's wrapping.
pub fn composer_text_width(width: u16) -> usize {
    usize::from(if width >= 8 { width - 6 } else { width }).max(1)
}

fn composer_areas(area: Rect, editor_h: u16, extra: u16) -> [Rect; 5] {
    Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(editor_h),
        Constraint::Length(1),
        Constraint::Length(1 + extra),
    ])
    .areas(area)
}

pub(super) fn draw_startup(frame: &mut Frame, app: &App, hint: &str) {
    let area = frame.area();
    let [_, top, editor, bottom, footer] =
        composer_areas(area, area.height.saturating_sub(3).max(1), 0);
    draw_composer_border(frame, None, top, true);
    draw_editor(frame, app, editor);
    draw_composer_border(frame, None, bottom, false);
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().fg(theme::MUTED)),
        footer,
    );
}

fn draw_composer_border(frame: &mut Frame, app: Option<&App>, area: Rect, top: bool) {
    if area.height == 0 || area.width < 8 {
        return;
    }
    let border = Style::default().fg(if app.is_some_and(|a| a.agent_mode == AgentMode::Plan) {
        theme::WARNING
    } else {
        theme::BORDER_MUTED
    });
    let (left, right) = if top { ('╭', '╮') } else { ('╰', '╯') };
    let line = format!(
        "{left}{}{right}",
        "─".repeat(area.width.saturating_sub(2) as usize)
    );
    frame.render_widget(Paragraph::new(Line::styled(line, border)), area);

    let Some(app) = app else { return };
    let caption_spans: Option<Vec<Span<'static>>> = if top {
        app.session_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|name| {
                vec![Span::styled(
                    name.to_string(),
                    Style::default()
                        .fg(theme::MUTED)
                        .add_modifier(Modifier::DIM),
                )]
            })
    } else {
        let muted = Style::default()
            .fg(theme::MUTED)
            .add_modifier(Modifier::DIM);
        let mut spans = vec![
            Span::styled(
                if app.model.provider == "chatgpt" && app.model.base_url == "https://api.openai.com"
                {
                    format!("Using ChatGPT plan · {} · Manage usage: https://chatgpt.com/settings/usage",app.model.id)
                } else if app.model.provider == "grok"
                    && app.model.base_url == "https://cli-chat-proxy.grok.com"
                {
                    format!(
                        "Using Grok subscription · {} · Manage usage: https://grok.com/?_s=usage",
                        app.model.id
                    )
                } else {
                    app.model.id.clone()
                },
                muted,
            ),
            Span::styled(" · ".to_string(), muted),
            Span::styled(
                thinking_label(app.thinking).to_string(),
                Style::default().fg(theme::thinking_color(app.thinking)),
            ),
        ];
        if app.agent_mode == AgentMode::Plan {
            spans.push(Span::styled(
                " · plan".to_string(),
                Style::default().fg(theme::WARNING),
            ));
        }
        Some(spans)
    };
    if let Some(raw_spans) = caption_spans {
        let budget = area.width.saturating_sub(6) as usize;
        let spans = truncate_spans(raw_spans, budget);
        let label_width = spans_width(&spans).min(budget) as u16;
        let caption_area = Rect {
            x: area.right().saturating_sub(label_width + 3),
            width: label_width + 2,
            ..area
        };
        let mut label = vec![Span::raw(" ")];
        label.extend(spans);
        label.push(Span::raw(" "));
        frame.render_widget(Paragraph::new(Line::from(label)), caption_area);
    }
}

/// Animated star glyph for the in-progress "thinking" header — cycles through a
/// few star shapes so it sparkles while the model reasons.
fn thinking_glyph(elapsed: f64) -> &'static str {
    const FRAMES: [&str; 6] = ["✶", "✷", "✸", "✹", "✺", "✸"];
    let i = ((elapsed * 1000.0 / 120.0) as usize) % FRAMES.len();
    FRAMES[i]
}

/// The collapsed one-line reasoning summary: `✶ thought for 8s · 42 lines`
/// (violet, italic, star bold). `secs` is the reasoning duration (omitted when
/// no clock ran); `count` is the non-empty source line count. Ctrl-O then
/// reveals the full block below it.
fn thinking_summary(secs: Option<u64>, count: usize) -> Line<'static> {
    let noun = if count == 1 { "line" } else { "lines" };
    let text = match secs {
        Some(s) => format!("thought for {s}s · {count} {noun}"),
        None => format!("thought · {count} {noun}"),
    };
    Line::from(vec![
        Span::styled(
            "✶ ".to_string(),
            Style::default()
                .fg(theme::THINKING_GUTTER)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            text,
            Style::default()
                .fg(theme::THINKING_TEXT)
                .add_modifier(Modifier::ITALIC),
        ),
    ])
}

/// The "thinking" header line. `elapsed = Some(_)` animates the glyph (turn in
/// progress); `None` renders a static star (finalized block).
fn thinking_header(elapsed: Option<f64>) -> Line<'static> {
    let glyph = match elapsed {
        Some(e) => thinking_glyph(e),
        None => "✻",
    };
    Line::from(vec![
        Span::styled(
            format!("{glyph} "),
            Style::default()
                .fg(theme::THINKING_GUTTER)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "thinking".to_string(),
            Style::default()
                .fg(theme::THINKING_TEXT)
                .add_modifier(Modifier::ITALIC),
        ),
    ])
}

/// Render one line of thinking *output*: a unique left-gutter glyph plus the
/// reasoning text rendered brighter + bold so it stands out from chrome.
fn thinking_line(line: Line<'static>) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::with_capacity(line.spans.len() + 1);
    spans.push(Span::styled(
        "┃ ".to_string(),
        Style::default().fg(theme::THINKING_GUTTER),
    ));
    for s in line.spans {
        spans.push(Span::styled(
            s.content,
            Style::default()
                .fg(theme::THINKING_TEXT_BRIGHT)
                .add_modifier(Modifier::BOLD),
        ));
    }
    Line::from(spans)
}

/// Braille spinner frames, shared by the streaming status line and the
/// sub-agents widget so both animate identically.
const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// The braille spinner frame for `elapsed` seconds (≈100ms per frame).
fn braille_glyph(elapsed: f64) -> &'static str {
    let frame = ((elapsed * 1000.0 / 100.0) as usize) % SPINNER_FRAMES.len();
    SPINNER_FRAMES[frame]
}

/// Ascending braille block-fill glyphs for the tokens/sec sparkline (the
/// "block glyph" rendering of a braille bar). 4 vertical levels.
const SPARK_LEVELS: [char; 4] = ['⣀', '⣤', '⣶', '⣿'];

/// A compact braille sparkline of `samples` (recent per-second token counts).
/// Empty below 2 samples (a single point shows no trend). Each sample scales
/// against the window max onto [`SPARK_LEVELS`]; an all-zero window renders the
/// lowest glyph.
fn sparkline(samples: &[u64]) -> String {
    if samples.len() < 2 {
        return String::new();
    }
    let max = samples.iter().copied().max().unwrap_or(0);
    samples
        .iter()
        .map(|&s| {
            let idx = (s * (SPARK_LEVELS.len() as u64 - 1))
                .checked_div(max)
                .unwrap_or(0) as usize;
            SPARK_LEVELS[idx.min(SPARK_LEVELS.len() - 1)]
        })
        .collect()
}

/// The status line's phase verb — the reducer's ACTUAL current activity, in
/// priority order: a running tool's verb (from `App::active_tool`, itself set
/// by `tool_phase_verb`) wins, else streaming answer text is "responding", else
/// reasoning alone is "thinking", else the idle-but-streaming "working".
fn status_phase(active_tool: Option<&str>, has_text: bool, has_thinking: bool) -> String {
    if let Some(v) = active_tool {
        return v.to_string();
    }
    if has_text {
        return "responding".to_string();
    }
    if has_thinking {
        return "thinking".to_string();
    }
    "working".to_string()
}

/// The animated status line shown at the transcript tail while a turn streams: a
/// braille spinner, the phase verb (from [`status_phase`]), and elapsed seconds
/// are always kept; a turn token count, a tokens/sec [`sparkline`], and the
/// honest "(esc to interrupt)" hint are appended only while `width` allows,
/// dropped last-added-first on narrow terminals.
fn status_spinner_line(turn: &ActiveTurn, width: usize) -> Line<'static> {
    if let Some(status) = &turn.compaction {
        let phase = if status.overflow {
            "compacting context (overflow)"
        } else {
            "compacting context"
        };
        return spinner_line(
            status.started.elapsed().as_secs_f64(),
            phase,
            None,
            "interrupt",
            width,
        );
    }
    let elapsed = turn
        .started
        .map(|t| t.elapsed().as_secs_f64())
        .unwrap_or(0.0);
    let has_text = turn.has_streamed_text();
    let has_thinking = turn
        .thinking
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let phase = status_phase(turn.active_tool.as_deref(), has_text, has_thinking);
    spinner_line(elapsed, &phase, Some(turn), "interrupt", width)
}

fn spinner_line(
    elapsed: f64,
    phase: &str,
    output: Option<&ActiveTurn>,
    escape: &str,
    width: usize,
) -> Line<'static> {
    // Mandatory head: spinner + phase verb + elapsed. Always kept.
    let mut spans = vec![
        Span::styled(
            format!("{} ", braille_glyph(elapsed)),
            Style::default().fg(theme::ACCENT),
        ),
        Span::styled(
            format!("{phase} "),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ),
        Span::styled(
            format!("{elapsed:.0}s"),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ),
    ];
    let mut used = spans_width(&spans);

    // Optional segments, appended only while they fit (last-added dropped first).
    let push_seg = |spans: &mut Vec<Span<'static>>, used: &mut usize, text: String, fg| {
        if *used + text.chars().count() <= width {
            *used += text.chars().count();
            spans.push(Span::styled(text, Style::default().fg(fg)));
        }
    };
    if let Some(turn) = output {
        push_seg(
            &mut spans,
            &mut used,
            format!(" · {} tok", compact_count(turn.turn_chars / 4)),
            theme::MUTED,
        );
        let spark = sparkline(&turn.rate_samples);
        if !spark.is_empty() {
            push_seg(&mut spans, &mut used, format!(" {spark}"), theme::ACCENT);
        }
    }
    push_seg(
        &mut spans,
        &mut used,
        format!(" (esc to {escape})"),
        theme::DIM,
    );
    Line::from(spans)
}

/// One-line background job glance rendered in the footer while shell jobs run.
fn jobs_glance_line(running_jobs: &[JobView], width: usize) -> Line<'static> {
    let dim = Style::default()
        .fg(theme::MUTED)
        .add_modifier(Modifier::DIM);
    let mut spans: Vec<Span<'static>> = vec![Span::styled(
        "● jobs  ".to_string(),
        Style::default()
            .fg(theme::ACCENT)
            .add_modifier(Modifier::BOLD),
    )];
    let hint = Span::styled("(/tasks)".to_string(), dim);
    let max_desc = if width < 70 { 18 } else { 28 };
    let budget_for_chips = width.saturating_sub(spans_width(&spans) + hint.width() + 2);
    let mut used = 0usize;

    for (index, job) in running_jobs.iter().enumerate() {
        let elapsed = job.started_at.elapsed().as_secs_f64();
        let spin = braille_glyph(elapsed);
        let desc = truncate_text(&job.description, max_desc);
        let handle = if job.short_id.is_empty() {
            job.id.as_str()
        } else {
            job.short_id.as_str()
        };
        let chip = vec![
            Span::styled(format!("{spin} "), Style::default().fg(theme::ACCENT)),
            Span::styled(format!("[{handle}] "), Style::default().fg(theme::CYAN)),
            Span::styled(format!("{desc} "), Style::default().fg(theme::TEXT)),
            Span::styled(format!("({}s)  ", elapsed as u64), dim),
        ];
        let chip_w = spans_width(&chip);
        if index == 0 || used + chip_w <= budget_for_chips {
            spans.extend(chip);
            used += chip_w;
        } else {
            let remaining = running_jobs.len() - index;
            spans.push(Span::styled(format!("+{remaining} more  "), dim));
            break;
        }
    }

    if spans_width(&spans) + hint.width() <= width {
        spans.push(hint);
    }
    Line::from(truncate_spans(spans, width))
}

/// The one-line fleet glance rendered at the bottom of the footer whenever a
/// fleet is live: a `● fleet` prefix, a compact chip per running sub-agent
/// (`<spinner> Name[(type)] ↻N≤M`, the focused one accented with `◀`), a queued
/// count, and a trailing hint. When a sub-agent is focused (Ctrl-A) the hint
/// becomes a violet `steering → Name` scope carrying its tools / tool count /
/// tokens / description, so Enter's target and state are explicit; otherwise it
/// shows the `Ctrl-A focus` affordance. Esc clears focus.
fn fleet_glance_line(app: &App) -> Line<'static> {
    let entered = app.focused_subagent.as_deref();
    let mut spans: Vec<Span<'static>> = vec![Span::styled(
        "● fleet  ".to_string(),
        Style::default()
            .fg(theme::ACCENT)
            .add_modifier(Modifier::BOLD),
    )];
    let mut queued = 0usize;
    // Captured detail for the focused agent (surfaced in the trailing scope).
    let mut focus: Option<(String, Vec<String>, usize, u64, String)> = None;
    for v in &app.subagents {
        if matches!(v.status, SubagentStatus::Queued) {
            queued += 1;
            continue;
        }
        let here = entered == Some(v.id.as_str());
        if here {
            focus = Some((
                v.display_name.clone(),
                v.active_tools.clone(),
                v.tool_uses,
                v.tokens,
                v.description.clone(),
            ));
        }
        let label = if v.display_name == v.agent_type {
            v.display_name.clone()
        } else {
            format!("{} ({})", v.display_name, v.agent_type)
        };
        let turns = match v.max_turns {
            Some(m) => format!("↻{}≤{m}", v.turns),
            None => format!("↻{}", v.turns),
        };
        let spin = braille_glyph(v.started_at.elapsed().as_secs_f64());
        let style = if here {
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::TEXT)
        };
        spans.push(Span::styled(format!("{spin} {label} {turns}"), style));
        if here {
            spans.push(Span::styled(
                "◀".to_string(),
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        spans.push(Span::raw("  "));
    }
    if queued > 0 {
        spans.push(Span::styled(
            format!("· {queued} queued  "),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ));
    }
    match focus {
        Some((name, tools, tool_uses, tokens, desc)) => {
            let mut label = format!("· steering → {name}");
            if !tools.is_empty() {
                label.push_str(&format!(" ({})", tools.join(", ")));
            }
            label.push_str(&format!(" · {tool_uses}t · {} tok", compact_count(tokens)));
            if !desc.is_empty() {
                label.push_str(&format!(" — {desc}"));
            }
            spans.push(Span::styled(label, Style::default().fg(theme::VIOLET)));
        }
        None => spans.push(Span::styled(
            "(Ctrl-A focus)".to_string(),
            Style::default().fg(theme::DIM),
        )),
    }
    Line::from(spans)
}

/// Fold one transcript item into native-scrollback lines. `expand_tools` (Ctrl-O)
/// reveals collapsed content — tool output and reasoning. This thin wrapper
/// (width 0) keeps the width-independent behavior unit tests and width-agnostic
/// callers rely on — see [`render_item_at`] for the width-aware fold the
/// production drain uses.
#[cfg(test)]
fn render_item(item: &Item, expand_tools: bool, out: &mut Vec<Line<'static>>) {
    render_item_at(item, expand_tools, 0, out);
}

/// Fold one transcript item into native-scrollback lines at a known `width`.
/// Most items are width-independent so the terminal can reflow them natively on
/// resize (the user message is a styled span with one column of left padding,
/// not a full-width bar — the bar can't be re-padded once it's in scrollback).
/// Tool frames wrap at the available content width. The drain rebuilds them on resize.
/// A zero width requests logical rows without wrapping or padding.
fn render_item_at(item: &Item, expand_tools: bool, width: usize, out: &mut Vec<Line<'static>>) {
    // The transcript uses a two-cell inset for user, assistant, and tool
    // blocks, with a decoration-free fallback for tiny panes.
    // The launch header sets its own left padding and uses the full right edge.
    let inset = if matches!(item, Item::Header(_)) {
        0
    } else {
        transcript_inset(width)
    };
    let start = out.len();
    let content_width = width.saturating_sub(inset * 2);
    render_item_content(item, expand_tools, content_width, out);
    if inset > 0 {
        for line in &mut out[start..] {
            if !line.spans.is_empty() {
                line.spans.insert(0, Span::raw(" ".repeat(inset)));
            }
        }
    }
}

fn transcript_inset(width: usize) -> usize {
    if width >= 8 {
        2
    } else {
        0
    }
}

fn render_agent_message(
    msg: &super::ingress::HostMessage,
    width: usize,
    out: &mut Vec<Line<'static>>,
) {
    render_agent_message_with_palette(msg, theme::palette(), width, out);
}

fn render_agent_message_with_palette(
    msg: &super::ingress::HostMessage,
    palette: &theme::Palette,
    width: usize,
    out: &mut Vec<Line<'static>>,
) {
    let (bg, border_fg) = if msg.failed {
        (
            theme::surface(palette.tool_error_bg),
            theme::AGENT_MSG_FAIL_BORDER,
        )
    } else {
        (
            theme::surface(palette.agent_msg_bg),
            theme::AGENT_MSG_BORDER,
        )
    };
    let apply_bg = |mut style: Style| -> Style {
        if let Some(bg) = bg {
            style = style.bg(bg);
        }
        style
    };
    let clean_meta = |s: &str| super::tool_format::oneline(&super::sanitize::for_display(s));
    let id = clean_meta(&msg.id);

    let mut header_spans: Vec<Span<'static>> = Vec::new();
    if msg.failed {
        let target = msg
            .target
            .as_deref()
            .map(clean_meta)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        header_spans.push(Span::styled(
            "✗ failed".to_string(),
            apply_bg(
                Style::default()
                    .fg(theme::ERROR)
                    .add_modifier(Modifier::BOLD),
            ),
        ));
        header_spans.push(Span::styled(
            " → ".to_string(),
            apply_bg(
                Style::default()
                    .fg(theme::MUTED)
                    .add_modifier(Modifier::DIM),
            ),
        ));
        header_spans.push(Span::styled(
            target,
            apply_bg(
                Style::default()
                    .fg(theme::ERROR)
                    .add_modifier(Modifier::BOLD),
            ),
        ));
        header_spans.push(Span::styled(
            format!(" #{id}"),
            apply_bg(
                Style::default()
                    .fg(theme::MUTED)
                    .add_modifier(Modifier::DIM),
            ),
        ));
    } else {
        let sender = clean_meta(&msg.from);
        header_spans.push(Span::styled(
            sender,
            apply_bg(
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
        ));
        if let Some(remote) = msg
            .remote
            .as_deref()
            .map(clean_meta)
            .filter(|s| !s.is_empty())
        {
            header_spans.push(Span::styled(
                format!(" ({remote})"),
                apply_bg(
                    Style::default()
                        .fg(theme::MUTED)
                        .add_modifier(Modifier::DIM),
                ),
            ));
        }
        if let Some(target) = msg
            .target
            .as_deref()
            .map(clean_meta)
            .filter(|s| !s.is_empty())
        {
            header_spans.push(Span::styled(
                format!(" → {target}"),
                apply_bg(
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                ),
            ));
        }
        header_spans.push(Span::styled(
            format!(" #{id}"),
            apply_bg(Style::default().fg(theme::CYAN)),
        ));
        if let Some(reply_to) = msg
            .reply_to
            .as_deref()
            .map(clean_meta)
            .filter(|s| !s.is_empty())
        {
            header_spans.push(Span::styled(
                format!(" re #{reply_to}"),
                apply_bg(
                    Style::default()
                        .fg(theme::MUTED)
                        .add_modifier(Modifier::DIM),
                ),
            ));
        }
    }

    let inner_width = width.saturating_sub(2).max(1);
    let push_banded = |content: Line<'static>, out: &mut Vec<Line<'static>>| {
        let wrapped = if width > 0 {
            hard_wrap_line(content, inner_width)
        } else {
            vec![content]
        };
        for mut row in wrapped {
            if let Some(surface) = bg {
                for span in &mut row.spans {
                    span.style = span.style.bg(surface);
                }
            }
            row.spans.insert(
                0,
                Span::styled(
                    "┃ ".to_string(),
                    apply_bg(Style::default().fg(border_fg).add_modifier(Modifier::BOLD)),
                ),
            );
            if let Some(surface) = bg {
                if width > 0 {
                    let pad = width.saturating_sub(row.width());
                    if pad > 0 {
                        row.spans
                            .push(Span::styled(" ".repeat(pad), Style::default().bg(surface)));
                    }
                }
            }
            out.push(row);
        }
    };

    push_banded(Line::from(header_spans), out);

    if !msg.text.is_empty() {
        let body_fg = if msg.failed {
            theme::ERROR
        } else {
            theme::USER_MESSAGE_TEXT
        };
        let body_style = apply_bg(Style::default().fg(body_fg));
        for line in msg.text.split('\n') {
            let safe = super::sanitize::for_display(line).into_owned();
            push_banded(Line::from(Span::styled(safe, body_style)), out);
        }
    }
    out.push(Line::default());
}

fn render_item_content(
    item: &Item,
    expand_tools: bool,
    width: usize,
    out: &mut Vec<Line<'static>>,
) {
    match item {
        Item::Header(header) => header.render(width, &theme::palette().header, out),
        Item::AgentMessage(msg) => render_agent_message(msg, width, out),
        Item::User(text) => {
            if let Some(messages) = super::ingress::parse_agent_messages(text) {
                for msg in &messages {
                    render_agent_message(msg, width, out);
                }
                return;
            }
            let user_bg = theme::surface(theme::palette().user_msg_bg);
            let apply_bg = |mut style: Style| -> Style {
                if let Some(bg) = user_bg {
                    style = style.bg(bg);
                }
                style
            };
            // Show `❯ ` before the first line and indent continuation lines.
            for (i, line) in text.split('\n').enumerate() {
                let prefix = if i == 0 {
                    Span::styled(
                        "❯ ".to_string(),
                        apply_bg(
                            Style::default()
                                .fg(theme::USER_PROMPT)
                                .add_modifier(Modifier::BOLD),
                        ),
                    )
                } else {
                    Span::styled("  ".to_string(), apply_bg(Style::default()))
                };
                let mut row = Line::from(vec![
                    prefix,
                    Span::styled(
                        line.to_string(),
                        apply_bg(
                            Style::default()
                                .fg(theme::USER_MESSAGE_TEXT)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ),
                ]);
                if let Some(bg) = user_bg {
                    if width > 0 {
                        let pad = width.saturating_sub(row.width());
                        if pad > 0 {
                            row.spans
                                .push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
                        }
                    }
                }
                out.push(row);
            }
            out.push(Line::default());
        }
        Item::Assistant { lines, marker } => {
            if *marker && out.last().is_some_and(|line| !line.spans.is_empty()) {
                out.push(Line::default());
            }
            // Assistant markdown has no per-message glyph or colored rail.
            // Keep the text aligned across streamed and finalized blocks.
            if width > 0 {
                out.extend(
                    lines
                        .iter()
                        .cloned()
                        .flat_map(|line| hard_wrap_line(line, width))
                        .map(|line| pad_shaded_line(line, width)),
                );
            } else {
                out.extend(lines.iter().cloned());
            }
            out.push(Line::default());
        }
        Item::Thinking {
            rendered,
            secs,
            count,
        } => {
            // Collapse to a one-line summary by default; Ctrl-O reveals the full
            // reasoning, exactly like tool output (mockup parity).
            out.push(thinking_summary(*secs, *count));
            if expand_tools {
                for line in rendered {
                    out.push(thinking_line(line.clone()));
                }
            }
            out.push(Line::default());
        }
        Item::Tool { label } => push_tool_label(out, label, width),
        Item::Script { label, code } => {
            if !expand_tools {
                push_tool_label(out, &format!("{label} {SCRIPT_HINT}"), width);
            } else {
                push_tool_label(out, label, width);
                let title = Span::styled("script", Style::default().fg(theme::DIM));
                let mut frame = ToolFrame::open(out, width, Line::from(title));
                for line in code.lines() {
                    frame.row(Line::from(Span::raw(
                        super::sanitize::for_display(line).into_owned(),
                    )));
                }
                frame.close();
            }
        }
        Item::NestedCalls { parent, calls } => {
            if let Some(parent) = parent {
                let lead = Span::styled("  calls of ", Style::default().fg(theme::DARK_GRAY));
                push_wrapped(out, Line::from(label_spans(lead, parent)), width);
            }
            for (index, call) in calls.iter().enumerate() {
                push_nested_row(out, call, index + 1 == calls.len(), width);
            }
        }
        Item::ToolResult {
            output,
            is_error,
            summary,
            collapsed,
            command,
            detail,
        } => {
            let palette = theme::palette();
            // `open_skill` opens by default inside a framed card (up to 6 rendered
            // body lines) and expands fully on Ctrl-O.
            if let ToolDetail::Skill {
                description,
                rendered,
            } = detail
            {
                if !*is_error {
                    let label = collapsed.as_deref().unwrap_or("open_skill");
                    let (name, args) = match label.split_once(' ') {
                        Some((n, a)) => (n, a),
                        None => (label, ""),
                    };
                    let mut spans = vec![
                        Span::styled("✦ ".to_string(), Style::default().fg(theme::SKILL_LABEL)),
                        Span::styled(
                            name.to_string(),
                            Style::default()
                                .fg(theme::SKILL_LABEL)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ];
                    if !args.is_empty() {
                        spans.push(Span::styled(
                            format!(" {args}"),
                            Style::default()
                                .fg(theme::MUTED)
                                .add_modifier(Modifier::DIM),
                        ));
                    }
                    if let Some(summary) = summary {
                        spans.push(Span::styled(
                            "  ·  ".to_string(),
                            Style::default().fg(theme::DIM),
                        ));
                        spans.push(Span::styled(
                            summary.clone(),
                            Style::default().fg(theme::SUCCESS),
                        ));
                    }
                    let mut frame = ToolFrame::open_styled(
                        out,
                        width,
                        Line::from(spans),
                        theme::BORDER_MUTED,
                        theme::surface(palette.tool_success_bg),
                    );
                    if let Some(desc) = description {
                        frame.row(Line::from(Span::styled(
                            desc.clone(),
                            Style::default()
                                .fg(theme::MUTED)
                                .add_modifier(Modifier::ITALIC),
                        )));
                    }
                    let limit = if expand_tools {
                        rendered.len()
                    } else {
                        SKILL_PREVIEW_LINES.min(rendered.len())
                    };
                    for line in rendered.iter().take(limit) {
                        frame.row(line.clone());
                    }
                    let remaining = rendered.len().saturating_sub(limit);
                    if remaining > 0 {
                        let noun = if remaining == 1 { "line" } else { "lines" };
                        frame.row(Line::from(Span::styled(
                            format!("… {remaining} more {noun} (Ctrl-O to expand)"),
                            Style::default()
                                .fg(theme::MUTED)
                                .add_modifier(Modifier::DIM),
                        )));
                    }
                    frame.close();
                    return;
                }
            }

            let expanded = expand_tools || *is_error;
            let (cat_glyph, cat_color) = tool_category_glyph(detail);
            let name_style = if matches!(detail, ToolDetail::Skill { .. }) {
                Style::default()
                    .fg(theme::SKILL_LABEL)
                    .add_modifier(Modifier::BOLD)
            } else {
                tool_name_style()
            };
            let header = if let Some(label) = collapsed {
                let (name, args) = match label.split_once(' ') {
                    Some((n, a)) => (n, a),
                    None => (label.as_str(), ""),
                };
                let (glyph, glyph_color) = if expanded {
                    ("▾ ", if *is_error { theme::ERROR } else { theme::DIM })
                } else {
                    (cat_glyph, cat_color)
                };
                let mut spans = vec![
                    Span::styled(glyph.to_string(), Style::default().fg(glyph_color)),
                    Span::styled(name.to_string(), name_style),
                ];
                if *is_error {
                    spans.push(Span::styled(" failed", Style::default().fg(theme::ERROR)));
                }
                if !args.is_empty() {
                    spans.push(Span::styled(
                        format!(" {args}"),
                        Style::default()
                            .fg(theme::MUTED)
                            .add_modifier(Modifier::DIM),
                    ));
                }
                if let Some(summary) = summary {
                    let stat_color = if *is_error {
                        theme::ERROR
                    } else if matches!(detail, ToolDetail::BashBackground) {
                        theme::ACCENT
                    } else {
                        theme::SUCCESS
                    };
                    spans.push(Span::styled(
                        "  ·  ".to_string(),
                        Style::default()
                            .fg(theme::MUTED)
                            .add_modifier(Modifier::DIM),
                    ));
                    spans.push(Span::styled(
                        summary.clone(),
                        Style::default().fg(stat_color),
                    ));
                }
                if !expanded {
                    push_single_line(out, spans, width);
                    return;
                }
                Line::from(spans)
            } else {
                let color = if *is_error {
                    theme::ERROR
                } else if summary.is_some() {
                    theme::SUCCESS
                } else {
                    theme::DIM
                };
                Line::from(Span::styled(
                    match (is_error, summary) {
                        (true, Some(stat)) => format!("failed · {stat}"),
                        (true, None) => "failed".into(),
                        (false, stat) => stat.clone().unwrap_or_else(|| "output".into()),
                    },
                    Style::default().fg(color),
                ))
            };
            let border = if *is_error {
                theme::ERROR
            } else {
                theme::BORDER_MUTED
            };
            let bg = theme::surface(if *is_error {
                palette.tool_error_bg
            } else {
                palette.tool_success_bg
            });
            let mut frame = ToolFrame::open_styled(out, width, header, border, bg);
            if let Some(command) = command {
                for line in format!("$ {command}").lines() {
                    frame.row(Line::from(Span::styled(
                        line.to_owned(),
                        Style::default().fg(theme::BASH_MODE),
                    )));
                }
            }
            if *is_error {
                let (hidden, lines) = error_tail_lines(output, expand_tools);
                if hidden > 0 {
                    frame.row(Line::from(earlier_lines_hint(hidden)));
                }
                for line in lines {
                    frame.row(Line::from(Span::styled(
                        line.to_owned(),
                        Style::default().fg(theme::ERROR),
                    )));
                }
            } else {
                render_tool_body(
                    &mut frame,
                    detail,
                    output,
                    expand_tools,
                    collapsed.is_some(),
                );
            }
            frame.close();
        }
        Item::Diff {
            label,
            path,
            old,
            new,
        } => {
            if let Some(label) = label {
                push_tool_label(out, label, width);
            }
            // Framed header with a diffstat: `╭─ path  +A −R`. Counts match the
            // stacked block below (every old line renders removed, every new line
            // added), so the stat is exact for what's shown.
            let palette = theme::palette();
            let added = new.lines().filter(|l| !l.is_empty()).count();
            let removed = old.lines().filter(|l| !l.is_empty()).count();
            let mut frame = ToolFrame::open(
                out,
                width,
                Line::from(vec![
                    Span::styled(
                        path.clone(),
                        Style::default()
                            .fg(theme::ACCENT)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("  +{added} "),
                        Style::default().fg(palette.tool_diff_added),
                    ),
                    Span::styled(
                        format!("−{removed}"),
                        Style::default().fg(palette.tool_diff_removed),
                    ),
                ]),
            );
            push_diff(&mut frame, old, new);
            frame.close();
            out.push(Line::default());
        }
        Item::System(text) => out.push(Line::from(Span::styled(
            format!("· {text}"),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ))),
        Item::Tree(lines) => {
            out.extend(lines.iter().cloned());
            out.push(Line::default());
        }
        Item::Warning(text) => {
            for (i, line) in text.lines().enumerate() {
                let prefix = if i == 0 { "⚠ " } else { "  " };
                out.push(Line::from(Span::styled(
                    format!("{prefix}{line}"),
                    Style::default().fg(theme::WARNING),
                )));
            }
        }
        Item::Error(text) => {
            let err_style = Style::default().fg(theme::ERROR);
            let cont_prefix = if width == 0 || width >= 9 {
                "       "
            } else {
                ""
            };
            let mut push_line = |line: Line<'static>| {
                if width > 0 {
                    out.extend(hard_wrap_line(line, width));
                } else {
                    out.push(line);
                }
            };
            let (hidden, lines) = error_tail_lines(text, expand_tools);
            if lines.is_empty() {
                push_line(Line::from(Span::styled("error: ", err_style)));
            } else if hidden > 0 {
                push_line(Line::from(vec![
                    Span::styled("error: ", err_style),
                    earlier_lines_hint(hidden),
                ]));
                for line in lines {
                    push_line(Line::from(Span::styled(
                        format!("{cont_prefix}{line}"),
                        err_style,
                    )));
                }
            } else {
                for (i, line) in lines.into_iter().enumerate() {
                    let prefix = if i == 0 { "error: " } else { cont_prefix };
                    push_line(Line::from(Span::styled(
                        format!("{prefix}{line}"),
                        err_style,
                    )));
                }
            }
        }
        Item::SubagentNotification {
            agent_type,
            display_name,
            description,
            status,
            result_preview,
            tokens,
            duration_ms,
            transcript_path,
        } => {
            // Themed completion box (render-time styling, since it carries stats).
            // Failure-ish states use the error palette; otherwise success.
            let (color, icon) = if status.is_error() {
                (theme::ERROR, "✗")
            } else {
                (theme::SUCCESS, "◆")
            };
            let mut frame = ToolFrame::open(
                out,
                width,
                Line::from(vec![
                    Span::styled(format!("{icon} "), Style::default().fg(color)),
                    Span::styled(
                        format!(
                            "sub-agent {display_name} ({agent_type}) — {}",
                            status_label(*status)
                        ),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                ]),
            );
            if !description.is_empty() {
                frame.row(Line::from(Span::styled(
                    description.clone(),
                    Style::default()
                        .fg(theme::MUTED)
                        .add_modifier(Modifier::DIM),
                )));
            }
            if let Some(preview) = result_preview {
                for line in preview.lines() {
                    frame.row(Line::from(Span::styled(
                        line.to_string(),
                        Style::default().fg(theme::TOOL_OUTPUT),
                    )));
                }
            }
            let mut stats = format!(
                "{} tok · {:.1}s",
                compact_count(*tokens),
                *duration_ms as f64 / 1000.0
            );
            if let Some(path) = transcript_path {
                stats.push_str(&format!(" · {path}"));
            }
            frame.row(Line::from(Span::styled(
                stats,
                Style::default().fg(theme::DIM),
            )));
            frame.close();
            out.push(Line::default());
        }
        Item::JobNotification {
            id,
            short_id,
            description,
            command,
            status,
            exit_code,
            elapsed_ms,
            summary,
            output,
        } => {
            let palette = theme::palette();
            let dim_style = Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM);
            let is_failed = status == "failed";
            let (color, icon, border, bg, status_phrase) = match status.as_str() {
                "succeeded" => (
                    theme::SUCCESS,
                    "✓",
                    theme::BORDER_MUTED,
                    theme::surface(palette.tool_success_bg),
                    "succeeded".to_string(),
                ),
                "running" => (
                    theme::ACCENT,
                    "●",
                    theme::BORDER_MUTED,
                    None,
                    "running".to_string(),
                ),
                "failed" => {
                    let phrase = match exit_code {
                        Some(code) => format!("failed (exit {code})"),
                        None => "failed".to_string(),
                    };
                    (
                        theme::ERROR,
                        "✗",
                        theme::ERROR,
                        theme::surface(palette.tool_error_bg),
                        phrase,
                    )
                }
                "timed_out" => (
                    theme::WARNING,
                    "⚠",
                    theme::WARNING,
                    None,
                    "timed out".to_string(),
                ),
                "cancelled" => (
                    theme::WARNING,
                    "⊘",
                    theme::BORDER_MUTED,
                    None,
                    "cancelled".to_string(),
                ),
                other => (theme::WARNING, "⚠", theme::WARNING, None, other.to_string()),
            };
            let title_desc = if description.is_empty() {
                command.as_str()
            } else {
                description.as_str()
            };
            let mut frame = ToolFrame::open_styled(
                out,
                width,
                Line::from(vec![
                    Span::styled(format!("{icon} "), Style::default().fg(color)),
                    Span::styled(
                        format!("job {title_desc} — {status_phrase}"),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                ]),
                border,
                bg,
            );
            if !command.is_empty() {
                for line in format!("$ {command}").lines() {
                    frame.row(Line::from(Span::styled(
                        line.to_owned(),
                        Style::default().fg(theme::BASH_MODE),
                    )));
                }
            }
            if is_failed {
                let (hidden, lines) = error_tail_lines(output, expand_tools);
                if hidden > 0 {
                    frame.row(Line::from(earlier_lines_hint(hidden)));
                }
                if lines.is_empty() {
                    frame.row(Line::from(Span::styled("(no output)", dim_style)));
                } else {
                    for line in lines {
                        frame.row(Line::from(Span::styled(
                            line.to_owned(),
                            Style::default().fg(theme::ERROR),
                        )));
                    }
                }
            } else if expand_tools {
                if output.trim().is_empty() {
                    frame.row(Line::from(Span::styled("(no output)", dim_style)));
                } else {
                    for line in output.lines() {
                        frame.row(Line::from(Span::styled(
                            line.to_owned(),
                            Style::default().fg(theme::TOOL_OUTPUT),
                        )));
                    }
                }
            } else {
                let non_empty: Vec<&str> = output
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .collect();
                let hidden = non_empty.len().saturating_sub(JOB_PREVIEW_LINES);
                if hidden > 0 {
                    frame.row(Line::from(earlier_lines_hint(hidden)));
                }
                for line in non_empty.iter().skip(hidden) {
                    frame.row(Line::from(Span::styled(
                        (*line).to_owned(),
                        Style::default().fg(theme::TOOL_OUTPUT),
                    )));
                }
            }
            let handle = if short_id.is_empty() {
                id.as_str()
            } else {
                short_id.as_str()
            };
            let mut meta = Vec::new();
            if let Some(stat) = summary.as_deref().filter(|s| !s.is_empty() && *s != "done") {
                meta.push(stat.to_string());
            }
            meta.push(format_duration_ms(*elapsed_ms));
            if let Some(code) = exit_code {
                meta.push(format!("exit {code}"));
            }
            meta.push(format!("/tasks {handle}"));
            frame.row(Line::from(Span::styled(meta.join(" · "), dim_style)));
            frame.close();
            out.push(Line::default());
        }
        Item::Notice { text, tone } => {
            let (glyph, glyph_c, text_c) = match tone {
                NoticeTone::Calm => ("⊙ ", theme::ACCENT, theme::MUTED),
                NoticeTone::Warn => ("⟳ ", theme::WARNING, theme::WARNING),
            };
            out.push(Line::from(vec![
                Span::styled(glyph.to_string(), Style::default().fg(glyph_c)),
                Span::styled(text.clone(), Style::default().fg(text_c)),
            ]));
        }
        Item::Context(est) => {
            // Colored %-of-window header (same thresholds as the footer), then a
            // muted headroom line and the chars/4 per-category estimate rows.
            out.push(Line::from(vec![
                Span::styled("◈ ".to_string(), Style::default().fg(theme::ACCENT)),
                Span::styled(
                    "context ".to_string(),
                    Style::default()
                        .fg(theme::TEXT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        "{}%/{} used",
                        est.percent,
                        compact_count(est.context_window)
                    ),
                    Style::default().fg(pct_color(est.percent)),
                ),
            ]));
            out.push(Line::from(Span::styled(
                meter_bar(est.percent),
                Style::default().fg(pct_color(est.percent)),
            )));
            out.push(Line::from(Span::styled(
                format!("  ~{} tokens free", compact_count(est.headroom)),
                Style::default()
                    .fg(theme::MUTED)
                    .add_modifier(Modifier::DIM),
            )));
            out.push(Line::from(Span::styled(
                format!(
                    "  estimated from transcript (~{} tok):",
                    compact_count(est.total)
                ),
                Style::default()
                    .fg(theme::MUTED)
                    .add_modifier(Modifier::DIM),
            )));
            // Per-category rows: 4 distinct colors for user, assistant, thinking, tool.
            for (label, v, color) in [
                ("user", est.user, theme::BLUE),
                ("assistant", est.assistant, theme::GREEN),
                ("thinking", est.thinking, theme::VIOLET),
                ("tool output", est.tool, theme::CYAN),
            ] {
                let filled = if est.total > 0 {
                    ((v as usize * 8) / est.total as usize).min(8)
                } else {
                    0
                };
                let filled = if v > 0 { filled.max(1) } else { 0 };
                out.push(Line::from(vec![
                    Span::styled(format!("    {label:<12}"), Style::default().fg(color)),
                    Span::styled(
                        format!("{:>6} tok  ", compact_count(v)),
                        Style::default()
                            .fg(theme::MUTED)
                            .add_modifier(Modifier::DIM),
                    ),
                    Span::styled("█".repeat(filled), Style::default().fg(color)),
                ]));
            }
        }
        Item::Plan {
            title,
            lines,
            edited,
        } => {
            let plan_bg = theme::surface(theme::palette().plan_bg);
            let apply_bg = |mut style: Style| -> Style {
                if let Some(bg) = plan_bg {
                    if style.bg.is_none() {
                        style = style.bg(bg);
                    }
                }
                style
            };
            let violet = apply_bg(Style::default().fg(theme::THINKING_TEXT));
            let mut header = vec![Span::styled("╭ plan".to_string(), violet)];
            if let Some(title) = title {
                header.push(Span::styled(" · ".to_string(), violet));
                header.push(Span::styled(
                    title.clone(),
                    apply_bg(
                        Style::default()
                            .fg(theme::TEXT)
                            .add_modifier(Modifier::BOLD),
                    ),
                ));
            }
            if *edited {
                header.push(Span::styled(
                    " (edited)".to_string(),
                    apply_bg(
                        Style::default()
                            .fg(theme::MUTED)
                            .add_modifier(Modifier::DIM),
                    ),
                ));
            }
            push_shaded_line(out, Line::from(header), plan_bg, width);
            for line in lines {
                let mut spans = vec![Span::styled("│ ".to_string(), violet)];
                for span in &line.spans {
                    let mut s = span.clone();
                    s.style = apply_bg(s.style);
                    spans.push(s);
                }
                push_shaded_line(out, Line::from(spans), plan_bg, width);
            }
            push_shaded_line(
                out,
                Line::from(Span::styled("╰─".to_string(), violet)),
                plan_bg,
                width,
            );
            out.push(Line::default());
        }
        Item::AskReceipt { pairs } => {
            match pairs.as_slice() {
                [] => {
                    out.push(Line::from(vec![
                        Span::styled("◈ ".to_string(), Style::default().fg(theme::ACCENT)),
                        Span::styled("answered".to_string(), Style::default().fg(theme::MUTED)),
                    ]));
                }
                [(header, answer)] => {
                    out.push(Line::from(vec![
                        Span::styled("◈ ".to_string(), Style::default().fg(theme::ACCENT)),
                        Span::styled(header.clone(), Style::default().fg(theme::MUTED)),
                        Span::styled("  →  ".to_string(), Style::default().fg(theme::DARK_GRAY)),
                        Span::styled(
                            answer.clone(),
                            Style::default()
                                .fg(theme::TEXT)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]));
                }
                many => {
                    let max_w = many
                        .iter()
                        .map(|(h, _)| h.width())
                        .max()
                        .unwrap_or(0)
                        .min(24);
                    let mut frame = ToolFrame::open_styled(
                        out,
                        width,
                        Line::from(vec![
                            Span::styled("◈ ".to_string(), Style::default().fg(theme::ACCENT)),
                            Span::styled(
                                format!("answered ({} questions)", many.len()),
                                Style::default()
                                    .fg(theme::TEXT)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ]),
                        theme::BORDER_MUTED,
                        theme::surface(theme::palette().ask_bg),
                    );
                    for (header, answer) in many {
                        let pad = max_w.saturating_sub(header.width());
                        frame.row(Line::from(vec![
                            Span::styled(
                                format!("{header}{}", " ".repeat(pad)),
                                Style::default().fg(theme::MUTED),
                            ),
                            Span::styled(
                                "  →  ".to_string(),
                                Style::default().fg(theme::DARK_GRAY),
                            ),
                            Span::styled(
                                answer.clone(),
                                Style::default()
                                    .fg(theme::TEXT)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ]));
                    }
                    frame.close();
                }
            }
            out.push(Line::default());
        }
    }
}

/// Trim trailing blank logical lines and return `(hidden, visible)` for an error.
fn error_tail_lines(text: &str, expand_tools: bool) -> (usize, Vec<&str>) {
    let mut lines: Vec<&str> = text.lines().collect();
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    if expand_tools || lines.len() <= ERROR_PREVIEW_LINES {
        (0, lines)
    } else {
        let hidden = lines.len() - ERROR_PREVIEW_LINES;
        (hidden, lines.split_off(hidden))
    }
}

/// Muted dim hint shown above a collapsed error tail.
fn earlier_lines_hint(hidden: usize) -> Span<'static> {
    let noun = if hidden == 1 { "line" } else { "lines" };
    Span::styled(
        format!("… {hidden} earlier {noun} (Ctrl-O to expand)"),
        Style::default()
            .fg(theme::MUTED)
            .add_modifier(Modifier::DIM),
    )
}

/// Short human label for a sub-agent's terminal status (notification box).
fn status_label(status: SubagentStatus) -> &'static str {
    match status {
        SubagentStatus::Queued => "queued",
        SubagentStatus::Running => "running",
        SubagentStatus::Completed => "completed",
        SubagentStatus::Steered => "wrapped up",
        SubagentStatus::Aborted => "aborted (turn limit)",
        SubagentStatus::Stopped => "stopped",
        SubagentStatus::Error => "error",
    }
}

fn draw_editor(frame: &mut Frame, app: &App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let boxed = area.width >= 8;
    if boxed {
        let border = Style::default().fg(if app.agent_mode == AgentMode::Plan {
            theme::WARNING
        } else {
            theme::BORDER_MUTED
        });
        for y in area.y..area.bottom() {
            frame.buffer_mut()[(area.x, y)]
                .set_symbol("│")
                .set_style(border);
            frame.buffer_mut()[(area.right() - 1, y)]
                .set_symbol("│")
                .set_style(border);
        }
        frame.render_widget(
            Paragraph::new(Line::styled(
                "❯",
                Style::default()
                    .fg(theme::USER_PROMPT)
                    .add_modifier(Modifier::BOLD),
            )),
            Rect::new(area.x + 2, area.y, 1, 1),
        );
    }
    let area = if boxed {
        Rect {
            x: area.x + 4,
            width: area.width - 6,
            ..area
        }
    } else {
        area
    };
    let width = area.width.max(1) as usize;
    // Word-wrap the logical buffer into visual rows, then map the cursor onto
    // them and scroll vertically so it stays in view.
    let visual = app.editor.visual_lines(width);
    let (cursor_vrow, cursor_vcol) = app.editor.cursor_visual(width);
    let height = area.height as usize;
    // Vertical scroll: keep the cursor's visual row inside the window.
    let top = if cursor_vrow >= height {
        cursor_vrow + 1 - height
    } else {
        0
    };
    let text: Vec<Line> = visual
        .iter()
        .skip(top)
        .take(height)
        .map(|v| Line::from(v.text.clone()))
        .collect();
    frame.render_widget(Paragraph::new(text), area);

    // Place the real terminal cursor (only in Normal mode; the picker owns focus).
    if app.mode.is_normal() {
        let screen_row = cursor_vrow.saturating_sub(top);
        let x = area.x + (cursor_vcol as u16).min(area.width.saturating_sub(1));
        let y = area.y + (screen_row as u16).min(area.height.saturating_sub(1));
        frame.set_cursor_position((x, y));
    }
}

/// Color for the `/context` usage percent: >90 → red, >70 → yellow, else muted.
fn pct_color(pct: u64) -> Color {
    if pct > 90 {
        theme::ERROR
    } else if pct > 70 {
        theme::WARNING
    } else {
        theme::MUTED
    }
}

/// Segmented meter used in the expanded `/context` report.
fn meter_bar(pct: u64) -> String {
    const CELLS: usize = 10;
    let filled = (((pct.min(100) as usize) * CELLS + 50) / 100).min(CELLS);
    (0..CELLS)
        .map(|i| if i < filled { '█' } else { '░' })
        .collect()
}

/// Quiet shortcut hints below the composer.
/// Include only whole hints so narrowing never leaves a dangling key.
fn shortcut_line(app: &App, width: usize) -> Line<'static> {
    let hints: &[(&str, &str)] = match &app.mode {
        Mode::Held(_) => &[("←→", "choose"), ("enter", "confirm"), ("esc", "keep")],
        Mode::ProtocolPicker(_) => &[("1–3", "choose"), ("esc", "back")],
        Mode::ModelPicker => &[("↑↓", "navigate"), ("enter", "choose"), ("esc", "back")],
        Mode::Ledger => &[
            ("↑↓", "navigate"),
            ("f", "failures"),
            ("enter", "recall"),
            ("esc", "back"),
        ],
        Mode::Tasks => &[
            ("↑↓", "select"),
            ("x", "stop"),
            ("enter", "output"),
            ("esc", "close"),
        ],
        Mode::PlanGate(_) => &[
            ("1", "approve"),
            ("2", "edit"),
            ("3", "keep planning"),
            ("esc", "back"),
        ],
        Mode::Ask(_) => &[("enter", "answer"), ("esc", "back")],
        Mode::Normal if app.editor.text().trim_start().starts_with('/') => {
            &[("enter", "command"), ("tab", "complete"), ("esc", "back")]
        }
        Mode::Normal if app.is_compacting() && app.editor.is_empty() => {
            &[("ctrl+c", "cancel"), ("ctrl+o", "details")]
        }
        Mode::Normal if app.is_compacting() => &[
            ("ctrl+c", "cancel"),
            ("enter", "queue"),
            ("ctrl+o", "details"),
        ],
        Mode::Normal if app.is_streaming() && app.editor.is_empty() => &[
            ("ctrl+c", "stop"),
            ("ctrl+o", "details"),
            ("ctrl+b", "background"),
        ],
        Mode::Normal if app.is_streaming() => &[
            ("ctrl+c", "stop"),
            ("enter", "steer"),
            ("ctrl+o", "details"),
        ],
        Mode::Normal if !app.editor.is_empty() => &[
            ("/", "commands"),
            ("@", "files"),
            ("shift+enter", "newline"),
            ("ctrl+d", "delete"),
        ],
        Mode::Normal => &[
            ("/", "commands"),
            ("@", "files"),
            ("shift+enter", "newline"),
            ("ctrl+d", "exit"),
        ],
    };
    let mut spans = Vec::new();
    let mut used = 0;
    for (key, label) in hints {
        let gap = if spans.is_empty() { "  " } else { "  │  " };
        let size = gap.width() + key.width() + label.width() + 1;
        if used + size > width {
            break;
        }
        spans.push(Span::styled(gap, Style::default().fg(theme::BORDER_MUTED)));
        spans.push(Span::styled(
            *key,
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(":{label}"),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ));
        used += size;
    }
    Line::from(spans)
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let width = area.width as usize;
    let mut lines = vec![shortcut_line(app, width)];
    if !app.running_jobs.is_empty() {
        lines.push(jobs_glance_line(&app.running_jobs, width));
    }
    if app.has_active_subagents() {
        lines.push(fleet_glance_line(app));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_command_popup(frame: &mut Frame, app: &App, band: Rect) {
    let matches = app.command_matches(&app.editor.text());
    if matches.is_empty() || band.height == 0 {
        return;
    }
    // Borderless so it stays usable in the small dock band (a 2-row box would
    // leave almost no room for entries). Bottom-aligned just above the editor.
    let h = (matches.len() as u16).min(6).min(band.height);
    let area = Rect {
        x: band.x,
        y: band.y + band.height - h,
        // Full terminal width (matches the rules/footer) so long command help
        // never gets truncated.
        width: band.width,
        height: h,
    };
    let items: Vec<ListItem> = matches
        .iter()
        .map(|(name, help)| {
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("{name:<10}"),
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    (*help).to_string(),
                    Style::default()
                        .fg(theme::MUTED)
                        .add_modifier(Modifier::DIM),
                ),
            ]))
        })
        .collect();
    list_select::render_list(
        frame,
        area,
        items,
        app.cmd_selected.clamped(matches.len()),
        None,
    );
}

/// `@file` autocomplete popup, anchored above the editor.
fn draw_mention_popup(frame: &mut Frame, app: &App, band: Rect) {
    let Some(mention) = &app.mention else {
        return;
    };
    if mention.matches.is_empty() || band.height == 0 {
        return;
    }
    // Borderless (see command popup) — bottom-aligned just above the editor.
    let h = (mention.matches.len() as u16).min(8).min(band.height);
    let area = Rect {
        x: band.x,
        y: band.y + band.height - h,
        width: band.width,
        height: h,
    };
    let items: Vec<ListItem> = mention
        .matches
        .iter()
        .map(|m| {
            let is_dir = m.path.ends_with('/');
            let base = Style::default().fg(if is_dir { theme::ACCENT } else { theme::TEXT });
            // Bold the matched characters so the query is visible in the row.
            let hit = base.add_modifier(Modifier::BOLD);
            ListItem::new(Line::from(list_select::highlight_spans(
                &m.path,
                &m.positions,
                base,
                hit,
            )))
        })
        .collect();
    let selected = mention
        .selected
        .min(mention.matches.len().saturating_sub(1));
    list_select::render_list(frame, area, items, selected, None);
}

fn draw_model_picker(frame: &mut Frame, app: &App, area: Rect) {
    let matches = app.picker_matches();
    let selected = app.model_pick.selected_index(matches.len());
    // On a wide dock, split off a right-hand preview card for the highlighted
    // model; below 60 cols the splitter collapses and the list takes the whole
    // area (narrow host panes render exactly as before M1).
    let (list_area, preview_area) = list_select::split_with_preview(area, 60, 34);

    let items: Vec<ListItem> = matches
        .iter()
        .map(|m| {
            let current = m.id == app.model.id;
            let mark = if current { "● " } else { "  " };
            ListItem::new(Line::from(vec![
                Span::styled(mark.to_string(), Style::default().fg(theme::ACCENT)),
                Span::styled(m.id.clone(), Style::default().fg(Color::Reset)),
                Span::styled(
                    format!("  ({})", m.provider),
                    Style::default()
                        .fg(theme::MUTED)
                        .add_modifier(Modifier::DIM),
                ),
            ]))
        })
        .collect();
    let title = format!(" pick a model — {} ", app.model_pick.query);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .title_bottom(" ↑/↓ select · Enter choose · Esc cancel ");
    list_select::render_list(frame, list_area, items, selected, Some(block));

    if let Some(preview_area) = preview_area {
        if let Some(model) = matches.get(selected) {
            draw_model_preview(frame, preview_area, model, model.id == app.model.id);
        }
    }
}

/// The `/ledger` overlay: a scrollable audit list of this session's finished
/// tool calls ([`App::ledger_matches`] under the current fail-only filter). Each
/// row is a ✓/✗ glyph, the bold tool badge, the call's argument detail (the
/// `format_tool_call` label with its leading tool name stripped, so the name isn't
/// repeated), and any muted result summary. Mirrors [`draw_model_picker`] without
/// the preview split.
/// The plan-gate chooser (mockup §5, relabeled honestly — autonomy presets
/// graft on when approvals land). Compact and bottom-aligned: the plan itself
/// is already in scrollback as the violet card; this band only carries the
/// decision. Two rows — `◇ plan ready · {title}` + the numbered options.
fn draw_plan_gate(frame: &mut Frame, plan: &PendingPlan, area: Rect) {
    if area.height == 0 {
        return;
    }
    let width = area.width as usize;
    let mut rows: Vec<Line<'static>> = Vec::new();

    let mut header = vec![Span::styled(
        "  ◇ plan ready".to_string(),
        Style::default().fg(theme::THINKING_TEXT),
    )];
    if let Some(title) = &plan.title {
        header.push(Span::styled(
            " · ".to_string(),
            Style::default().fg(theme::DIM),
        ));
        header.push(Span::styled(
            title.clone(),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if plan.edited {
        header.push(Span::styled(
            " (edited)".to_string(),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ));
    }
    rows.push(Line::from(truncate_spans(header, width)));

    let key = |k: &str| {
        Span::styled(
            k.to_string(),
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        )
    };
    let label = |t: &str| Span::styled(t.to_string(), Style::default().fg(theme::TEXT));
    let options = vec![
        Span::raw("  "),
        key("[1]"),
        label(" approve & build"),
        Span::raw("   "),
        key("[2]"),
        label(" edit in $EDITOR (ctrl+g)"),
        Span::raw("   "),
        key("[3]"),
        label(" keep planning"),
        Span::raw("   "),
        Span::styled(
            "esc".to_string(),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ),
        Span::styled(
            " dismiss".to_string(),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ),
    ];
    rows.push(Line::from(truncate_spans(options, width)));

    // Bottom-align inside the dock-above-footer region (command-popup
    // convention: hug the footer, leave the space above blank).
    let h = (rows.len() as u16).min(area.height);
    let band = Rect {
        x: area.x,
        y: area.y + area.height - h,
        width: area.width,
        height: h,
    };
    frame.render_widget(Paragraph::new(rows), band);
}

/// Render the `ask_user` panel (`Mode::Ask`) inside a rounded card.
fn draw_ask_panel(frame: &mut Frame, state: &AskState, area: Rect) {
    if area.is_empty() {
        return;
    }
    let q = &state.args.questions[state.q];
    let danger = q.danger();
    let palette = theme::palette();
    let card_bg = theme::surface(if danger {
        palette.ask_danger_bg
    } else {
        palette.ask_bg
    });
    let border_color = if danger { theme::RED } else { theme::YELLOW };

    if area.width >= 4 && area.height >= 3 {
        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_color));
        let mut inner_style = Style::default();
        if let Some(bg) = card_bg {
            block = block.style(Style::default().bg(bg));
            inner_style = inner_style.bg(bg);
        }
        let inner = block.inner(area);
        let rows = ask_panel_rows(state, inner.width as usize, inner.height as usize);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        frame.render_widget(Paragraph::new(rows).style(inner_style), inner);
    } else {
        let rows = ask_panel_rows(state, area.width as usize, area.height as usize);
        let mut para = Paragraph::new(rows);
        if let Some(bg) = card_bg {
            para = para.style(Style::default().bg(bg));
        }
        frame.render_widget(para, area);
    }
}

/// Apply a background tint to every line in `lines`, padding to `width`.
fn tint_lines(lines: &mut [Line<'static>], bg: Option<Color>, width: usize) {
    let Some(bg) = bg else {
        return;
    };
    for line in lines {
        for span in &mut line.spans {
            span.style = span.style.bg(bg);
        }
        if width > 0 {
            let pad = width.saturating_sub(line.width());
            if pad > 0 {
                line.spans
                    .push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
            }
        }
    }
}

/// Share the ask's wrapped row construction with dock measurement so long
/// questions and option details request room only while the modal is visible.
fn ask_panel_rows(state: &AskState, width: usize, height: usize) -> Vec<Line<'static>> {
    use sawyer_tools::ask_user::ResolvedAskKind;
    if height == 0 || width == 0 {
        return Vec::new();
    }
    let q = &state.args.questions[state.q];
    let item = &state.items[state.q];
    let danger = q.danger();
    let accent = if danger { theme::RED } else { theme::YELLOW };
    let selected_bg = theme::surface(theme::palette().selected_bg);

    let dim = |t: &str| {
        Span::styled(
            t.to_string(),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        )
    };
    let key = |k: &str| {
        Span::styled(
            k.to_string(),
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        )
    };

    let usable = height.max(1);
    let mut rows: Vec<Line<'static>> = Vec::new();

    // Batch stepper bar when there is more than one question.
    if state.args.questions.len() > 1 {
        let mut steps: Vec<Span<'static>> = vec![Span::raw("  ")];
        for (i, bq) in state.args.questions.iter().enumerate() {
            if i > 0 {
                steps.push(Span::raw("  "));
            }
            let label = bq.header.as_deref().unwrap_or(bq.id.as_str());
            let num = i + 1;
            if i == state.q {
                let step_color = if bq.danger() {
                    theme::RED
                } else {
                    theme::YELLOW
                };
                steps.push(Span::styled(
                    format!("[● {num}. {label}] current"),
                    Style::default().fg(step_color).add_modifier(Modifier::BOLD),
                ));
            } else if state.question_answered(i) {
                steps.push(Span::styled(
                    format!("✓ {num}. {label} answered"),
                    Style::default().fg(theme::SUCCESS),
                ));
            } else {
                steps.push(Span::styled(
                    format!("○ {num}. {label} pending"),
                    Style::default().fg(theme::DARK_GRAY),
                ));
            }
        }
        rows.extend(wrap_spans(steps, width));
    }

    // Header: danger warning or ask marker + optional reason.
    let title_text = if danger {
        "  ⚠ confirmation required"
    } else {
        "  ◈ sawyer needs you"
    };
    let mut header = vec![Span::styled(
        title_text.to_string(),
        Style::default().fg(accent).add_modifier(Modifier::BOLD),
    )];
    if let Some(reason) = &state.args.reason {
        header.push(Span::styled(
            format!("  — {reason}"),
            Style::default().fg(theme::DIM),
        ));
    }
    rows.extend(wrap_spans(header, width));

    // The prompt — wrapped so the whole question is readable.
    rows.extend(wrap_spans(
        vec![Span::styled(
            format!("  {}", q.prompt),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        )],
        width,
    ));

    let is_multi = matches!(q.kind, ResolvedAskKind::Multi { .. });
    let is_text = matches!(q.kind, ResolvedAskKind::Text);
    let confirm_token = q.confirm_token();
    let show_custom_row = q.can_edit_text() && confirm_token.is_none() && !is_text;
    let show_text = !show_custom_row
        && (item.editing || is_text || confirm_token.is_some() || !item.text.is_empty());

    // Render each option to its wrapped line block up front (label + always-on
    // detail) so windowing measures real wrapped heights.
    let option_blocks: Vec<Vec<Line<'static>>> = q
        .options()
        .iter()
        .enumerate()
        .map(|(i, opt)| {
            let focused = i == item.cursor && !item.editing;
            let chosen = item.chosen.contains(&i);
            let marker = if is_multi {
                if chosen {
                    "[x]"
                } else {
                    "[ ]"
                }
            } else if chosen {
                "(●)"
            } else {
                "( )"
            };
            let pointer = if focused { "❯ " } else { "  " };
            let mut spans = vec![
                Span::styled(format!("  {pointer}"), Style::default().fg(theme::ACCENT)),
                Span::styled(
                    format!("{marker} "),
                    Style::default().fg(if chosen { theme::ACCENT } else { theme::MUTED }),
                ),
                Span::styled(
                    opt.label.clone(),
                    Style::default().fg(theme::TEXT).add_modifier(if focused {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
                ),
            ];
            if focused {
                spans.push(Span::styled(
                    "  focused",
                    Style::default().fg(theme::ACCENT),
                ));
            }
            if chosen {
                spans.push(Span::styled(
                    "  selected",
                    Style::default().fg(theme::ACCENT),
                ));
            }
            if opt.recommended {
                spans.push(Span::styled(
                    "  ★ recommended".to_string(),
                    Style::default().fg(theme::YELLOW),
                ));
            }
            if let Some(hint) = &opt.hint {
                spans.push(Span::styled(
                    format!("  {hint}"),
                    Style::default().fg(theme::DIM),
                ));
            }
            let mut block = wrap_spans(spans, width);
            if let Some(detail) = &opt.detail {
                let color = if focused { theme::MUTED } else { theme::DIM };
                block.extend(wrap_spans(
                    vec![Span::styled(
                        format!("        {detail}"),
                        Style::default().fg(color),
                    )],
                    width,
                ));
            }
            if focused {
                tint_lines(&mut block, selected_bg, width);
            }
            block
        })
        .collect();

    let extra_fixed = usize::from(show_custom_row) + usize::from(show_text) + 1;
    let opt_budget = usable.saturating_sub(rows.len() + extra_fixed);
    let heights: Vec<usize> = option_blocks.iter().map(Vec::len).collect();
    let (start, end) = window_options(&heights, item.cursor, opt_budget);

    for block in option_blocks.into_iter().take(end).skip(start) {
        rows.extend(block);
    }

    // Explicit custom-answer row when freeform text is allowed on choice questions.
    if show_custom_row {
        let has_custom = !item.text.trim().is_empty();
        let marker = if is_multi {
            if has_custom {
                "[x]"
            } else {
                "[ ]"
            }
        } else if has_custom {
            "(●)"
        } else {
            "( )"
        };
        let pointer = if item.editing { "❯ " } else { "  " };
        let mut custom_spans = vec![
            Span::styled(format!("  {pointer}"), Style::default().fg(theme::ACCENT)),
            Span::styled(
                format!("{marker} "),
                Style::default().fg(if has_custom || item.editing {
                    theme::ACCENT
                } else {
                    theme::MUTED
                }),
            ),
        ];
        if item.editing {
            custom_spans.push(Span::styled(
                format!("Editing custom answer: {}█", item.text),
                Style::default()
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD),
            ));
        } else if has_custom {
            custom_spans.push(Span::styled(
                format!("Custom answer: {}", item.text),
                Style::default().fg(theme::TEXT),
            ));
            custom_spans.push(Span::styled(
                " [e]".to_string(),
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            custom_spans.push(Span::styled(
                "Type a custom answer… ".to_string(),
                Style::default()
                    .fg(theme::MUTED)
                    .add_modifier(Modifier::DIM),
            ));
            custom_spans.push(Span::styled(
                "[e]".to_string(),
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        let mut custom_lines = wrap_spans(custom_spans, width);
        if item.editing {
            tint_lines(&mut custom_lines, selected_bg, width);
        }
        rows.extend(custom_lines);
    }

    // Free-form / text / confirm-token buffer.
    if show_text {
        let caret = if item.editing { "█" } else { "" };
        let mut field_spans = Vec::new();
        if let Some(token) = confirm_token {
            field_spans.push(Span::styled(
                "  token › ".to_string(),
                Style::default()
                    .fg(if danger { theme::RED } else { theme::MUTED })
                    .add_modifier(Modifier::BOLD),
            ));
            if item.text.is_empty() && !item.editing {
                field_spans.push(Span::styled(
                    format!("type \"{token}\" "),
                    Style::default()
                        .fg(theme::MUTED)
                        .add_modifier(Modifier::DIM),
                ));
                field_spans.push(Span::styled(
                    "[e]".to_string(),
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                field_spans.push(Span::styled(
                    format!("{}{caret}", item.text),
                    Style::default().fg(theme::TEXT),
                ));
                if item.text.trim() == token {
                    field_spans.push(Span::styled(
                        "  ✓ matches".to_string(),
                        Style::default()
                            .fg(theme::SUCCESS)
                            .add_modifier(Modifier::BOLD),
                    ));
                }
            }
        } else {
            let field_label = if is_text { "  › " } else { "  or › " };
            field_spans.push(Span::styled(
                field_label.to_string(),
                Style::default()
                    .fg(theme::MUTED)
                    .add_modifier(Modifier::DIM),
            ));
            field_spans.push(Span::styled(
                format!("{}{caret}", item.text),
                Style::default().fg(theme::TEXT),
            ));
        }
        rows.extend(wrap_spans(field_spans, width));
    }

    // Footer key hints.
    let submit_label = if state.q + 1 < state.args.questions.len() {
        " next"
    } else if state.is_complete() {
        " submit"
    } else {
        " (answer all to submit)"
    };
    let mut hints = vec![Span::raw("  ")];
    match &q.kind {
        ResolvedAskKind::Text => {
            hints.push(key("type"));
            hints.push(dim("   "));
            hints.push(key("enter"));
            hints.push(dim(submit_label));
        }
        ResolvedAskKind::Multi { .. } => {
            hints.push(key("↑↓"));
            hints.push(dim(" move"));
            hints.push(dim("   "));
            hints.push(key("enter"));
            hints.push(dim(" toggle"));
            hints.push(dim("   "));
            hints.push(key("tab"));
            hints.push(dim(submit_label));
        }
        ResolvedAskKind::Single { .. } | ResolvedAskKind::Confirm { .. } => {
            hints.push(key("↑↓"));
            hints.push(dim(" choose"));
            hints.push(dim("   "));
            hints.push(key("enter"));
            hints.push(dim(submit_label));
        }
    }
    if q.can_edit_text() {
        hints.push(dim("   "));
        hints.push(key("e"));
        hints.push(dim(" type"));
    }
    if start > 0 || end < heights.len() {
        let mut note = String::from("   ");
        if start > 0 {
            note.push_str(&format!("↑{start} "));
        }
        if end < heights.len() {
            note.push_str(&format!("↓{} ", heights.len() - end));
        }
        note.push_str("more");
        hints.push(Span::styled(note, Style::default().fg(theme::DIM)));
    }
    hints.push(dim("   "));
    hints.push(key("esc"));
    hints.push(dim(" dismiss"));
    rows.extend(wrap_spans(hints, width));

    rows.truncate(usable);
    rows
}

/// Choose the run of options `[start, end)` to show so option `cursor` stays
/// visible within `budget` rows, growing outward from the cursor. Option-
/// granular so a label+detail block is never split at the window edge.
/// `heights[i]` is option i's rendered row count.
fn window_options(heights: &[usize], cursor: usize, budget: usize) -> (usize, usize) {
    let n = heights.len();
    if n == 0 || budget == 0 {
        return (0, 0);
    }
    let cursor = cursor.min(n - 1);
    let mut used = heights[cursor];
    let mut start = cursor;
    let mut end = cursor + 1;
    loop {
        let mut grew = false;
        if start > 0 && used + heights[start - 1] <= budget {
            start -= 1;
            used += heights[start];
            grew = true;
        }
        if end < n && used + heights[end] <= budget {
            used += heights[end];
            end += 1;
            grew = true;
        }
        if !grew {
            break;
        }
    }
    (start, end)
}

fn draw_ledger(frame: &mut Frame, app: &App, area: Rect) {
    let entries: Vec<&LedgerEntry> = app.ledger_matches();
    let selected = app.ledger_selected.clamped(entries.len());
    let items: Vec<ListItem> = entries
        .iter()
        .map(|e| {
            let (glyph, glyph_color) = if e.is_error {
                ("✗ failed ", theme::ERROR)
            } else {
                ("✓ ", theme::SUCCESS)
            };
            // `format_tool_call` prefixes the tool name; strip it so the badge
            // isn't echoed in the detail (empty when the call had no args).
            let detail = e
                .label
                .strip_prefix(&e.tool_name)
                .map(str::trim_start)
                .unwrap_or(e.label.as_str());
            let mut spans = vec![
                Span::styled(glyph.to_string(), Style::default().fg(glyph_color)),
                Span::styled(e.tool_name.clone(), tool_name_style()),
                Span::styled(format!(" {detail}"), Style::default().fg(theme::TEXT)),
            ];
            if let Some(s) = &e.summary {
                spans.push(Span::styled(
                    format!("  {s}"),
                    Style::default()
                        .fg(theme::MUTED)
                        .add_modifier(Modifier::DIM),
                ));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let filter = if app.ledger_fail_only {
        "failures only"
    } else {
        "all"
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" tool ledger — {} ({filter}) ", entries.len()))
        .title_bottom(" ↑/↓ select · f filter · Enter copy · Esc close ");
    list_select::render_list(frame, area, items, selected, Some(block));
}

/// Draw the interactive `/tasks` workbench showing only running shell jobs and active sub-agents.
fn draw_tasks_workbench(frame: &mut Frame, app: &App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let tasks = app.active_tasks();
    let selected = app.tasks_selected.clamped(tasks.len());
    let (list_area, preview_area) = list_select::split_with_preview(area, 60, 44);
    let inner_list_w = list_area.width.saturating_sub(4) as usize;
    let dim = Style::default()
        .fg(theme::MUTED)
        .add_modifier(Modifier::DIM);

    let items: Vec<ListItem> = if tasks.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "No running tasks",
            dim,
        )))]
    } else {
        tasks
            .iter()
            .map(|task| match task {
                ActiveTask::Job(job) => {
                    let elapsed = job.started_at.elapsed().as_secs_f64();
                    let spin = braille_glyph(elapsed);
                    let handle = if job.short_id.is_empty() {
                        job.id.as_str()
                    } else {
                        job.short_id.as_str()
                    };
                    let right = format!("{}s", elapsed as u64);
                    let prefix = vec![
                        Span::styled(
                            format!("{spin} "),
                            Style::default()
                                .fg(theme::ACCENT)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("{handle} "), Style::default().fg(theme::CYAN)),
                    ];
                    let desc_budget = inner_list_w
                        .saturating_sub(spans_width(&prefix) + right.width() + 2)
                        .max(4);
                    let desc = truncate_text(&job.description, desc_budget);
                    let used = spans_width(&prefix) + desc.width() + right.width();
                    let gap = inner_list_w.saturating_sub(used).max(1);
                    let mut spans = prefix;
                    spans.push(Span::styled(desc, Style::default().fg(theme::TEXT)));
                    spans.push(Span::raw(" ".repeat(gap)));
                    spans.push(Span::styled(right, dim));
                    ListItem::new(Line::from(truncate_spans(spans, inner_list_w.max(1))))
                }
                ActiveTask::Subagent(agent) => {
                    let elapsed = agent.started_at.elapsed().as_secs_f64();
                    let glyph = if matches!(agent.status, SubagentStatus::Queued) {
                        "○"
                    } else {
                        braille_glyph(elapsed)
                    };
                    let right = format!("↻{} · {}s", agent.turns, elapsed as u64);
                    let prefix = vec![
                        Span::styled(
                            format!("{glyph} "),
                            Style::default()
                                .fg(theme::VIOLET)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("{} ", agent.display_name),
                            Style::default().fg(theme::VIOLET),
                        ),
                    ];
                    let desc_source = if agent.description.is_empty() {
                        agent.agent_type.as_str()
                    } else {
                        agent.description.as_str()
                    };
                    let desc_budget = inner_list_w
                        .saturating_sub(spans_width(&prefix) + right.width() + 2)
                        .max(4);
                    let desc = truncate_text(desc_source, desc_budget);
                    let used = spans_width(&prefix) + desc.width() + right.width();
                    let gap = inner_list_w.saturating_sub(used).max(1);
                    let mut spans = prefix;
                    spans.push(Span::styled(desc, Style::default().fg(theme::TEXT)));
                    spans.push(Span::raw(" ".repeat(gap)));
                    spans.push(Span::styled(right, dim));
                    ListItem::new(Line::from(truncate_spans(spans, inner_list_w.max(1))))
                }
            })
            .collect()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::BORDER_MUTED))
        .title(format!(" tasks — {} running ", tasks.len()))
        .title_bottom(" ↑/↓ select · x stop · Enter output · Esc close ");
    let highlight = match theme::surface(theme::palette().selected_bg) {
        Some(bg) => list_select::HighlightStyle {
            style: Style::default().bg(bg).add_modifier(Modifier::BOLD),
            symbol: Some("› "),
        },
        None => list_select::HighlightStyle {
            style: Style::default().add_modifier(Modifier::REVERSED),
            symbol: Some("› "),
        },
    };
    list_select::render_list_styled(frame, list_area, items, selected, Some(block), highlight);

    if let Some(preview_area) = preview_area {
        if let Some(task) = tasks.get(selected) {
            draw_task_preview(frame, preview_area, task);
        }
    }
}

fn draw_task_preview(frame: &mut Frame, area: Rect, task: &ActiveTask<'_>) {
    let inner_w = area.width.saturating_sub(2) as usize;
    let inner_h = area.height.saturating_sub(2) as usize;
    let dim = Style::default()
        .fg(theme::MUTED)
        .add_modifier(Modifier::DIM);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let title = match task {
        ActiveTask::Job(job) => {
            let handle = if job.short_id.is_empty() {
                job.id.as_str()
            } else {
                job.short_id.as_str()
            };
            lines.push(Line::from(truncate_spans(
                vec![Span::styled(
                    job.description.clone(),
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                )],
                inner_w,
            )));
            lines.push(Line::from(truncate_spans(
                vec![Span::styled(
                    format!("$ {}", job.command),
                    Style::default().fg(theme::BASH_MODE),
                )],
                inner_w,
            )));
            lines.push(Line::from(truncate_spans(
                vec![
                    Span::styled("status: ", dim),
                    Span::styled(
                        "running",
                        Style::default()
                            .fg(theme::ACCENT)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!(" · {}s", job.started_at.elapsed().as_secs()), dim),
                ],
                inner_w,
            )));
            lines.push(Line::from(Span::styled(
                "─".repeat(inner_w),
                Style::default().fg(theme::BORDER_MUTED),
            )));
            let tail_budget = inner_h.saturating_sub(lines.len());
            if tail_budget > 0 {
                let raw_lines: Vec<&str> = job
                    .output_tail
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .collect();
                if raw_lines.is_empty() {
                    lines.push(Line::from(Span::styled("(no output yet)", dim)));
                } else {
                    let skip = raw_lines.len().saturating_sub(tail_budget);
                    for row in raw_lines.into_iter().skip(skip) {
                        lines.push(Line::from(truncate_spans(
                            vec![Span::styled(
                                row.to_owned(),
                                Style::default().fg(theme::TOOL_OUTPUT),
                            )],
                            inner_w,
                        )));
                    }
                }
            }
            format!(" {handle} · running ")
        }
        ActiveTask::Subagent(agent) => {
            let desc = if agent.description.is_empty() {
                agent.display_name.clone()
            } else {
                agent.description.clone()
            };
            lines.push(Line::from(truncate_spans(
                vec![Span::styled(
                    desc,
                    Style::default()
                        .fg(theme::VIOLET)
                        .add_modifier(Modifier::BOLD),
                )],
                inner_w,
            )));
            lines.push(Line::from(truncate_spans(
                vec![
                    Span::styled("type: ", dim),
                    Span::styled(agent.agent_type.clone(), Style::default().fg(theme::TEXT)),
                    Span::styled(
                        format!(
                            " · ↻{} · {}t · {} tok · {}s",
                            agent.turns,
                            agent.tool_uses,
                            compact_count(agent.tokens),
                            agent.started_at.elapsed().as_secs()
                        ),
                        dim,
                    ),
                ],
                inner_w,
            )));
            if !agent.active_tools.is_empty() {
                lines.push(Line::from(truncate_spans(
                    vec![
                        Span::styled("tools: ", dim),
                        Span::styled(
                            agent.active_tools.join(", "),
                            Style::default().fg(theme::CYAN),
                        ),
                    ],
                    inner_w,
                )));
            }
            lines.push(Line::from(Span::styled(
                "─".repeat(inner_w),
                Style::default().fg(theme::BORDER_MUTED),
            )));
            lines.push(Line::from(truncate_spans(
                vec![Span::styled("Press Ctrl-A in chat to focus and steer", dim)],
                inner_w,
            )));
            format!(" {} · {} ", agent.display_name, status_label(agent.status))
        }
    };
    let para = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::BORDER_MUTED))
            .title(title)
            .title_bottom(" live output "),
    );
    frame.render_widget(Clear, area);
    frame.render_widget(para, area);
}

fn truncate_text(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_string();
    }
    let budget = max_width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > budget {
            break;
        }
        used += cw;
        out.push(ch);
    }
    out.push('…');
    out
}

fn format_duration_ms(ms: u64) -> String {
    let secs = ms as f64 / 1000.0;
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let total = ms / 1000;
        format!("{}m {}s", total / 60, total % 60)
    }
}

/// A bordered preview card for the highlighted model in the picker's right pane
/// (wide docks only). Renders the model's key facts so the user can compare
/// without leaving the picker: provider/api, context window, max output, and the
/// reasoning/vision/cost capabilities.
fn draw_model_preview(frame: &mut Frame, area: Rect, model: &Model, is_active: bool) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    // Header: the id, marked with the active dot when it's the current model.
    let id = if is_active {
        format!("{} ●", model.id)
    } else {
        model.id.clone()
    };
    lines.push(Line::from(Span::styled(
        id,
        Style::default()
            .fg(theme::ACCENT)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(preview_line(
        None,
        format!("{} · {}", model.provider, model.api),
    ));
    if model.provider == "chatgpt" && model.base_url == "https://api.openai.com" {
        lines.push(preview_line(None, "Using ChatGPT plan"));
        lines.push(preview_line(
            Some("Manage usage"),
            "https://chatgpt.com/settings/usage",
        ));
    }
    if model.provider == "grok" && model.base_url == "https://cli-chat-proxy.grok.com" {
        lines.push(preview_line(None, "Using Grok subscription"));
        lines.push(preview_line(
            Some("Manage usage"),
            "https://grok.com/?_s=usage",
        ));
    }
    lines.push(preview_line(
        Some("context"),
        format!("{} tokens", compact_count(model.context_window)),
    ));
    lines.push(preview_line(
        Some("max output"),
        compact_count(model.max_tokens),
    ));
    lines.push(preview_line(Some("reasoning"), yes_no(model.reasoning)));
    lines.push(preview_line(
        Some("vision"),
        yes_no(model.input.contains(&Modality::Image)),
    ));
    // Cost is per-million-token; omit it when the catalog carries no pricing.
    if model.cost.input > 0.0 || model.cost.output > 0.0 {
        lines.push(preview_line(
            Some("cost"),
            format!(
                "in ${}/Mtok · out ${}/Mtok",
                model.cost.input, model.cost.output
            ),
        ));
    }
    let para = Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(" model "));
    frame.render_widget(Clear, area);
    frame.render_widget(para, area);
}

/// One `label: value` (or bare `value`) row for a preview card.
fn preview_line(label: Option<&str>, value: impl Into<String>) -> Line<'static> {
    let value = value.into();
    match label {
        None => Line::from(Span::styled(
            value,
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        )),
        Some(label) => Line::from(vec![
            Span::styled(
                format!("{label}: "),
                Style::default()
                    .fg(theme::MUTED)
                    .add_modifier(Modifier::DIM),
            ),
            Span::styled(value, Style::default().fg(theme::TEXT)),
        ]),
    }
}

/// `"yes"`/`"no"` for a boolean capability row.
fn yes_no(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

/// Compact token count: `900`, `1.5k`, `12k`, `1.2M`.
fn compact_count(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else if n < 1_000_000 {
        let k = n as f64 / 1000.0;
        if k < 10.0 {
            format!("{k:.1}k")
        } else {
            format!("{}k", k.round() as u64)
        }
    } else {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    }
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;

fn tool_name_style() -> Style {
    Style::default()
        .fg(theme::TOOL_LABEL)
        .add_modifier(Modifier::BOLD)
}

fn push_tool_label(out: &mut Vec<Line<'static>>, label: &str, width: usize) {
    // `⏺ <name> <args>`: the tool name in cyan reads at a glance, the arg
    // summary stays muted (mockup §3). The label is a single string built
    // by `format_tool_call`; split it at the first space in-view.
    let (name, args) = match label.split_once(' ') {
        Some((n, a)) => (n, a),
        None => (label, ""),
    };
    let mut spans = vec![Span::styled(format!("• {name}"), tool_name_style())];
    if !args.is_empty() {
        spans.push(Span::styled(
            format!(" {args}"),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ));
    }
    push_wrapped(out, Line::from(spans), width);
}

/// The end of the row of a script while the script is not shown.
const SCRIPT_HINT: &str = "(Ctrl-O to read the script)";

/// One child row: a nested call of the tool call in the row above. The row
/// ends with the state of the call as a word, so the state does not depend
/// on a color.
fn push_nested_row(out: &mut Vec<Line<'static>>, call: &NestedRow, last: bool, width: usize) {
    let branch = if last { "  └─ " } else { "  ├─ " };
    let lead = Span::styled(branch, Style::default().fg(theme::DARK_GRAY));
    let mut spans = label_spans(lead, &call.label);
    let color = match call.status {
        NestedStatus::Completed => theme::SUCCESS,
        NestedStatus::Failed | NestedStatus::Unknown => theme::ERROR,
        NestedStatus::Waiting | NestedStatus::Skipped => theme::WARNING,
        NestedStatus::Pending | NestedStatus::Running => theme::DIM,
    };
    spans.push(Span::styled(
        format!("  ·  {}", call.state),
        Style::default().fg(color),
    ));
    // A narrow pane wraps the row. It does not cut the state.
    push_wrapped(out, Line::from(spans), width);
}

/// `lead`, and then a `format_tool_call` label: the name of the tool, and
/// its arguments in a weaker color.
fn label_spans(lead: Span<'static>, label: &str) -> Vec<Span<'static>> {
    let (name, args) = label.split_once(' ').unwrap_or((label, ""));
    let mut spans = vec![lead, Span::styled(name.to_owned(), tool_name_style())];
    if !args.is_empty() {
        spans.push(Span::styled(
            format!(" {args}"),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ));
    }
    spans
}

/// Push one line. A narrow pane wraps the line and does not cut it.
fn push_wrapped(out: &mut Vec<Line<'static>>, line: Line<'static>, width: usize) {
    if width > 0 {
        out.extend(hard_wrap_line(line, width));
    } else {
        out.push(line);
    }
}

fn push_single_line(out: &mut Vec<Line<'static>>, spans: Vec<Span<'static>>, width: usize) {
    out.push(Line::from(if width == 0 {
        spans
    } else {
        truncate_spans(spans, width)
    }));
}

fn pad_shaded_line(mut line: Line<'static>, width: usize) -> Line<'static> {
    if width == 0 {
        return line;
    }
    let Some(bg) = line
        .spans
        .first()
        .and_then(|s| s.style.bg)
        .and_then(theme::surface)
    else {
        return line;
    };
    let pad = width.saturating_sub(line.width());
    if pad > 0 {
        line.spans
            .push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
    }
    line
}

fn push_shaded_line(
    out: &mut Vec<Line<'static>>,
    mut line: Line<'static>,
    bg: Option<Color>,
    width: usize,
) {
    if let Some(bg) = bg {
        if width > 0 {
            let pad = width.saturating_sub(line.width());
            if pad > 0 {
                line.spans
                    .push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
            }
        }
    }
    out.push(line);
}

fn tool_category_glyph(detail: &ToolDetail) -> (&'static str, Color) {
    match detail {
        ToolDetail::Skill { .. } => ("✦ ", theme::SKILL_LABEL),
        ToolDetail::Subagent { .. } => ("◆ ", theme::VIOLET),
        ToolDetail::Bash | ToolDetail::BashBackground => ("$ ", theme::WARNING),
        ToolDetail::Remote => ("⚡ ", theme::BLUE),
        ToolDetail::Read { .. }
        | ToolDetail::Grep
        | ToolDetail::Find
        | ToolDetail::Ls
        | ToolDetail::Plain => ("▸ ", theme::DIM),
    }
}

fn render_tool_body(
    frame: &mut ToolFrame<'_>,
    detail: &ToolDetail,
    output: &str,
    expand_tools: bool,
    is_collapsible: bool,
) {
    let dim_style = Style::default()
        .fg(theme::MUTED)
        .add_modifier(Modifier::DIM);
    match detail {
        ToolDetail::Read {
            path,
            offset,
            highlighted,
        } => {
            render_read_body(frame, path.as_deref(), *offset, output, highlighted);
        }
        ToolDetail::Grep => render_grep_body(frame, output),
        ToolDetail::Ls => render_ls_body(frame, output),
        ToolDetail::Find => render_find_body(frame, output),
        ToolDetail::BashBackground => {
            if !output.trim().is_empty() {
                for line in output.lines() {
                    frame.row(Line::from(Span::styled(line.to_owned(), dim_style)));
                }
            }
        }
        ToolDetail::Bash => {
            if output.trim().is_empty() {
                frame.row(Line::from(Span::styled("(no output)", dim_style)));
            } else {
                for line in output.lines() {
                    frame.row(Line::from(Span::styled(
                        line.to_owned(),
                        Style::default().fg(theme::TOOL_OUTPUT),
                    )));
                }
            }
        }
        ToolDetail::Subagent { rendered } => {
            if output.trim().is_empty() {
                frame.row(Line::from(Span::styled("(no output)", dim_style)));
            } else {
                for line in rendered.get_or_init(|| markdown::render(output)) {
                    frame.row(line.clone());
                }
            }
        }
        ToolDetail::Remote | ToolDetail::Plain | ToolDetail::Skill { .. } => {
            if output.trim().is_empty() && is_collapsible {
                frame.row(Line::from(Span::styled("(no output)", dim_style)));
                return;
            }
            let cap = if expand_tools || is_collapsible {
                usize::MAX
            } else {
                TOOL_OUTPUT_CAP
            };
            let mut lines = output.lines();
            for line in lines.by_ref().take(cap) {
                frame.row(Line::from(Span::styled(
                    line.to_owned(),
                    Style::default().fg(theme::TOOL_OUTPUT),
                )));
            }
            let hidden = lines.count();
            if hidden > 0 {
                frame.row(Line::from(Span::styled(
                    format!("… {hidden} more lines (Ctrl-O to expand)"),
                    dim_style,
                )));
            }
        }
    }
}

fn render_read_body(
    frame: &mut ToolFrame<'_>,
    path: Option<&str>,
    offset: usize,
    output: &str,
    cache: &std::sync::OnceLock<Vec<Line<'static>>>,
) {
    let dim = Style::default()
        .fg(theme::MUTED)
        .add_modifier(Modifier::DIM);
    let trimmed = output.trim();
    if trimmed.is_empty() {
        frame.row(Line::from(Span::styled("(empty file)", dim)));
        return;
    }
    if trimmed.starts_with("Read image file [image/") {
        frame.row(Line::from(Span::styled(trimmed.to_string(), dim)));
        return;
    }
    let (body, notice, _) = split_read_notice(output);
    let highlighted = cache.get_or_init(|| markdown::highlight_code_for_path(path, body));
    let start = offset.max(1);
    let max_line = start.saturating_add(highlighted.len().saturating_sub(1));
    let num_w = max_line.to_string().len().max(2);
    let gutter_style = Style::default().fg(theme::DARK_GRAY);
    for (i, mut line) in highlighted.iter().cloned().enumerate() {
        let line_no = start + i;
        line.spans.insert(
            0,
            Span::styled(format!("{line_no:>num_w$}  "), gutter_style),
        );
        frame.row(line);
    }
    if let Some(note) = notice {
        frame.row(Line::from(Span::styled(note.to_string(), dim)));
    }
}

fn render_grep_body(frame: &mut ToolFrame<'_>, output: &str) {
    let dim = Style::default()
        .fg(theme::MUTED)
        .add_modifier(Modifier::DIM);
    let trimmed = output.trim();
    if trimmed.is_empty() || trimmed == "No matches found." {
        frame.row(Line::from(Span::styled("(no matches)", dim)));
        return;
    }
    let header_style = Style::default()
        .fg(theme::BLUE)
        .add_modifier(Modifier::BOLD);
    let line_num_style = Style::default().fg(theme::YELLOW);
    let ctx_style = Style::default().fg(theme::DARK_GRAY);
    let mut current_file: Option<&str> = None;

    for (raw, parsed) in grep_lines(trimmed) {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if t == "--" {
            frame.row(Line::from(Span::styled("  --", ctx_style)));
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            frame.row(Line::from(Span::styled(t.to_string(), dim)));
            continue;
        }
        if let Some(row) = parsed {
            if current_file != Some(row.file) {
                current_file = Some(row.file);
                frame.row(Line::from(Span::styled(row.file.to_string(), header_style)));
            }
            let mut spans = vec![Span::raw("  ")];
            if row.is_match {
                spans.push(Span::styled(format!("{}:", row.num), line_num_style));
                spans.push(Span::styled(
                    row.content.to_string(),
                    Style::default().fg(theme::TEXT),
                ));
            } else {
                spans.push(Span::styled(
                    format!("{}-{}", row.num, row.content),
                    ctx_style,
                ));
            }
            frame.row(Line::from(spans));
            continue;
        }
        frame.row(Line::from(Span::styled(
            raw.to_string(),
            Style::default().fg(theme::TOOL_OUTPUT),
        )));
    }
}

fn render_ls_body(frame: &mut ToolFrame<'_>, output: &str) {
    let dim = Style::default()
        .fg(theme::MUTED)
        .add_modifier(Modifier::DIM);
    let trimmed = output.trim();
    if trimmed.is_empty() || trimmed == "(empty directory)" {
        frame.row(Line::from(Span::styled("(empty directory)", dim)));
        return;
    }
    let dir_style = Style::default()
        .fg(theme::BLUE)
        .add_modifier(Modifier::BOLD);
    for line in trimmed.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            frame.row(Line::from(Span::styled(t.to_string(), dim)));
        } else if t.ends_with('/') {
            frame.row(Line::from(Span::styled(t.to_string(), dir_style)));
        } else {
            frame.row(Line::from(Span::styled(
                t.to_string(),
                Style::default().fg(theme::TEXT),
            )));
        }
    }
}

fn render_find_body(frame: &mut ToolFrame<'_>, output: &str) {
    let dim = Style::default()
        .fg(theme::MUTED)
        .add_modifier(Modifier::DIM);
    let trimmed = output.trim();
    if trimmed.is_empty() || trimmed == "No matches found." {
        frame.row(Line::from(Span::styled("(no matches)", dim)));
        return;
    }
    let parent_style = Style::default().fg(theme::DARK_GRAY);
    let dir_style = Style::default()
        .fg(theme::BLUE)
        .add_modifier(Modifier::BOLD);
    for line in trimmed.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with("... (") {
            frame.row(Line::from(Span::styled(t.to_string(), dim)));
            continue;
        }
        let is_dir = t.ends_with('/');
        let core = t.strip_suffix('/').unwrap_or(t);
        if let Some((parent, name)) = core.rsplit_once('/') {
            let tail = if is_dir {
                format!("{name}/")
            } else {
                name.to_string()
            };
            frame.row(Line::from(vec![
                Span::styled(format!("{parent}/"), parent_style),
                Span::styled(
                    tail,
                    if is_dir {
                        dir_style
                    } else {
                        Style::default().fg(theme::TEXT)
                    },
                ),
            ]));
        } else {
            frame.row(Line::from(Span::styled(
                t.to_string(),
                if is_dir {
                    dir_style
                } else {
                    Style::default().fg(theme::TEXT)
                },
            )));
        }
    }
}
