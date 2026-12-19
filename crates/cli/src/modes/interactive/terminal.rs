//! Content-sized inline viewport using ratatui's safe public API.
//!
//! Ratatui keeps the inline height private. Rebuilding only its renderer
//! when the height changes preserves the native screen and avoids a terminal
//! fork. The backend wrapper caches cursor positions so rebuilding never issues
//! a cursor-position query that could race the input reader.

use std::io;

use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::{Position, Rect, Size};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Widget, Wrap};
use ratatui::{CompletedFrame, Frame, Terminal, TerminalOptions, Viewport};
use unicode_width::UnicodeWidthStr;

/// Owned backend wrapper that tracks cursor coordinates and lets viewport
/// rebuilds move `B` out without locks.
struct CachedBackend<B> {
    backend: Option<B>,
    cursor: Position,
    suppress_appends: bool,
}

impl<B: Backend<Error: BackendError>> CachedBackend<B> {
    fn inner(&self) -> io::Result<&B> {
        self.backend
            .as_ref()
            .ok_or_else(|| io::Error::other("terminal backend missing"))
    }

    fn with_backend<T>(&mut self, f: impl FnOnce(&mut B) -> Result<T, B::Error>) -> io::Result<T> {
        let backend = self
            .backend
            .as_mut()
            .ok_or_else(|| io::Error::other("terminal backend missing"))?;
        f(backend).map_err(BackendError::into_io)
    }
}

/// Keep the original I/O error from Crossterm. Ratatui's test backend cannot fail.
pub trait BackendError {
    fn into_io(self) -> io::Error;
}

impl BackendError for io::Error {
    fn into_io(self) -> io::Error {
        self
    }
}

#[cfg(test)]
impl BackendError for std::convert::Infallible {
    fn into_io(self) -> io::Error {
        match self {}
    }
}

impl<B: Backend<Error: BackendError>> Backend for CachedBackend<B> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut last = None;
        let content = content.inspect(|(x, y, cell)| {
            last = Some(Position::new(
                x.saturating_add(cell.symbol().width() as u16),
                *y,
            ));
        });
        self.with_backend(|backend| backend.draw(content))?;
        if let Some(position) = last {
            self.cursor = position;
        }
        Ok(())
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        if self.suppress_appends {
            return Ok(());
        }
        self.with_backend(|backend| backend.append_lines(n))?;
        let size = self.size()?;
        self.cursor.y = self
            .cursor
            .y
            .saturating_add(n)
            .min(size.height.saturating_sub(1));
        Ok(())
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.with_backend(B::hide_cursor)
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.with_backend(B::show_cursor)
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        let size = self.size()?;
        Ok(Position::new(
            self.cursor.x.min(size.width.saturating_sub(1)),
            self.cursor.y.min(size.height.saturating_sub(1)),
        ))
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let position = position.into();
        self.with_backend(|backend| backend.set_cursor_position(position))?;
        self.cursor = position;
        Ok(())
    }

    fn clear(&mut self) -> io::Result<()> {
        self.with_backend(B::clear)
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.with_backend(|backend| backend.clear_region(clear_type))
    }

    fn size(&self) -> io::Result<Size> {
        self.inner()?.size().map_err(BackendError::into_io)
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.with_backend(B::window_size)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.with_backend(B::flush)
    }

    fn scroll_region_up(&mut self, region: std::ops::Range<u16>, count: u16) -> io::Result<()> {
        let cursor = self.cursor;
        self.with_backend(|backend| backend.scroll_region_up(region, count))?;
        // Region scrolling leaves the hardware cursor unspecified. Restore the
        // cached position rather than probing stdin while the reader is active.
        self.set_cursor_position(cursor)
    }

    fn scroll_region_down(&mut self, region: std::ops::Range<u16>, count: u16) -> io::Result<()> {
        let cursor = self.cursor;
        self.with_backend(|backend| backend.scroll_region_down(region, count))?;
        self.set_cursor_position(cursor)
    }
}

/// RAII guard that resets `suppress_appends` to `false` on drop.
struct SuppressAppends<'a, B: Backend<Error: BackendError>>(&'a mut Terminal<CachedBackend<B>>);

impl<'a, B: Backend<Error: BackendError>> SuppressAppends<'a, B> {
    fn new(terminal: &'a mut Terminal<CachedBackend<B>>) -> Self {
        terminal.backend_mut().suppress_appends = true;
        Self(terminal)
    }
}

impl<B: Backend<Error: BackendError>> Drop for SuppressAppends<'_, B> {
    fn drop(&mut self) {
        self.0.backend_mut().suppress_appends = false;
    }
}

/// Move `B` out of `inner`, build a new inline `Terminal`, and swap it in.
fn rebuild_terminal<B: Backend<Error: BackendError>>(
    inner: &mut Terminal<CachedBackend<B>>,
    height: u16,
) -> io::Result<()> {
    let state = inner.backend_mut();
    let backend = state
        .backend
        .take()
        .ok_or_else(|| io::Error::other("terminal backend missing"))?;
    let cached = CachedBackend {
        backend: Some(backend),
        cursor: state.cursor,
        suppress_appends: state.suppress_appends,
    };
    let next = Terminal::with_options(
        cached,
        TerminalOptions {
            viewport: Viewport::Inline(height),
        },
    )?;
    *inner = next;
    Ok(())
}

pub struct InlineTerminal<B: Backend<Error: BackendError>> {
    inner: Terminal<CachedBackend<B>>,
    height: u16,
}

impl<B: Backend<Error: BackendError>> InlineTerminal<B> {
    /// Query the actual cursor once, before the input reader starts.
    pub fn new(mut backend: B, height: u16) -> io::Result<Self> {
        let cursor = backend
            .get_cursor_position()
            .map_err(BackendError::into_io)?;
        let cached = CachedBackend {
            backend: Some(backend),
            cursor,
            suppress_appends: false,
        };
        let height = height.max(1);
        let inner = Terminal::with_options(
            cached,
            TerminalOptions {
                viewport: Viewport::Inline(height),
            },
        )?;
        Ok(Self { inner, height })
    }

    pub fn autoresize(&mut self) -> io::Result<()> {
        self.inner.autoresize()
    }

    /// Keep the viewport immediately after committed transcript rows. Growing
    /// uses blank space below first; only overflow scrolls transcript upward.
    /// Clearing before reconstruction also erases vacated rows when shrinking.
    pub fn resize_height(&mut self, height: u16) -> io::Result<()> {
        let height = height.max(1).min(self.size()?.height.max(1));
        if height == self.height {
            return Ok(());
        }
        let origin = self.viewport_area().as_position();
        self.inner.clear()?;
        self.inner.set_cursor_position(origin)?;
        self.rebuild_viewport(height)
    }

    /// After a screen clear, discard the old dock position and repaint buffers.
    pub fn reset_viewport(&mut self, height: u16) -> io::Result<()> {
        self.inner.set_cursor_position((0, 0))?;
        self.rebuild_viewport(height)
    }

    fn rebuild_viewport(&mut self, height: u16) -> io::Result<()> {
        rebuild_terminal(&mut self.inner, height)?;
        self.height = height;
        Ok(())
    }

    pub fn draw<F>(&mut self, draw: F) -> io::Result<CompletedFrame<'_>>
    where
        F: FnOnce(&mut Frame),
    {
        self.inner.draw(draw)
    }

    #[cfg(test)]
    pub fn insert_before<F>(&mut self, height: u16, draw: F) -> io::Result<()>
    where
        F: FnOnce(&mut Buffer),
    {
        self.inner.insert_before(height, draw)
    }

    /// Replay in bounded batches so neither wrapped row counts nor the
    /// temporary cell buffer grow with the length of the entire transcript.
    pub fn insert_history(
        &mut self,
        lines: Vec<Line<'static>>,
        width: u16,
        live_height: u16,
    ) -> io::Result<()> {
        const BATCH_ROWS: usize = 1024;
        let mut batch = Vec::new();
        let mut height = 0;
        let mut insert = |lines, rows| {
            self.insert_before_with_height(rows, live_height, |buffer| {
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(buffer.area, buffer);
            })
        };
        for line in lines {
            let rows = if line.width() <= usize::from(width) {
                1
            } else {
                Paragraph::new(line.clone())
                    .wrap(Wrap { trim: false })
                    .line_count(width)
            };
            if height + rows > BATCH_ROWS && height > 0 {
                insert(std::mem::take(&mut batch), height as u16)?;
                height = 0;
            }
            if rows > BATCH_ROWS {
                // Even a single unbroken output line can exceed a buffer.
                for row in super::spans::hard_wrap_line(line, usize::from(width)) {
                    batch.push(row);
                    height += 1;
                    if height == BATCH_ROWS {
                        insert(std::mem::take(&mut batch), height as u16)?;
                        height = 0;
                    }
                }
            } else {
                batch.push(line);
                height += rows;
            }
        }
        insert(batch, height as u16)
    }

    /// Commit history and adopt the remaining live height as one operation.
    /// Clear the previous live region once, then print into that space, scrolling
    /// only when the committed rows and new live region overflow.
    pub fn insert_before_with_height<F>(
        &mut self,
        committed_height: u16,
        live_height: u16,
        draw: F,
    ) -> io::Result<()>
    where
        F: FnOnce(&mut Buffer),
    {
        if committed_height == 0 {
            return self.resize_height(live_height);
        }
        let size = self.size()?;
        if size.width == 0 || size.height == 0 {
            return Err(io::Error::other("cannot commit into an empty terminal"));
        }
        self.autoresize()?;
        let live_height = live_height.clamp(1, size.height);
        let mut history = Buffer::empty(Rect::new(0, 0, size.width, committed_height));
        draw(&mut history);

        let mut row = self.viewport_area().y;
        let backend = self.inner.backend_mut();
        backend.set_cursor_position((0, row))?;
        backend.clear_region(ClearType::AfterCursor)?;
        // Backend's AfterCursor may exclude the cursor cell. Erase that cell
        // explicitly as well, including when the first committed row is blank.
        let blank = Cell::default();
        backend.draw(std::iter::once((0, row, &blank)))?;
        let mut consumed = 0;
        while consumed < committed_height {
            let count = (committed_height - consumed).min(size.height);
            let overflow =
                (u32::from(row) + u32::from(count)).saturating_sub(u32::from(size.height)) as u16;
            if overflow > 0 {
                backend.set_cursor_position((0, size.height - 1))?;
                backend.append_lines(overflow)?;
                row -= overflow;
            }
            let area = Rect::new(0, row, size.width, count);
            let mut chunk = Buffer::empty(area);
            let start = usize::from(consumed) * usize::from(size.width);
            let end = start + chunk.content.len();
            chunk.content.clone_from_slice(&history.content[start..end]);
            // The region is cleared, including rows exposed by scrolling.
            // Buffer::diff skips wide-character continuation cells correctly.
            let empty = Buffer::empty(area);
            backend.draw(empty.diff(&chunk).into_iter())?;
            backend.flush()?;
            consumed += count;
            row += count;
        }
        let overflow =
            (u32::from(row) + u32::from(live_height)).saturating_sub(u32::from(size.height)) as u16;
        if overflow > 0 {
            backend.set_cursor_position((0, size.height - 1))?;
            backend.append_lines(overflow)?;
            row -= overflow;
        }
        backend.set_cursor_position((0, row))?;

        let guard = SuppressAppends::new(&mut self.inner);
        let rebuilt = rebuild_terminal(guard.0, live_height);
        drop(guard);
        rebuilt?;
        self.height = live_height;
        Ok(())
    }

    pub fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    pub fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    pub fn viewport_area(&mut self) -> Rect {
        self.inner.get_frame().area()
    }

    #[cfg(test)]
    pub fn backend(&self) -> Option<&B> {
        self.inner.backend().backend.as_ref()
    }

    #[cfg(test)]
    pub fn backend_mut(&mut self) -> Option<&mut B> {
        self.inner.backend_mut().backend.as_mut()
    }
}

#[cfg(test)]
type TestResult<T> = Result<T, std::convert::Infallible>;

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::widgets::Paragraph;

    fn text(buffer: &Buffer) -> String {
        buffer.content.iter().map(Cell::symbol).collect()
    }

    #[test]
    fn grow_and_shrink_keep_committed_rows_and_clear_vacated_content() {
        let mut terminal = InlineTerminal::new(TestBackend::new(20, 12), 2).unwrap();
        terminal
            .insert_before(1, |b| {
                b.set_string(0, 0, "committed", ratatui::style::Style::default());
            })
            .unwrap();
        let origin = terminal.viewport_area().y;
        terminal.resize_height(5).unwrap();
        assert_eq!(terminal.viewport_area().y, origin);
        terminal
            .draw(|f| {
                f.render_widget(
                    Paragraph::new("live\noverlay\noverlay\noverlay\noverlay"),
                    f.area(),
                )
            })
            .unwrap();
        terminal.resize_height(2).unwrap();
        terminal
            .draw(|f| f.render_widget(Paragraph::new("prompt"), f.area()))
            .unwrap();
        let backend = terminal.backend().unwrap();
        let screen = text(backend.buffer());
        assert!(screen.contains("committed"));
        assert!(screen.contains("prompt"));
        assert!(!screen.contains("overlay"));
        assert!(!screen.contains("live"));
    }

    #[test]
    fn growing_at_bottom_preserves_transcript_in_native_scrollback() {
        let mut terminal = InlineTerminal::new(TestBackend::new(12, 6), 2).unwrap();
        for i in 0..8 {
            terminal
                .insert_before(1, |b| {
                    b.set_string(0, 0, format!("row{i}"), ratatui::style::Style::default());
                })
                .unwrap();
        }
        terminal.resize_height(5).unwrap();
        assert_eq!(terminal.viewport_area(), Rect::new(0, 1, 12, 5));
        let backend = terminal.backend().unwrap();
        let history = text(backend.scrollback()) + &text(backend.buffer());
        for i in 0..8 {
            assert_eq!(history.matches(&format!("row{i}")).count(), 1, "{history}");
        }
    }

    #[test]
    fn backend_size_changes_and_height_clamps_stay_on_screen() {
        let mut terminal = InlineTerminal::new(TestBackend::new(20, 12), 6).unwrap();
        terminal
            .draw(|f| f.render_widget(Paragraph::new("draft"), f.area()))
            .unwrap();
        for (width, height) in [(10, 4), (30, 15), (3, 2)] {
            terminal.backend_mut().unwrap().resize(width, height);
            terminal.autoresize().unwrap();
            terminal.resize_height(8).unwrap();
            let area = terminal.viewport_area();
            assert!(area.right() <= width && area.bottom() <= height, "{area:?}");
        }
    }

    #[test]
    fn unchanged_height_retains_diff_buffers_and_cursor() {
        let mut terminal = InlineTerminal::new(TestBackend::new(20, 8), 2).unwrap();
        terminal
            .draw(|f| f.render_widget(Paragraph::new("unchanged"), f.area()))
            .unwrap();
        let before = terminal.backend().unwrap().clone();
        terminal.resize_height(2).unwrap();
        assert_eq!(terminal.backend().unwrap(), &before);
    }

    struct QueryOnceBackend {
        inner: TestBackend,
        queries: usize,
    }

    impl Backend for QueryOnceBackend {
        type Error = std::convert::Infallible;

        fn draw<'a, I>(&mut self, content: I) -> TestResult<()>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.inner.draw(content)
        }
        fn append_lines(&mut self, n: u16) -> TestResult<()> {
            self.inner.append_lines(n)
        }
        fn hide_cursor(&mut self) -> TestResult<()> {
            self.inner.hide_cursor()
        }
        fn show_cursor(&mut self) -> TestResult<()> {
            self.inner.show_cursor()
        }
        fn get_cursor_position(&mut self) -> TestResult<Position> {
            self.queries += 1;
            assert_eq!(
                self.queries, 1,
                "runtime cursor query races the input reader"
            );
            self.inner.get_cursor_position()
        }
        fn set_cursor_position<P: Into<Position>>(&mut self, p: P) -> TestResult<()> {
            self.inner.set_cursor_position(p)
        }
        fn clear(&mut self) -> TestResult<()> {
            self.inner.clear()
        }
        fn clear_region(&mut self, c: ClearType) -> TestResult<()> {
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

    #[test]
    fn dynamic_frames_never_query_the_terminal_cursor_again() {
        let backend = QueryOnceBackend {
            inner: TestBackend::new(20, 12),
            queries: 0,
        };
        let mut terminal = InlineTerminal::new(backend, 2).unwrap();
        for height in [5, 2, 9, 3] {
            terminal.resize_height(height).unwrap();
            terminal
                .draw(|f| f.render_widget(Paragraph::new("live"), f.area()))
                .unwrap();
            terminal
                .insert_before(1, |b| {
                    b.set_string(0, 0, "done", ratatui::style::Style::default());
                })
                .unwrap();
            terminal.backend_mut().unwrap().inner.resize(18, 10);
            terminal.autoresize().unwrap();
        }
        assert_eq!(terminal.backend().unwrap().queries, 1);
    }
}

#[cfg(test)]
#[path = "terminal_commit_tests.rs"]
mod commit_tests;
