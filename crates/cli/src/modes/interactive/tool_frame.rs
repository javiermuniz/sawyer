//! Shared layout for visible tool output. Callers supply the content and its styles.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use super::{spans::hard_wrap_line, theme};

pub(super) struct ToolFrame<'a> {
    out: &'a mut Vec<Line<'static>>,
    width: usize,
    border: Color,
    bg: Option<Color>,
}

impl<'a> ToolFrame<'a> {
    pub(super) fn open(
        out: &'a mut Vec<Line<'static>>,
        width: usize,
        title: Line<'static>,
    ) -> Self {
        Self::open_styled(out, width, title, theme::BORDER_MUTED, None)
    }

    pub(super) fn open_styled(
        out: &'a mut Vec<Line<'static>>,
        width: usize,
        title: Line<'static>,
        border: Color,
        bg: Option<Color>,
    ) -> Self {
        let mut frame = Self {
            out,
            width,
            border,
            bg,
        };
        let style = frame.border_style();
        frame.emit("╭─ ", title, style, false);
        frame
    }

    fn border_style(&self) -> Style {
        let style = Style::default().fg(self.border);
        match self.bg {
            Some(bg) => style.bg(bg),
            None => style,
        }
    }

    pub(super) fn row(&mut self, line: Line<'static>) {
        let style = self.border_style();
        self.emit("│ ", line, style, false);
    }

    pub(super) fn diff_row(&mut self, marker: &str, line: Line<'static>, band: Style) {
        self.emit(&format!("│ {marker}"), line, band, true);
    }

    fn emit(&mut self, gutter: &str, mut line: Line<'static>, style: Style, is_diff: bool) {
        if let Some(bg) = style.bg {
            for span in &mut line.spans {
                if span.style.bg.is_none() {
                    span.style = span.style.bg(bg);
                }
            }
        }
        let mut first = Span::styled(gutter.to_owned(), style);
        // If the gutter leaves no room for wide glyphs, wrap it with the content.
        if self.width != 0 && self.width < first.width() + 2 {
            line.spans.insert(0, first);
            first = Span::raw("");
        }
        let gutter_width = first.width();
        let rows = if self.width == 0 || line.width() <= self.width - gutter_width {
            vec![line]
        } else {
            hard_wrap_line(line, self.width - gutter_width)
        };
        for (index, mut row) in rows.into_iter().enumerate() {
            let pad_style = if is_diff {
                style.bg.map(|_| style)
            } else {
                row.spans
                    .first()
                    .and_then(|s| s.style.bg)
                    .and_then(theme::surface)
                    .or(style.bg)
                    .map(|bg| Style::default().bg(bg))
            };
            if let Some(pad_style) = pad_style {
                if self.width != 0 {
                    let pad = (self.width - gutter_width).saturating_sub(row.width());
                    if pad > 0 {
                        row.spans.push(Span::styled(" ".repeat(pad), pad_style));
                    }
                }
            }
            if gutter_width > 0 {
                let prefix = if index == 0 {
                    first.clone()
                } else {
                    Span::styled(format!("│{}", " ".repeat(gutter_width - 1)), style)
                };
                row.spans.insert(0, prefix);
            }
            self.out.push(row);
        }
    }

    pub(super) fn close(self) {
        let style = self.border_style();
        let cap = if self.width == 1 { "╰" } else { "╰─" };
        let mut spans = vec![Span::styled(cap, style)];
        if self.bg.is_some() && self.width > cap.chars().count() {
            let pad = self.width - cap.chars().count();
            spans.push(Span::styled(" ".repeat(pad), style));
        }
        self.out.push(Line::from(spans));
    }
}
