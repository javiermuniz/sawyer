//! Display sanitization for untrusted text rendered into the TUI.
//!
//! Shell-command output, model text, and file diffs can contain raw ANSI escape
//! sequences and other control bytes. ratatui renders a cell's symbol verbatim,
//! so an embedded `ESC`/CSI flushed to the real terminal is re-interpreted there
//! as a cursor move / SGR / mode change — corrupting the display, and (with
//! mouse reporting enabled) leaving the terminal echoing scroll-wheel SGR
//! reports like `^[[<65;…M`. Strip escape sequences and control characters
//! before any such text becomes ratatui spans.
//!
//! The model still receives the raw bytes through the agent message path.
//! Only rendered TUI text is sanitized here.

use std::borrow::Cow;

/// True for characters that must not reach the terminal as literal cell content.
/// Keeps `\t` and `\n` (real layout); everything else in the C0/C1 control
/// ranges, `DEL`, and the interlinear-annotation format chars (which break width
/// calculation) is removed. `\r` is treated as bad and dropped so a carriage
/// return can't rewind the cursor inside a rendered line.
fn is_bad(c: char) -> bool {
    matches!(c,
        '\u{1b}'            // ESC (handled specially: consumes the whole sequence)
        | '\r'              // CR — drop so it can't rewind within a line
        | '\u{7f}'          // DEL
        | '\u{80}'..='\u{9f}'   // C1 controls
        | '\u{fff9}'..='\u{fffb}' // interlinear annotation marks (crash width calc)
    ) || ((c as u32) < 0x20 && c != '\t' && c != '\n')
}

/// Strip ANSI/OSC/CSI escape sequences and control characters from `s`, leaving
/// only printable text plus `\t`/`\n`. Returns the input unchanged (borrowed)
/// when it's already clean — the common case on the render-ingestion path.
///
/// Stateless: it takes one complete string. A sequence split across two calls
/// is not stitched, so callers pass whole text, not stream chunks. Splitting
/// between complete sequences gives the same result as one call.
pub fn for_display(s: &str) -> Cow<'_, str> {
    if !s.chars().any(is_bad) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => skip_escape(&mut chars),
            '\u{9b}' => skip_csi(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => {
                skip_string(&mut chars, c == '\u{9d}');
            }
            '\n' | '\t' => out.push(c),
            _ if is_bad(c) => {} // CR, other C0/C1, DEL, format marks: drop
            _ => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// Consume an escape sequence whose leading `ESC` was just read, so none of its
/// bytes survive into rendered content. Handles the forms that actually show up
/// in command output: CSI (`ESC [ … <final 0x40–0x7e>`, e.g. SGR colors, cursor
/// moves, mouse reports), OSC (`ESC ] … <BEL | ESC \>`, e.g. window titles), and
/// character-set/designation escapes and short two-character escapes (`ESC <byte>`).
/// Malformed/truncated sequences
/// degrade gracefully by consuming up to a plausible terminator.
fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.peek().copied() {
        Some('[') => {
            chars.next(); // '['
            skip_csi(chars);
        }
        Some(kind @ (']' | 'P' | 'X' | '^' | '_')) => {
            chars.next();
            skip_string(chars, kind == ']');
        }
        Some('\u{20}'..='\u{2f}') => {
            // ESC intermediate(s) final, e.g. ESC ( B selects ASCII. Leaving
            // the final byte behind would inject a visible B into tool output.
            while chars
                .peek()
                .is_some_and(|c| ('\u{20}'..='\u{2f}').contains(c))
            {
                chars.next();
            }
            if chars
                .peek()
                .is_some_and(|c| ('\u{30}'..='\u{7e}').contains(c))
            {
                chars.next();
            }
        }
        Some(_) => {
            chars.next(); // two-char escape: drop the following byte too
        }
        None => {} // lone trailing ESC
    }
}

fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    for c in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&c) {
            break;
        }
    }
}

fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, osc: bool) {
    let mut prev_esc = false;
    for c in chars.by_ref() {
        if (osc && c == '\u{07}') || c == '\u{9c}' || (prev_esc && c == '\\') {
            break;
        }
        prev_esc = c == '\u{1b}';
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;

    #[test]
    fn clean_text_is_borrowed_unchanged() {
        let s = "plain text\nwith\ttabs and ünïcödé";
        assert!(matches!(for_display(s), Cow::Borrowed(_)));
        assert_eq!(for_display(s), s);
    }

    #[test]
    fn strips_sgr_color_codes() {
        // `grep --color=always` style output.
        let s = "\u{1b}[1;31mERROR\u{1b}[0m: nope";
        assert_eq!(for_display(s), "ERROR: nope");
    }

    #[test]
    fn strips_leaked_sgr_mouse_report() {
        // The exact sequence seen in the bug: an SGR wheel report. It must never
        // render as literal text.
        let s = "before\u{1b}[<65;24;29Mafter";
        assert_eq!(for_display(s), "beforeafter");
    }

    #[test]
    fn strips_osc_window_title() {
        let s = "\u{1b}]0;my title\u{07}body";
        assert_eq!(for_display(s), "body");
        // OSC terminated by ST (ESC backslash) instead of BEL.
        let s2 = "\u{1b}]0;t\u{1b}\\body";
        assert_eq!(for_display(s2), "body");
    }

    #[test]
    fn drops_bare_control_chars_but_keeps_tab_and_newline() {
        let s = "a\u{0}b\u{7}c\u{8}d\te\nf";
        assert_eq!(for_display(s), "abcd\te\nf");
    }

    #[test]
    fn drops_carriage_returns() {
        // CRLF collapses to LF; a bare CR (progress-bar redraw) is removed so it
        // can't rewind the cursor mid-line.
        assert_eq!(for_display("line1\r\nline2"), "line1\nline2");
        assert_eq!(for_display("100%\rdone"), "100%done");
    }

    #[test]
    fn drops_lone_trailing_escape() {
        assert_eq!(for_display("text\u{1b}"), "text");
    }

    #[test]
    fn strips_two_char_escape() {
        // ESC c (full reset) — drop both bytes.
        assert_eq!(for_display("x\u{1b}cy"), "xy");
    }

    #[test]
    fn strips_control_strings_and_eight_bit_sequences() {
        for prefix in [
            "\u{1b}P", "\u{1b}X", "\u{1b}^", "\u{1b}_", "\u{90}", "\u{98}", "\u{9e}", "\u{9f}",
        ] {
            assert_eq!(
                for_display(&format!("before{prefix}payload\u{1b}\\after")),
                "beforeafter"
            );
        }
        assert_eq!(for_display("a\u{9b}31mred\u{9b}0mz"), "aredz");
        assert_eq!(for_display("a\u{9d}title\u{07}z"), "az");
        assert_eq!(for_display("a\u{1b}Punfinished"), "a");
        assert_eq!(for_display("a\u{1b}(Bz"), "az");
    }

    /// Regression: an OSC closed by the C1 ST (U+009C) ends there. Before the
    /// fix the loop ran to the end of the string and swallowed the text.
    #[test]
    fn osc_ends_at_c1_string_terminator() {
        assert_eq!(for_display("a\u{1b}]0;title\u{9c}body"), "abody");
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        /// The OSC terminators `skip_escape` accepts.
        const TERMINATORS: [&str; 3] = ["\u{07}", "\u{1b}\\", "\u{9c}"];

        /// One complete unit of terminal output: clean text, a control
        /// character, or a whole escape sequence.
        fn unit() -> impl Strategy<Value = String> {
            prop_oneof![
                "[a-zA-Z0-9 ;\\\\\\[\\]\t\n]{0,8}",
                "[^\u{0}-\u{1f}\u{7f}-\u{9f}\u{fff9}-\u{fffb}]{0,8}",
                prop::sample::select(vec!["\r", "\u{7}", "\u{0}", "\u{7f}", "\u{9c}"])
                    .prop_map(str::to_owned),
                "[0-9;<]{0,6}[@-~]".prop_map(|p| format!("\u{1b}[{p}")),
                ("[^\u{7}\u{1b}\u{9c}]{0,8}", 0..TERMINATORS.len())
                    .prop_map(|(b, t)| format!("\u{1b}]{b}{}", TERMINATORS[t])),
                "[^\\[\\]PX^_\u{1b}\u{20}-\u{2f}]".prop_map(|c| format!("\u{1b}{c}")),
            ]
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(256))]

            /// The output holds no character `is_bad` flags, for any input.
            #[test]
            fn prop_output_has_no_control_chars(s in any::<String>()) {
                prop_assert!(!for_display(&s).chars().any(is_bad));
            }

            /// The same, for input built from real escape sequences.
            #[test]
            fn prop_output_of_sequences_has_no_control_chars(
                units in proptest::collection::vec(unit(), 0..12),
            ) {
                let s = units.concat();
                prop_assert!(!for_display(&s).chars().any(is_bad));
            }

            /// A second pass changes nothing and borrows.
            #[test]
            fn prop_idempotent(
                units in proptest::collection::vec(unit(), 0..12),
                tail in any::<String>(),
            ) {
                let s = units.concat() + &tail;
                let once = for_display(&s).into_owned();
                let twice = for_display(&once);
                prop_assert!(matches!(twice, Cow::Borrowed(_)));
                prop_assert_eq!(twice.as_ref(), once.as_str());
            }

            /// Cutting between complete units gives the same text as one call.
            #[test]
            fn prop_split_between_units_is_invariant(
                units in proptest::collection::vec(unit(), 0..12),
                cut in any::<usize>(),
            ) {
                let at = cut % (units.len() + 1);
                let (a, b) = (units[..at].concat(), units[at..].concat());
                let joined = for_display(&a).into_owned() + &for_display(&b);
                let whole = units.concat();
                prop_assert_eq!(for_display(&whole), joined);
            }

            /// An OSC ends at each terminator. The text after it survives.
            #[test]
            fn prop_osc_ends_at_each_terminator(
                body in "[^\u{7}\u{1b}\u{9c}]{0,16}",
                term in 0..TERMINATORS.len(),
                tail in "[a-z ]{0,8}",
            ) {
                let s = format!("x\u{1b}]{body}{}{tail}", TERMINATORS[term]);
                prop_assert_eq!(for_display(&s), format!("x{tail}"));
            }
        }
    }
}
