//! Transactions must preserve native history without making room twice.

use super::*;
use ratatui::backend::TestBackend;
use ratatui::style::Style;
use ratatui::widgets::Paragraph;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Counts {
    queries: usize,
    appended: u16,
    clears_after: usize,
}

struct CountingBackend {
    inner: TestBackend,
    counts: Arc<Mutex<Counts>>,
}

impl Backend for CountingBackend {
    type Error = std::convert::Infallible;

    fn draw<'a, I>(&mut self, content: I) -> TestResult<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.inner.draw(content)
    }
    fn append_lines(&mut self, n: u16) -> TestResult<()> {
        self.counts.lock().unwrap().appended += n;
        self.inner.append_lines(n)
    }
    fn hide_cursor(&mut self) -> TestResult<()> {
        self.inner.hide_cursor()
    }
    fn show_cursor(&mut self) -> TestResult<()> {
        self.inner.show_cursor()
    }
    fn get_cursor_position(&mut self) -> TestResult<Position> {
        self.counts.lock().unwrap().queries += 1;
        self.inner.get_cursor_position()
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, p: P) -> TestResult<()> {
        self.inner.set_cursor_position(p)
    }
    fn clear(&mut self) -> TestResult<()> {
        self.inner.clear()
    }
    fn clear_region(&mut self, c: ClearType) -> TestResult<()> {
        if c == ClearType::AfterCursor {
            self.counts.lock().unwrap().clears_after += 1;
        }
        self.inner.clear_region(c)
    }
    fn size(&self) -> TestResult<Size> {
        self.inner.size()
    }
    fn window_size(&mut self) -> TestResult<WindowSize> {
        self.inner.window_size()
    }
    fn flush(&mut self) -> TestResult<()> {
        self.inner.flush()
    }
    fn scroll_region_up(&mut self, r: std::ops::Range<u16>, n: u16) -> TestResult<()> {
        self.inner.scroll_region_up(r, n)
    }
    fn scroll_region_down(&mut self, r: std::ops::Range<u16>, n: u16) -> TestResult<()> {
        self.inner.scroll_region_down(r, n)
    }
}

fn setup(
    width: u16,
    rows: u16,
    top: u16,
    live: u16,
) -> (InlineTerminal<CountingBackend>, Arc<Mutex<Counts>>) {
    let counts = Arc::new(Mutex::new(Counts::default()));
    let mut backend = CountingBackend {
        inner: TestBackend::new(width, rows),
        counts: Arc::clone(&counts),
    };
    backend.inner.set_cursor_position((0, top)).unwrap();
    let terminal = InlineTerminal::new(backend, live).unwrap();
    let mut observed = counts.lock().unwrap();
    assert_eq!(observed.queries, 1);
    observed.appended = 0;
    observed.clears_after = 0;
    drop(observed);
    (terminal, counts)
}

fn paint(terminal: &mut InlineTerminal<CountingBackend>, rows: &[&str]) {
    terminal
        .draw(|frame| frame.render_widget(Paragraph::new(rows.join("\n")), frame.area()))
        .unwrap();
}

fn commit(terminal: &mut InlineTerminal<CountingBackend>, rows: &[String], live: u16) {
    terminal
        .insert_before_with_height(rows.len() as u16, live, |buffer| {
            for (index, text) in rows.iter().enumerate() {
                buffer.set_string(0, index as u16, text, Style::default());
            }
        })
        .unwrap();
}

fn buffer_text(buffer: &Buffer) -> String {
    buffer
        .content
        .chunks(buffer.area.width.max(1) as usize)
        .map(|row| row.iter().map(Cell::symbol).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn history(terminal: &InlineTerminal<CountingBackend>) -> String {
    let b = terminal.backend().unwrap();
    buffer_text(b.inner.scrollback()) + "\n" + &buffer_text(b.inner.buffer())
}

fn assert_counts(counts: &Arc<Mutex<Counts>>, appended: u16) {
    let counts = counts.lock().unwrap();
    assert_eq!(counts.queries, 1, "commit must not race stdin with CPR");
    assert_eq!(
        counts.clears_after, 1,
        "clear old live content exactly once"
    );
    assert_eq!(
        counts.appended, appended,
        "reserve only final geometry overflow"
    );
}

#[test]
fn short_commit_shrink_clears_the_entire_vacated_live_tail() {
    let (mut terminal, counts) = setup(24, 20, 0, 10);
    paint(&mut terminal, &["OLD LIVE"; 10]);
    commit(&mut terminal, &["final answer".into()], 4);
    assert_eq!(terminal.viewport_area(), Rect::new(0, 1, 24, 4));
    paint(&mut terminal, &["composer", "hint", "context"]);
    let text = history(&terminal);
    assert!(
        text.contains("final answer") && text.contains("composer"),
        "{text}"
    );
    assert!(
        !text.contains("OLD LIVE"),
        "stale live rows survived: {text}"
    );
    let b = terminal.backend().unwrap();
    for y in 5..10 {
        assert!((0..24).all(|x| b.inner.buffer()[(x, y)].symbol() == " "));
    }
    assert_counts(&counts, 0);
}

#[test]
fn equal_total_geometry_keeps_the_composer_on_the_same_physical_row() {
    let (mut terminal, counts) = setup(24, 20, 0, 10);
    paint(
        &mut terminal,
        &[
            "live0", "live1", "live2", "live3", "live4", "live5", "composer", "hint", "context", "",
        ],
    );
    let before = {
        let b = terminal.backend().unwrap();
        (0..20)
            .find(|y| b.inner.buffer()[(0, *y)].symbol() == "c")
            .unwrap()
    };
    let rows: Vec<_> = (0..6).map(|i| format!("final{i}")).collect();
    commit(&mut terminal, &rows, 4);
    assert_eq!(terminal.viewport_area().y, before);
    paint(&mut terminal, &["composer", "hint", "context"]);
    assert_eq!(
        terminal.backend().unwrap().inner.buffer()[(0, before)].symbol(),
        "c"
    );
    assert_counts(&counts, 0);
}

#[test]
fn large_commit_preserves_every_row_once_with_minimum_native_overflow() {
    let (mut terminal, counts) = setup(24, 12, 0, 6);
    paint(&mut terminal, &["OLD LIVE"; 6]);
    let rows: Vec<_> = (0..80).map(|i| format!("row-{i:03}-end")).collect();
    commit(&mut terminal, &rows, 4);
    paint(&mut terminal, &["composer"]);
    let text = history(&terminal);
    for row in rows {
        assert_eq!(
            text.matches(&row).count(),
            1,
            "missing or duplicate {row}: {text}"
        );
    }
    assert!(!text.contains("OLD LIVE"));
    assert_eq!(terminal.viewport_area(), Rect::new(0, 8, 24, 4));
    assert_counts(&counts, 72);
}

#[test]
fn overflow_growth_preserves_history_above_the_old_live_origin() {
    let (mut terminal, counts) = setup(24, 12, 5, 2);
    {
        let b = terminal.backend_mut().unwrap();
        for y in 0..5 {
            let mut cells = [Cell::new("H"), Cell::default()];
            cells[1].set_symbol(&y.to_string());
            b.inner
                .draw(
                    cells
                        .iter()
                        .enumerate()
                        .map(|(x, cell)| (x as u16, y, cell)),
                )
                .unwrap();
        }
    }
    paint(&mut terminal, &["OLD LIVE"; 2]);
    commit(&mut terminal, &["new-a".into(), "new-b".into()], 8);
    paint(&mut terminal, &["composer"]);
    let text = history(&terminal);
    for y in 0..5 {
        assert_eq!(text.matches(&format!("H{y}")).count(), 1, "{text}");
    }
    assert_eq!(text.matches("new-a").count(), 1);
    assert_eq!(text.matches("new-b").count(), 1);
    assert!(!text.contains("OLD LIVE"));
    assert_eq!(terminal.viewport_area(), Rect::new(0, 4, 24, 8));
    assert_counts(&counts, 3);
}

#[test]
fn wide_and_blank_commit_rows_do_not_leak_previous_live_cells() {
    let (mut terminal, counts) = setup(16, 14, 0, 8);
    paint(&mut terminal, &["XXXXXXXXXXXXXXX"; 8]);
    commit(&mut terminal, &["界界".into(), "".into(), "last".into()], 4);
    paint(&mut terminal, &["composer"]);
    let screen = terminal.backend().unwrap().inner.buffer();
    assert_eq!(screen[(0, 0)].symbol(), "界");
    assert_eq!(screen[(2, 0)].symbol(), "界");
    assert!((4..16).all(|x| screen[(x, 0)].symbol() == " "));
    assert!((0..16).all(|x| screen[(x, 1)].symbol() == " "));
    assert_eq!(screen[(0, 2)].symbol(), "l");
    assert!(!buffer_text(screen).contains('X'));
    assert_counts(&counts, 0);
}

#[test]
fn screen_filling_live_region_commits_without_overwriting_history() {
    for screen_rows in [1, 2, 4] {
        let (mut terminal, counts) = setup(12, screen_rows, 0, screen_rows);
        paint(&mut terminal, &["OLD LIVE"]);
        let rows: Vec<_> = (0..5).map(|i| format!("item-{i}")).collect();
        commit(&mut terminal, &rows, screen_rows);
        paint(&mut terminal, &["composer"]);
        assert_eq!(terminal.viewport_area(), Rect::new(0, 0, 12, screen_rows));
        let text = history(&terminal);
        for row in rows {
            assert_eq!(text.matches(&row).count(), 1, "{text}");
        }
        assert!(!text.contains("OLD LIVE"));
        assert_counts(&counts, 5);
    }
}
