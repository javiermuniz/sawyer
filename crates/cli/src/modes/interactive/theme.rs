//! Color tokens and surface themes for the interactive TUI.
//!
//! ANSI foreground tokens stay readable across terminal profiles.
//! Surface tints, diff palettes, and syntax palettes adapt to the active theme
//! (`dark`, `light`, or `ansi`). In `ansi` mode, all surfaces stay `Color::Reset`.
#![allow(dead_code)]

use std::sync::atomic::{AtomicU8, Ordering};

use ratatui::style::Color;
use sawyer_ai::ThinkingLevel;

/// Environment variable that overrides the `theme` setting.
pub const ENV_THEME: &str = "SAWYER_THEME";

/// Available TUI color presets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ThemeKind {
    #[default]
    Dark = 0,
    Light = 1,
    Ansi = 2,
}

impl ThemeKind {
    /// Resolve the effective preset and report a typo in the winning source.
    pub fn resolve(setting: Option<&str>, env: Option<&str>) -> (Self, Option<String>) {
        let (source, value) = match env.filter(|v| !v.trim().is_empty()) {
            Some(value) => (ENV_THEME, value),
            None => ("theme in settings.json", setting.unwrap_or("dark")),
        };
        match value.trim().to_ascii_lowercase().as_str() {
            "dark" => (Self::Dark, None),
            "light" => (Self::Light, None),
            "ansi" => (Self::Ansi, None),
            _ => (
                Self::Dark,
                Some(format!(
                    "Invalid {source}. Expected dark, light, or ansi. Using dark."
                )),
            ),
        }
    }

    /// Return the canonical preset name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Ansi => "ansi",
        }
    }

    /// Return the palette for this theme preset.
    pub const fn palette(self) -> &'static Palette {
        match self {
            Self::Dark => &DARK_PALETTE,
            Self::Light => &LIGHT_PALETTE,
            Self::Ansi => &ANSI_PALETTE,
        }
    }

    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Light,
            2 => Self::Ansi,
            _ => Self::Dark,
        }
    }
}

static ACTIVE_THEME: AtomicU8 = AtomicU8::new(ThemeKind::Dark as u8);

/// Set the active theme for the current process.
pub fn set_theme(kind: ThemeKind) {
    ACTIVE_THEME.store(kind as u8, Ordering::Relaxed);
}

/// Return the active theme preset.
pub fn current() -> ThemeKind {
    ThemeKind::from_u8(ACTIVE_THEME.load(Ordering::Relaxed))
}

/// Return the active palette.
pub fn palette() -> &'static Palette {
    current().palette()
}

/// Convert a surface color to `Option<Color>`, dropping `Color::Reset`.
pub const fn surface(color: Color) -> Option<Color> {
    match color {
        Color::Reset => None,
        other => Some(other),
    }
}

/// RGB syntax highlighting colors for `syntect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyntaxPalette {
    pub comment: (u8, u8, u8),
    pub keyword: (u8, u8, u8),
    pub function: (u8, u8, u8),
    pub variable: (u8, u8, u8),
    pub string: (u8, u8, u8),
    pub number: (u8, u8, u8),
    pub type_name: (u8, u8, u8),
    pub operator: (u8, u8, u8),
    pub punctuation: (u8, u8, u8),
    pub default: (u8, u8, u8),
}

/// Colors for the launch header and the terminal in the Sawyer mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderPalette {
    pub outline: Color,
    pub cobalt: Color,
    pub screen: Color,
    pub bar: Color,
    pub red: Color,
    pub prompt: Color,
    pub cursor: Color,
    pub title: Color,
}

/// Theme-dependent header, surface, diff, and syntax colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub header: HeaderPalette,
    pub user_msg_bg: Color,
    pub agent_msg_bg: Color,
    pub tool_success_bg: Color,
    pub tool_error_bg: Color,
    pub ask_bg: Color,
    pub ask_danger_bg: Color,
    pub selected_bg: Color,
    pub plan_bg: Color,
    pub code_block_bg: Color,
    pub tool_diff_added: Color,
    pub tool_diff_removed: Color,
    pub tool_diff_added_bg: Color,
    pub tool_diff_removed_bg: Color,
    pub tool_diff_added_strong_bg: Color,
    pub tool_diff_removed_strong_bg: Color,
    pub syntax: SyntaxPalette,
}

pub const DARK_PALETTE: Palette = Palette {
    header: HeaderPalette {
        outline: Color::Rgb(0xf7, 0xf5, 0xee),
        cobalt: Color::Rgb(0x2f, 0x5d, 0xff),
        screen: Color::Rgb(0x16, 0x19, 0x22),
        bar: Color::Rgb(0xff, 0xd8, 0x4d),
        red: Color::Rgb(0xf0, 0x5d, 0x68),
        prompt: Color::Rgb(0xc8, 0xf5, 0x60),
        cursor: Color::Rgb(0xf7, 0xf5, 0xee),
        title: Color::Rgb(0xc8, 0xf5, 0x60),
    },
    user_msg_bg: Color::Rgb(0x1e, 0x24, 0x33),
    agent_msg_bg: Color::Rgb(0x17, 0x26, 0x2c),
    tool_success_bg: Color::Reset,
    tool_error_bg: Color::Rgb(0x2b, 0x19, 0x1a),
    ask_bg: Color::Rgb(0x26, 0x22, 0x17),
    ask_danger_bg: Color::Rgb(0x2e, 0x18, 0x19),
    selected_bg: Color::Rgb(0x28, 0x33, 0x47),
    plan_bg: Color::Rgb(0x23, 0x1c, 0x2e),
    code_block_bg: Color::Rgb(0x1b, 0x1e, 0x26),
    tool_diff_added: Color::Rgb(0x6a, 0xb5, 0x6a),
    tool_diff_removed: Color::Rgb(0xf4, 0x70, 0x67),
    tool_diff_added_bg: Color::Rgb(0x20, 0x2c, 0x20),
    tool_diff_removed_bg: Color::Rgb(0x2e, 0x20, 0x20),
    tool_diff_added_strong_bg: Color::Rgb(0x2a, 0x4d, 0x2a),
    tool_diff_removed_strong_bg: Color::Rgb(0x5a, 0x2a, 0x2a),
    syntax: SyntaxPalette {
        comment: SYNTAX_COMMENT,
        keyword: SYNTAX_KEYWORD,
        function: SYNTAX_FUNCTION,
        variable: SYNTAX_VARIABLE,
        string: SYNTAX_STRING,
        number: SYNTAX_NUMBER,
        type_name: SYNTAX_TYPE,
        operator: SYNTAX_OPERATOR,
        punctuation: SYNTAX_PUNCTUATION,
        default: SYNTAX_DEFAULT,
    },
};

pub const LIGHT_PALETTE: Palette = Palette {
    header: HeaderPalette {
        outline: DARK_PALETTE.header.screen,
        title: Color::Rgb(0x1c, 0x5c, 0x2e),
        ..DARK_PALETTE.header
    },
    user_msg_bg: Color::Rgb(0xe8, 0xee, 0xf7),
    agent_msg_bg: Color::Rgb(0xe6, 0xf3, 0xf6),
    tool_success_bg: Color::Reset,
    tool_error_bg: Color::Rgb(0xfc, 0xec, 0xec),
    ask_bg: Color::Rgb(0xfb, 0xf6, 0xe6),
    ask_danger_bg: Color::Rgb(0xfd, 0xeb, 0xeb),
    selected_bg: Color::Rgb(0xdc, 0xe7, 0xf8),
    plan_bg: Color::Rgb(0xf3, 0xec, 0xfc),
    code_block_bg: Color::Rgb(0xf2, 0xf4, 0xf8),
    tool_diff_added: Color::Rgb(0x1a, 0x7f, 0x37),
    tool_diff_removed: Color::Rgb(0xcf, 0x22, 0x2e),
    tool_diff_added_bg: Color::Rgb(0xe6, 0xff, 0xec),
    tool_diff_removed_bg: Color::Rgb(0xff, 0xeb, 0xe9),
    tool_diff_added_strong_bg: Color::Rgb(0xab, 0xf2, 0xbc),
    tool_diff_removed_strong_bg: Color::Rgb(0xff, 0xce, 0xcb),
    syntax: SyntaxPalette {
        comment: (0x00, 0x80, 0x00),
        keyword: (0x00, 0x00, 0xff),
        function: (0x79, 0x5e, 0x26),
        variable: (0x00, 0x10, 0x80),
        string: (0xa3, 0x15, 0x15),
        number: (0x09, 0x86, 0x58),
        type_name: (0x26, 0x7f, 0x99),
        operator: (0x24, 0x29, 0x2f),
        punctuation: (0x24, 0x29, 0x2f),
        default: (0x24, 0x29, 0x2f),
    },
};

pub const ANSI_PALETTE: Palette = Palette {
    header: HeaderPalette {
        outline: Color::White,
        cobalt: Color::Blue,
        screen: Color::Black,
        bar: Color::Yellow,
        red: Color::Red,
        prompt: Color::Green,
        cursor: Color::White,
        title: Color::Green,
    },
    user_msg_bg: Color::Reset,
    agent_msg_bg: Color::Reset,
    tool_success_bg: Color::Reset,
    tool_error_bg: Color::Reset,
    ask_bg: Color::Reset,
    ask_danger_bg: Color::Reset,
    selected_bg: Color::Reset,
    plan_bg: Color::Reset,
    code_block_bg: Color::Reset,
    tool_diff_added: Color::Green,
    tool_diff_removed: Color::Red,
    tool_diff_added_bg: Color::Reset,
    tool_diff_removed_bg: Color::Reset,
    tool_diff_added_strong_bg: Color::Reset,
    tool_diff_removed_strong_bg: Color::Reset,
    syntax: DARK_PALETTE.syntax,
};

// Base ANSI tokens.
pub const CYAN: Color = Color::Cyan;
pub const BLUE: Color = Color::Blue;
pub const GREEN: Color = Color::Green;
pub const RED: Color = Color::Red;
pub const YELLOW: Color = Color::Yellow;
pub const MAGENTA: Color = Color::Magenta;
pub const TEXT: Color = Color::Reset;
pub const GRAY: Color = Color::Reset;
pub const DIM_GRAY: Color = Color::Reset;
pub const DARK_GRAY: Color = Color::DarkGray;
pub const ACCENT: Color = BLUE;
pub const VIOLET: Color = MAGENTA;
pub const LIVE_FG: Color = TEXT;
pub const LIVE_GUTTER_C: Color = DARK_GRAY;

// Default dark surface constants.
pub const SELECTED_BG: Color = DARK_PALETTE.selected_bg;
pub const USER_MSG_BG: Color = DARK_PALETTE.user_msg_bg;
pub const AGENT_MSG_BG: Color = DARK_PALETTE.agent_msg_bg;
pub const TOOL_PENDING_BG: Color = Color::Reset;
pub const TOOL_SUCCESS_BG: Color = DARK_PALETTE.tool_success_bg;
pub const TOOL_ERROR_BG: Color = DARK_PALETTE.tool_error_bg;
pub const ASK_BG: Color = DARK_PALETTE.ask_bg;
pub const ASK_DANGER_BG: Color = DARK_PALETTE.ask_danger_bg;
pub const PLAN_BG: Color = DARK_PALETTE.plan_bg;
pub const CODE_BLOCK_BG: Color = DARK_PALETTE.code_block_bg;
pub const CUSTOM_MSG_BG: Color = Color::Reset;

// Semantic tokens.
pub const BORDER: Color = DARK_GRAY;
pub const BORDER_ACCENT: Color = BLUE;
pub const BORDER_MUTED: Color = DARK_GRAY;
pub const SUCCESS: Color = GREEN;
pub const ERROR: Color = RED;
pub const WARNING: Color = YELLOW;
pub const MUTED: Color = GRAY;
pub const DIM: Color = DIM_GRAY;
pub const THINKING_TEXT: Color = MAGENTA;
pub const THINKING_TEXT_BRIGHT: Color = TEXT;
pub const THINKING_GUTTER: Color = MAGENTA;

pub const TOOL_LABEL: Color = CYAN;
pub const SKILL_LABEL: Color = MAGENTA;
pub const USER_PROMPT: Color = BLUE;
pub const AGENT_MSG_BORDER: Color = CYAN;
pub const AGENT_MSG_FAIL_BORDER: Color = ERROR;
pub const LIVE_TEXT: Color = LIVE_FG;
pub const LIVE_GUTTER: Color = LIVE_GUTTER_C;

pub const USER_MESSAGE_TEXT: Color = TEXT;
pub const CUSTOM_MESSAGE_TEXT: Color = TEXT;
pub const CUSTOM_MESSAGE_LABEL: Color = BLUE;
pub const TOOL_TITLE: Color = TEXT;
pub const TOOL_OUTPUT: Color = GRAY;

// Markdown tokens.
pub const MD_HEADING: Color = BLUE;
pub const MD_HEADING_SUB: Color = CYAN;
pub const MD_LINK: Color = BLUE;
pub const MD_LINK_URL: Color = DIM_GRAY;
pub const MD_CODE: Color = CYAN;
pub const MD_CODE_BLOCK: Color = TEXT;
pub const MD_CODE_BLOCK_BORDER: Color = DARK_GRAY;
pub const MD_QUOTE: Color = GRAY;
pub const MD_QUOTE_BORDER: Color = DARK_GRAY;
pub const MD_HR: Color = DARK_GRAY;
pub const MD_LIST_BULLET: Color = CYAN;

// Default dark diff tokens.
pub const TOOL_DIFF_ADDED: Color = DARK_PALETTE.tool_diff_added;
pub const TOOL_DIFF_REMOVED: Color = DARK_PALETTE.tool_diff_removed;
pub const TOOL_DIFF_CONTEXT: Color = GRAY;
pub const TOOL_DIFF_ADDED_BG: Color = DARK_PALETTE.tool_diff_added_bg;
pub const TOOL_DIFF_REMOVED_BG: Color = DARK_PALETTE.tool_diff_removed_bg;
pub const TOOL_DIFF_REMOVED_STRONG_BG: Color = DARK_PALETTE.tool_diff_removed_strong_bg;
pub const TOOL_DIFF_ADDED_STRONG_BG: Color = DARK_PALETTE.tool_diff_added_strong_bg;

// Default dark syntax highlighting RGB triples.
pub const SYNTAX_COMMENT: (u8, u8, u8) = (0x6a, 0x99, 0x55);
pub const SYNTAX_KEYWORD: (u8, u8, u8) = (0x56, 0x9c, 0xd6);
pub const SYNTAX_FUNCTION: (u8, u8, u8) = (0xdc, 0xdc, 0xaa);
pub const SYNTAX_VARIABLE: (u8, u8, u8) = (0x9c, 0xdc, 0xfe);
pub const SYNTAX_STRING: (u8, u8, u8) = (0xce, 0x91, 0x78);
pub const SYNTAX_NUMBER: (u8, u8, u8) = (0xb5, 0xce, 0xa8);
pub const SYNTAX_TYPE: (u8, u8, u8) = (0x4e, 0xc9, 0xb0);
pub const SYNTAX_OPERATOR: (u8, u8, u8) = (0xd4, 0xd4, 0xd4);
pub const SYNTAX_PUNCTUATION: (u8, u8, u8) = (0xd4, 0xd4, 0xd4);
pub const SYNTAX_DEFAULT: (u8, u8, u8) = (0xd4, 0xd4, 0xd4);

// Thinking-level accents.
pub const THINKING_OFF: Color = DARK_GRAY;
pub const THINKING_MINIMAL: Color = TEXT;
pub const THINKING_LOW: Color = TEXT;
pub const THINKING_MEDIUM: Color = CYAN;
pub const THINKING_HIGH: Color = YELLOW;
pub const THINKING_XHIGH: Color = MAGENTA;

/// Return the semantic color for a thinking level.
pub const fn thinking_color(level: Option<ThinkingLevel>) -> Color {
    match level {
        None => THINKING_OFF,
        Some(ThinkingLevel::Minimal) => THINKING_MINIMAL,
        Some(ThinkingLevel::Low) => THINKING_LOW,
        Some(ThinkingLevel::Medium) => THINKING_MEDIUM,
        Some(ThinkingLevel::High) => THINKING_HIGH,
        Some(ThinkingLevel::Xhigh) => THINKING_XHIGH,
        Some(_) => THINKING_OFF,
    }
}

pub const BASH_MODE: Color = GREEN;
