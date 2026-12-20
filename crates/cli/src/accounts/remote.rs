//! Read credentials and authorization responses without terminal echo.
use super::Result;
use ratatui::crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal,
};
use std::time::{Duration, Instant};

struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        eprintln!("\r");
    }
}

pub(super) fn read(url: &reqwest::Url, prompt: &str) -> Result<String> {
    read_hidden(&format!("Open this link on your trusted device. Keep the link and response out of chat and logs.\r\n\r\n{url}\r\n\r\nRespond within 10 minutes. Press Enter to cancel.\r\n{prompt}"))
}

pub(super) fn read_hidden(prompt: &str) -> Result<String> {
    const ERROR: &str = "Cannot read hidden terminal input.";
    // Disable echo before printing anything that invites a paste.
    terminal::enable_raw_mode().map_err(|_| ERROR)?;
    let _restore = RestoreTerminal;
    eprint!("{prompt}");
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut input = String::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || !event::poll(remaining).map_err(|_| ERROR)? {
            return Err("Sign-in timed out. Start a new login.".into());
        }
        match event::read().map_err(|_| ERROR)? {
            Event::Paste(text) => input.push_str(&text),
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Enter => return Ok(input),
                KeyCode::Esc => return Err("Sign-in cancelled.".into()),
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Err("Sign-in cancelled.".into());
                }
                KeyCode::Char(c) if !c.is_control() => input.push(c),
                _ => (),
            },
            _ => (),
        }
        if input.len() > 16384 {
            return Err("Sign-in response too long.".into());
        }
    }
}
