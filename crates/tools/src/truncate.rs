//! Output truncation helpers for built-in tools.
//!
//! `read` keeps the head (first lines) and `bash` keeps the tail (last lines).
//! Both stop at whichever line-count or byte-size cap is hit first.

/// Default maximum lines before truncation.
pub const DEFAULT_MAX_LINES: usize = 2000;
/// Default maximum bytes before truncation (50 KiB).
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;
/// Maximum characters per grep match line.
pub const GREP_MAX_LINE_LENGTH: usize = 500;

/// Format a byte count as a human-readable size.
pub fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Truncate a single line to at most `max_chars` characters and append
/// `... [truncated]` when shortened. Used for grep matches to bound line width.
pub fn truncate_line(line: &str, max_chars: usize) -> (String, bool) {
    if line.chars().count() <= max_chars {
        return (line.to_string(), false);
    }
    let kept: String = line.chars().take(max_chars).collect();
    (format!("{kept}... [truncated]"), true)
}

/// Outcome of a truncation pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Truncation {
    pub text: String,
    pub truncated: bool,
    /// Lines in the returned `text`.
    pub output_lines: usize,
    /// Lines in the original input.
    pub total_lines: usize,
}

fn line_count(s: &str) -> usize {
    if s.is_empty() {
        0
    } else {
        s.lines().count()
    }
}

/// Keep the first `max_lines` lines and at most `max_bytes` bytes.
pub fn truncate_head(content: &str, max_lines: usize, max_bytes: usize) -> Truncation {
    truncate(content, max_lines, max_bytes, false)
}

/// Keep the last `max_lines` lines and at most `max_bytes` bytes.
pub fn truncate_tail(content: &str, max_lines: usize, max_bytes: usize) -> Truncation {
    truncate(content, max_lines, max_bytes, true)
}

/// One pass over the lines, and one allocation for the kept text.
///
/// The kept text is the longest run of whole lines, from the head or from the
/// tail, that is within both caps. Lines join with `\n`, so a `\r\n` ending
/// becomes `\n` and a final line ending is dropped.
fn truncate(content: &str, max_lines: usize, max_bytes: usize, tail: bool) -> Truncation {
    let total_lines = line_count(content);

    // Bytes of `kept` lines after a join, and the range of `content` that
    // holds them. A join adds one separator byte for each line after the first.
    let mut kept = 0usize;
    let mut bytes = 0usize;
    let mut fits = |line: &str| {
        let joined = bytes + line.len() + usize::from(kept > 0);
        if kept == max_lines || joined > max_bytes {
            return false;
        }
        bytes = joined;
        kept += 1;
        true
    };
    let mut text = String::new();
    if tail {
        let mut first: Option<&str> = None;
        for line in content.lines().rev() {
            if !fits(line) {
                break;
            }
            first = Some(line);
        }
        if let Some(first) = first {
            // `first` is a slice of `content`, so its offset is its start.
            let start = first.as_ptr() as usize - content.as_ptr() as usize;
            text.reserve_exact(bytes);
            push_joined(&mut text, &content[start..], kept);
        }
    } else {
        for line in content.lines() {
            if !fits(line) {
                break;
            }
        }
        text.reserve_exact(bytes);
        push_joined(&mut text, content, kept);
    }

    Truncation {
        output_lines: kept,
        total_lines,
        truncated: kept < total_lines,
        text,
    }
}

/// Append the first `count` lines of `source`, joined with `\n`.
fn push_joined(text: &mut String, source: &str, count: usize) {
    for (i, line) in source.lines().take(count).enumerate() {
        if i > 0 {
            text.push('\n');
        }
        text.push_str(line);
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use proptest::prelude::*;

    /// The implementation before the one-pass rewrite, kept as the oracle. It
    /// joins the kept lines again after each dropped line.
    fn reference(content: &str, max_lines: usize, max_bytes: usize, tail: bool) -> Truncation {
        let total_lines = line_count(content);
        let lines: Vec<&str> = content.lines().collect();
        let mut kept: Vec<&str> = if lines.len() > max_lines {
            if tail {
                lines[lines.len() - max_lines..].to_vec()
            } else {
                lines[..max_lines].to_vec()
            }
        } else {
            lines.clone()
        };
        let mut truncated = kept.len() < lines.len();
        let mut joined = kept.join("\n");
        while joined.len() > max_bytes && !kept.is_empty() {
            if tail {
                kept.remove(0);
            } else {
                kept.pop();
            }
            truncated = true;
            joined = kept.join("\n");
        }
        Truncation {
            output_lines: kept.len(),
            total_lines,
            truncated,
            text: joined,
        }
    }

    proptest! {
        /// The one-pass truncation returns what the old one returned, for any
        /// mix of line endings, empty lines, and multi-byte characters.
        #[test]
        fn prop_truncate_matches_the_reference(
            pieces in proptest::collection::vec(
                prop_oneof![
                    Just("\n".to_string()),
                    Just("\r\n".to_string()),
                    Just("\r".to_string()),
                    "[a-zé☕ ]{0,12}",
                ],
                0..40,
            ),
            max_lines in 0usize..12,
            max_bytes in 0usize..80,
        ) {
            let content: String = pieces.concat();
            for tail in [false, true] {
                prop_assert_eq!(
                    truncate(&content, max_lines, max_bytes, tail),
                    reference(&content, max_lines, max_bytes, tail),
                    "tail={} content={:?}", tail, content
                );
            }
        }
    }

    #[test]
    fn one_line_over_the_byte_cap_keeps_nothing() {
        for tail in [false, true] {
            let t = truncate("abcdefgh", 10, 4, tail);
            assert_eq!(
                (t.text.as_str(), t.output_lines, t.truncated),
                ("", 0, true)
            );
        }
    }

    #[test]
    fn tail_byte_cap_drops_the_oldest_lines() {
        let t = truncate_tail("aaaa\nbbbb\ncccc", 100, 9);
        assert_eq!(t.text, "bbbb\ncccc");
        assert!(t.truncated);
        assert_eq!((t.output_lines, t.total_lines), (2, 3));
    }

    #[test]
    fn head_keeps_first_lines() {
        let content = "a\nb\nc\nd\ne";
        let t = truncate_head(content, 3, DEFAULT_MAX_BYTES);
        assert_eq!(t.text, "a\nb\nc");
        assert!(t.truncated);
        assert_eq!(t.output_lines, 3);
        assert_eq!(t.total_lines, 5);
    }

    #[test]
    fn tail_keeps_last_lines() {
        let content = "a\nb\nc\nd\ne";
        let t = truncate_tail(content, 2, DEFAULT_MAX_BYTES);
        assert_eq!(t.text, "d\ne");
        assert!(t.truncated);
    }

    #[test]
    fn no_truncation_when_under_limits() {
        let t = truncate_head("a\nb", 10, DEFAULT_MAX_BYTES);
        assert!(!t.truncated);
        assert_eq!(t.text, "a\nb");
    }

    #[test]
    fn byte_cap_drops_lines() {
        let content = "aaaa\nbbbb\ncccc"; // 14 bytes
        let t = truncate_head(content, 100, 8);
        assert!(t.truncated);
        assert_eq!(t.text, "aaaa"); // "aaaa\nbbbb" (9 bytes) exceeds 8, so drop to "aaaa"
    }

    #[test]
    fn truncate_line_clips_long_lines() {
        let (short, was) = truncate_line("hello", 10);
        assert_eq!(short, "hello");
        assert!(!was);

        let (long, was) = truncate_line(&"x".repeat(20), 5);
        assert_eq!(long, "xxxxx... [truncated]");
        assert!(was);
    }

    #[test]
    fn format_size_is_human_readable() {
        assert_eq!(format_size(512), "512B");
        assert_eq!(format_size(2048), "2.0KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0MB");
    }
}
