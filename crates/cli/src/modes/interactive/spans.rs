//! Width-aware `Span` utilities shared by the TUI renderers: display
//! width, truncation, word-wrap, and per-char run coalescing. All
//! Unicode-width-aware so wide glyphs occupy their real cells.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::theme;

/// Display width (in columns) of a span list, Unicode-aware so wide glyphs
/// (e.g. the `⚡` cache badge) are counted as the cells they actually occupy.
pub(crate) fn spans_width(spans: &[Span]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

/// Truncate a span list to `width` display columns (Unicode-aware), appending a
/// dim `…` when anything was cut. Surviving spans keep their styles; the span
/// the cut lands in is split at a char boundary by accumulated display width.
pub(crate) fn truncate_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    if spans_width(&spans) <= width {
        return spans;
    }
    // Reserve one column for the ellipsis.
    let budget = width.saturating_sub(1);
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for span in spans {
        let w = UnicodeWidthStr::width(span.content.as_ref());
        if used + w <= budget {
            used += w;
            out.push(span);
            continue;
        }
        // The cut lands inside this span: keep the prefix that fits.
        let mut acc = String::new();
        for ch in span.content.chars() {
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + cw > budget {
                break;
            }
            used += cw;
            acc.push(ch);
        }
        if !acc.is_empty() {
            out.push(Span::styled(acc, span.style));
        }
        break;
    }
    out.push(Span::styled(
        "…".to_string(),
        Style::default().fg(theme::DIM),
    ));
    out
}

/// Word-wrap a styled span list to `width` display columns across as many lines
/// as it takes, preserving every character's style — never truncates. A word
/// wider than the line is hard-split. Runs of spaces collapse to a single gap,
/// and the first line's leading spaces become a hanging indent on continuation
/// lines so wrapped option/detail text stays visually aligned under its start.
/// Used by the `ask_user` panel, where clipping the question with `…` would make
/// it unreadable.
pub(crate) fn wrap_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    // Flatten to (char, style), carrying each glyph's style through the wrap.
    let flat: Vec<(char, Style)> = spans
        .iter()
        .flat_map(|s| s.content.chars().map(move |c| (c, s.style)))
        .collect();
    if flat.is_empty() {
        return vec![Line::from("")];
    }
    // Leading spaces become a hanging indent (capped so it can't eat the line).
    let lead = flat.iter().take_while(|(c, _)| *c == ' ').count();
    let hang = lead.min(width.saturating_sub(1));

    // Tokenize the post-indent body into words (space runs are separators).
    let mut words: Vec<Vec<(char, Style)>> = Vec::new();
    let mut word: Vec<(char, Style)> = Vec::new();
    for &(c, st) in &flat[lead..] {
        if c == ' ' {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        } else {
            word.push((c, st));
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    if words.is_empty() {
        return vec![Line::from("")];
    }

    let cw = |c: char| UnicodeWidthChar::width(c).unwrap_or(0);
    let indent = |line: &mut Vec<(char, Style)>| {
        line.extend(std::iter::repeat_n((' ', Style::default()), hang));
    };

    let mut lines: Vec<Vec<(char, Style)>> = Vec::new();
    let mut cur: Vec<(char, Style)> = Vec::new();
    indent(&mut cur);
    let mut cur_w = hang;
    let mut has_word = false;

    for w in words {
        let ww: usize = w.iter().map(|(c, _)| cw(*c)).sum();
        // Wrap before this word if it (plus a separating space) would overflow.
        if has_word && cur_w + 1 + ww > width {
            lines.push(std::mem::take(&mut cur));
            indent(&mut cur);
            cur_w = hang;
            has_word = false;
        }
        // A word wider than the whole line: hard-split it across lines.
        if !has_word && hang + ww > width {
            for ch in w {
                let cwid = cw(ch.0);
                if cur_w + cwid > width && cur_w > hang {
                    lines.push(std::mem::take(&mut cur));
                    indent(&mut cur);
                    cur_w = hang;
                }
                cur.push(ch);
                cur_w += cwid;
            }
            has_word = true;
            continue;
        }
        if has_word {
            cur.push((' ', Style::default()));
            cur_w += 1;
        }
        cur.extend(w);
        cur_w += ww;
        has_word = true;
    }
    lines.push(cur);

    lines
        .into_iter()
        .map(|chars| Line::from(coalesce_spans(chars)))
        .collect()
}

/// Collapse a run of `(char, style)` back into the minimal list of styled spans,
/// merging adjacent chars that share a style. The inverse shape of the flatten
/// step in [`wrap_spans`].
pub(crate) fn coalesce_spans(chars: Vec<(char, Style)>) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut buf = String::new();
    let mut cur: Option<Style> = None;
    for (c, st) in chars {
        if cur == Some(st) {
            buf.push(c);
        } else {
            if let Some(s) = cur {
                out.push(Span::styled(std::mem::take(&mut buf), s));
            }
            buf.push(c);
            cur = Some(st);
        }
    }
    if let Some(s) = cur {
        out.push(Span::styled(buf, s));
    }
    out
}

/// Hard-wrap live content without collapsing whitespace (unlike option text).
pub(super) fn hard_wrap_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let mut spans = Vec::new();
    let mut used = 0;
    for span in line.spans {
        let mut run = String::new();
        for glyph in span.content.graphemes(true) {
            let glyph_width = UnicodeWidthStr::width(glyph);
            if used > 0 && used + glyph_width > width {
                if !run.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut run), span.style));
                }
                rows.push(Line::from(std::mem::take(&mut spans)));
                used = 0;
            }
            // A two-cell glyph cannot fit a one-cell pane. Render a visible
            // replacement rather than handing an over-wide row to Paragraph.
            let (glyph, glyph_width) = if glyph_width > width {
                ("�", 1)
            } else {
                (glyph, glyph_width)
            };
            run.push_str(glyph);
            used += glyph_width;
        }
        if !run.is_empty() {
            spans.push(Span::styled(run, span.style));
        }
    }
    rows.push(Line::from(spans));
    rows
}
