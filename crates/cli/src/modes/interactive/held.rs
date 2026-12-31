//! The explicit interactive decision for inputs captured before this open.
use super::{
    app::{Action, App, Mode},
    theme,
};
use crate::held_output::{HeldRows, TerminalText};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use sawyer_agent::composition::{Error, HeldListing};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const CHOICES: [&str; 3] = ["Send", "Drop", "Keep for later"];

/// Cached wrapped byte ranges for the held-inputs dialog body at one width.
#[derive(Default)]
pub struct HeldWrapCache {
    dialog_id: u64,
    width: u16,
    ranges: Vec<Range<usize>>,
}

impl HeldWrapCache {
    fn reflow(&mut self, dialog_id: u64, body: &str, width: u16) -> &[Range<usize>] {
        let width = width.max(1);
        if self.dialog_id == dialog_id && self.width == width {
            return &self.ranges;
        }
        self.dialog_id = dialog_id;
        self.width = width;
        self.ranges.clear();
        let mut start = 0;
        let mut used = 0;
        for (i, glyph) in body.grapheme_indices(true) {
            if glyph == "\n" {
                self.ranges.push(start..i);
                start = i + 1;
                used = 0;
            } else {
                let cells = glyph.width();
                if used > 0 && used + cells > usize::from(width) {
                    self.ranges.push(start..i);
                    start = i;
                    used = 0;
                }
                used += cells;
            }
        }
        self.ranges.push(start..body.len());
        &self.ranges
    }

    /// Return the wrapped row count cached by the most recent draw.
    pub(super) fn row_count(&self) -> usize {
        self.ranges.len()
    }
}

pub struct HeldDialog {
    id: u64,
    body: String,
    first: usize,
    choice: usize,
    error: Option<String>,
    row_count: usize,
}

impl HeldDialog {
    pub(super) fn new(list: &HeldListing, id: u64) -> Self {
        Self {
            id,
            body: TerminalText(HeldRows(list)).to_string(),
            first: 0,
            choice: 2,
            error: None,
            row_count: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn empty(id: u64) -> Self {
        Self {
            id,
            body: String::new(),
            first: 0,
            choice: 2,
            error: None,
            row_count: 0,
        }
    }

    /// Store the latest wrapped row count so scroll keys stay within bounds.
    pub(super) fn sync_row_count(&mut self, rows: usize) {
        self.row_count = rows;
        self.first = self.first.min(rows.saturating_sub(1));
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, cache: &mut HeldWrapCache) {
        let [title, listing, error, choices, hint] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(u16::from(self.error.is_some())),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(format!("Held inputs — selected {}", CHOICES[self.choice])).style(
                Style::default()
                    .fg(theme::WARNING)
                    .add_modifier(Modifier::BOLD),
            ),
            title,
        );
        let ranges = cache.reflow(self.id, &self.body, listing.width);
        let first = self.first.min(ranges.len().saturating_sub(1));
        let rows: Vec<_> = ranges
            .iter()
            .skip(first)
            .take(usize::from(listing.height))
            .map(|range| Line::from(&self.body[range.clone()]))
            .collect();
        frame.render_widget(Paragraph::new(rows), listing);
        if let Some(message) = &self.error {
            frame.render_widget(
                Paragraph::new(format!("Error: {message}"))
                    .style(Style::default().fg(theme::ERROR)),
                error,
            );
        }
        let options: Vec<_> = CHOICES
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let style = if i == self.choice {
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                Span::styled(format!(" {t} "), style)
            })
            .collect();
        frame.render_widget(Paragraph::new(Line::from(options)), choices);
        frame.render_widget(
            Paragraph::new("←/→ choose  Enter confirm  Esc keep  ↑/↓ scroll")
                .style(Style::default().fg(theme::DARK_GRAY)),
            hint,
        );
    }
}

impl App {
    pub(super) fn held_error(&mut self, text: String) {
        if let Mode::Held(panel) = &mut self.mode {
            panel.error = Some(text);
        }
    }

    pub(super) fn on_held_key(&mut self, key: KeyEvent) -> Action {
        let Mode::Held(panel) = &mut self.mode else {
            self.mode = Mode::Normal;
            self.promote_pending_ask();
            return Action::None;
        };
        let last = panel.row_count.saturating_sub(1);
        match key.code {
            KeyCode::Left | KeyCode::BackTab => panel.choice = (panel.choice + 2) % 3,
            KeyCode::Right | KeyCode::Tab => panel.choice = (panel.choice + 1) % 3,
            KeyCode::Up => panel.first = panel.first.saturating_sub(1),
            KeyCode::Down => panel.first = panel.first.saturating_add(1).min(last),
            KeyCode::PageUp => panel.first = panel.first.saturating_sub(8),
            KeyCode::PageDown => panel.first = panel.first.saturating_add(8).min(last),
            KeyCode::Home => panel.first = 0,
            KeyCode::End => panel.first = last,
            KeyCode::Enter if panel.choice == 0 => return Action::SendHeld,
            KeyCode::Enter if panel.choice == 1 => return Action::DropHeld,
            KeyCode::Enter | KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.promote_pending_ask();
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.mode = Mode::Normal;
                self.promote_pending_ask();
            }
            _ => {}
        }
        Action::None
    }
}

pub(super) fn error_text(error: &Error) -> String {
    match error {
        Error::HeldKind => {
            "This session has held mail or a retry that Sawyer cannot send yet.".into()
        }
        Error::Unknown => "Held inputs cannot be dropped while a tool result is unknown.".into(),
        _ => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn held_choice_and_error_are_readable_without_styles() {
        let mut terminal = Terminal::new(TestBackend::new(70, 8)).unwrap();
        let mut cache = HeldWrapCache::default();
        for (choice, label) in CHOICES.iter().enumerate() {
            let dialog = HeldDialog {
                id: 1,
                body: "draft".into(),
                first: 0,
                choice,
                error: Some("Cannot send".into()),
                row_count: 1,
            };
            terminal
                .draw(|frame| dialog.draw(frame, frame.area(), &mut cache))
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains(&format!("selected {label}")));
            assert!(text.contains("Error: Cannot send"));
            assert!(text.contains("Enter confirm"));
        }
    }
}
