//! Resume picker (M11c) — a small synchronous ratatui list to choose a past
//! session to continue. Shown for `--resume` on a terminal.
//!
//! The [`Picker`] reducer (selection + key handling) is unit-tested; the
//! [`pick_session`] render/run shell is not (no TTY in CI).

use std::io::IsTerminal;
use std::path::PathBuf;

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, ListItem, Paragraph, Wrap};
use ratatui::Frame;

use crate::modes::list_select::{self, Selection};
use crate::session::SessionSummary;

/// Selection state over a list of sessions.
struct Picker {
    summaries: Vec<SessionSummary>,
    selected: Selection,
    done: bool,
    chosen: Option<usize>,
}

impl Picker {
    fn new(summaries: Vec<SessionSummary>) -> Self {
        Self {
            summaries,
            selected: Selection::default(),
            done: false,
            chosen: None,
        }
    }

    /// Handle a key: move the selection, choose (Enter), or cancel (Esc/q). No
    /// type-to-filter query, so `j`/`k`/`q` stay navigation keys (never swallowed).
    fn on_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.selected.up(),
            KeyCode::Down | KeyCode::Char('j') => self.selected.down(self.summaries.len()),
            KeyCode::Enter => {
                if !self.summaries.is_empty() {
                    self.chosen = Some(self.selected.clamped(self.summaries.len()));
                }
                self.done = true;
            }
            KeyCode::Esc | KeyCode::Char('q') => self.done = true,
            _ => {}
        }
    }

    fn chosen_path(&self) -> Option<PathBuf> {
        self.chosen
            .and_then(|i| self.summaries.get(i))
            .map(|s| s.path.clone())
    }
}

/// Show the picker and return the chosen session's path, or `None` if cancelled,
/// the list is empty, or stdout is not a terminal.
pub fn pick_session(summaries: Vec<SessionSummary>) -> Option<PathBuf> {
    if summaries.is_empty() || !std::io::stdout().is_terminal() {
        return None;
    }
    let mut terminal = ratatui::init();
    let mut picker = Picker::new(summaries);
    loop {
        let _ = terminal.draw(|frame| draw(frame, &picker));
        match event::read() {
            Ok(Event::Key(key)) => picker.on_key(key),
            Ok(_) => {}
            Err(_) => break,
        }
        if picker.done {
            break;
        }
    }
    ratatui::restore();
    picker.chosen_path()
}

fn draw(frame: &mut Frame, picker: &Picker) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(frame.area());

    let help = Paragraph::new(Line::from(vec![Span::styled(
        "Resume a session — ↑/↓ to move, Enter to open, Esc to cancel",
        Style::default().fg(Color::DarkGray),
    )]));
    frame.render_widget(help, chunks[0]);

    // Split off a preview card on wide terminals; below 60 cols the list takes the
    // whole area (unchanged from before M1).
    let (list_area, preview_area) = list_select::split_with_preview(chunks[1], 60, 40);

    let items: Vec<ListItem> = picker
        .summaries
        .iter()
        .map(|s| {
            let when = s.created_at.chars().take(19).collect::<String>();
            let id: String = s.id.chars().take(8).collect();
            ListItem::new(Line::from(vec![
                Span::styled(format!("{when}  "), Style::default().fg(Color::DarkGray)),
                Span::styled(format!("{id}  "), Style::default().fg(Color::Blue)),
                Span::raw(s.preview.clone()),
            ]))
        })
        .collect();

    let selected = picker.selected.clamped(picker.summaries.len());
    let block = Block::default().borders(Borders::ALL).title(" sessions ");
    list_select::render_list_styled(
        frame,
        list_area,
        items,
        selected,
        Some(block),
        list_select::HighlightStyle {
            style: Style::default().fg(Color::Black).bg(Color::Cyan),
            symbol: Some("› "),
        },
    );

    if let Some(preview_area) = preview_area {
        if let Some(s) = picker.summaries.get(selected) {
            draw_session_preview(frame, preview_area, s);
        }
    }
}

/// Preview card for the highlighted session (wide terminals only): its preview
/// text plus the full id, creation time, and file path. `SessionSummary` exposes
/// only these fields — a message count or branch would need `session::list_sessions`
/// to surface them, which is out of M1 scope.
fn draw_session_preview(frame: &mut Frame, area: Rect, s: &SessionSummary) {
    let dim = Style::default().fg(Color::DarkGray);
    let lines: Vec<Line<'static>> = vec![
        Line::from(Span::raw(s.preview.clone())),
        Line::default(),
        Line::from(vec![Span::styled("id: ", dim), Span::raw(s.id.clone())]),
        Line::from(vec![
            Span::styled("created: ", dim),
            Span::raw(s.created_at.clone()),
        ]),
        Line::from(Span::styled(s.path.display().to_string(), dim)),
    ];
    let para = Paragraph::new(lines)
        .wrap(Wrap { trim: true })
        .block(Block::default().borders(Borders::ALL).title(" session "));
    frame.render_widget(Clear, area);
    frame.render_widget(para, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyModifiers;

    fn summary(id: &str) -> SessionSummary {
        SessionSummary {
            path: PathBuf::from(format!("/sessions/{id}.jsonl")),
            id: id.to_string(),
            created_at: "2026-06-20T00:00:00.000Z".to_string(),
            preview: format!("session {id}"),
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn down_and_up_move_selection_clamped() {
        let mut p = Picker::new(vec![summary("a"), summary("b")]);
        assert_eq!(p.selected.index(), 0);
        p.on_key(key(KeyCode::Up)); // clamp at 0
        assert_eq!(p.selected.index(), 0);
        p.on_key(key(KeyCode::Down));
        assert_eq!(p.selected.index(), 1);
        p.on_key(key(KeyCode::Down)); // clamp at last
        assert_eq!(p.selected.index(), 1);
        p.on_key(key(KeyCode::Up));
        assert_eq!(p.selected.index(), 0);
    }

    #[test]
    fn enter_chooses_the_selected_path() {
        let mut p = Picker::new(vec![summary("a"), summary("b")]);
        p.on_key(key(KeyCode::Down));
        p.on_key(key(KeyCode::Enter));
        assert!(p.done);
        assert_eq!(p.chosen_path(), Some(PathBuf::from("/sessions/b.jsonl")));
    }

    #[test]
    fn esc_cancels_with_no_choice() {
        let mut p = Picker::new(vec![summary("a")]);
        p.on_key(key(KeyCode::Esc));
        assert!(p.done);
        assert_eq!(p.chosen_path(), None);
    }

    #[test]
    fn resume_preview_shows_selected_session() {
        // Draw the picker wide enough to split off a preview pane, then assert the
        // highlighted session's details land in it. The path is preview-only (the
        // list row never shows it), so finding it proves the *selected* session is
        // previewed.
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let mut p = Picker::new(vec![summary("aaaa1111"), summary("bbbb2222")]);
        p.on_key(key(KeyCode::Down)); // highlight the second session

        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        terminal.draw(|frame| draw(frame, &p)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut text = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }

        assert!(text.contains("session"), "preview pane titled ' session '");
        assert!(text.contains("id:"), "preview shows the id label");
        assert!(
            text.contains("/sessions/bbbb2222.jsonl"),
            "the selected session's path renders in the preview"
        );
        assert!(
            text.contains('›'),
            "the selected row shows the cyan '› ' highlight symbol"
        );
    }
}
