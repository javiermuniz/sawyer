//! The interactive launch header and safety warning.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::theme::{self, HeaderPalette};
use super::{sanitize, spans::wrap_spans};
use crate::banner::SAFETY_WARNING_LINES;

// Pixel version of website/public/mark.svg, without the shadow.
const BODY: [&[u8; 16]; 13] = [
    b".OOOOOOOOOOOOOO.",
    b"OYYYYYYYYYYYYYYO",
    b"OYRYYBYYKYYYYYYO",
    b"OYYYYYYYYYYYYYYO",
    b"OKKKKKKKKKKKKKKO",
    b"OKGGKKKKKKKKKKKO",
    b"OKKGGKKKKKKKKOOO",
    b"OKKKGGKKKKKKKO..",
    b"OKKGGKKKKKKOOO..",
    b"OKGGKKWWWKKO....",
    b"OKKKKKKKKOOO....",
    b"OKKKKKKKKO......",
    b".OOOOOOOOO......",
];
const ICON_WIDTH: usize = BODY[0].len() + 1;
const PAD: &str = "  ";
const GAP: &str = "    ";
const WIDE_WIDTH: usize = PAD.len() + ICON_WIDTH + GAP.len() + 26;

fn half_block(top: Option<Color>, bottom: Option<Color>) -> Span<'static> {
    let (glyph, fg, bg) = match (top, bottom) {
        (None, None) => (" ", Color::Reset, Color::Reset),
        (Some(t), None) => ("▀", t, Color::Reset),
        (None, Some(b)) => ("▄", b, Color::Reset),
        (Some(t), Some(b)) if t == b => ("█", t, Color::Reset),
        (Some(t), Some(b)) => ("▀", t, b),
    };
    Span::styled(glyph, Style::default().fg(fg).bg(bg))
}

fn icon(palette: &HeaderPalette) -> Vec<Line<'static>> {
    let mut pixels = [[None; ICON_WIDTH]; BODY.len() + 1];
    for (y, row) in BODY.iter().enumerate() {
        for (x, pixel) in row.iter().enumerate() {
            let color = match pixel {
                b'O' => palette.outline,
                b'B' => palette.cobalt,
                b'K' => palette.screen,
                b'Y' => palette.bar,
                b'R' => palette.red,
                b'G' => palette.prompt,
                b'W' => palette.cursor,
                _ => continue,
            };
            // Each body row covers any shadow from the preceding row.
            pixels[y][x] = Some(color);
            pixels[y + 1][x + 1] = Some(palette.cobalt);
        }
    }
    pixels
        .chunks_exact(2)
        .map(|pair| Line::from_iter((0..ICON_WIDTH).map(|x| half_block(pair[0][x], pair[1][x]))))
        .collect()
}

pub struct Header {
    pub source: String,
    pub model: String,
    pub directory: String,
    pub update_notice: Option<String>,
}

impl Header {
    pub fn render(&self, width: usize, palette: &HeaderPalette, out: &mut Vec<Line<'static>>) {
        if width == 0 {
            return;
        }
        let title = Style::default()
            .fg(palette.title)
            .add_modifier(Modifier::BOLD);
        let muted = Style::default()
            .fg(theme::MUTED)
            .add_modifier(Modifier::DIM);
        let mut metadata: Vec<(&str, Style)> = vec![
            (concat!("Sawyer ", env!("CARGO_PKG_VERSION")), title),
            (self.source.as_str(), muted),
            (self.model.as_str(), muted),
            (self.directory.as_str(), muted),
        ];
        if let Some(notice) = self.update_notice.as_deref() {
            metadata.push((notice, muted));
        }
        let wide = width >= WIDE_WIDTH;
        let mut rows = if wide {
            icon(palette)
        } else {
            vec![Line::default(); metadata.len()]
        };
        let pad = if width > PAD.len() { PAD } else { "" };
        let start = (rows.len() - metadata.len()) / 2;
        for (row, (text, style)) in rows.iter_mut().skip(start).zip(metadata) {
            if wide {
                row.push_span(GAP);
            }
            let available = width - pad.len() - row.width();
            row.push_span(Span::styled(fit(text, available), style));
        }
        out.push(Line::default());
        for mut row in rows {
            row.spans.insert(0, Span::raw(pad));
            out.push(row);
        }
        out.push(Line::default());
        warning(width, out);
        out.push(Line::default());
    }
}

/// Keep untrusted metadata on one row without splitting a grapheme.
fn fit(text: &str, width: usize) -> String {
    let mut text = sanitize::for_display(text).replace(['\n', '\t'], " ");
    if text.width() > width {
        let mut used = 0;
        for (index, glyph) in text.grapheme_indices(true) {
            used += glyph.width();
            if used >= width {
                text.truncate(index);
                text.push('…');
                break;
            }
        }
    }
    text
}

fn warning(width: usize, out: &mut Vec<Line<'static>>) {
    // Drop the inset, then the prefix, if they leave no room for text.
    let pad = if width > 4 { PAD } else { "" };
    let (first, rest) = if width > 2 { ("⚠ ", "  ") } else { ("", "") };
    let style = Style::default()
        .fg(theme::WARNING)
        .add_modifier(Modifier::DIM);
    let body = vec![Span::raw(SAFETY_WARNING_LINES.join(" "))];
    let rows = wrap_spans(body, width - pad.len() - first.width());
    for (i, row) in rows.into_iter().enumerate() {
        let prefix = if i == 0 { first } else { rest };
        out.push(Line::styled(format!("{pad}{prefix}{row}"), style));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_optional_update_notice_in_header() {
        let palette = &theme::palette().header;
        let header = Header {
            source: "local".into(),
            model: "fixture".into(),
            directory: "/tmp/work".into(),
            update_notice: Some("Update available: v0.3.0 -> v0.3.1 (run sawyer update)".into()),
        };
        let mut lines = Vec::new();
        header.render(100, palette, &mut lines);
        let rendered: String = lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("Update available: v0.3.0 -> v0.3.1 (run sawyer update)"));
    }
}
