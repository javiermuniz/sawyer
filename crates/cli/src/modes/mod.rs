//! CLI output/run modes. Print + JSON live in `main.rs`; `acp` is the
//! persistent stdio control protocol (M9); `interactive` is the ratatui TUI
//! (M11b).

pub mod acp;
pub mod interactive;
pub mod list_select;
pub mod picker;
