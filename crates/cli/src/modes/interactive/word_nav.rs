//! Word-boundary cursor navigation for the editor.
//!
//! Uses the emacs word rule: a word is a run of alphanumeric scalars.
//! Indices are char offsets into the line (the editor's cursor unit).
//! Pure functions, unit-tested below.

/// Whether `c` counts as part of a word (alphanumeric, Unicode-aware).
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

/// Char index after moving one word backward from `cursor` in `chars`.
///
/// Skips any non-word run immediately before the cursor, then the word run, so
/// the cursor lands at the start of the preceding word.
pub fn find_word_backward(chars: &[char], cursor: usize) -> usize {
    let mut i = cursor.min(chars.len());
    // Skip non-word characters (whitespace + punctuation).
    while i > 0 && !is_word_char(chars[i - 1]) {
        i -= 1;
    }
    // Skip the word itself.
    while i > 0 && is_word_char(chars[i - 1]) {
        i -= 1;
    }
    i
}

/// Char index after moving one word forward from `cursor` in `chars`.
///
/// Skips any non-word run at the cursor, then the word run, landing the cursor
/// just past the next word.
pub fn find_word_forward(chars: &[char], cursor: usize) -> usize {
    let len = chars.len();
    let mut i = cursor.min(len);
    // Skip non-word characters (whitespace + punctuation).
    while i < len && !is_word_char(chars[i]) {
        i += 1;
    }
    // Skip the word itself.
    while i < len && is_word_char(chars[i]) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn backward_from_end_of_two_words() {
        let c = chars("hello world");
        // cursor at end (11) -> start of "world" (6)
        assert_eq!(find_word_backward(&c, 11), 6);
        // from 6 -> start of "hello" (0)
        assert_eq!(find_word_backward(&c, 6), 0);
        // already at start
        assert_eq!(find_word_backward(&c, 0), 0);
    }

    #[test]
    fn forward_from_start_of_two_words() {
        let c = chars("hello world");
        // from 0 -> end of "hello" (5)
        assert_eq!(find_word_forward(&c, 0), 5);
        // from 5 -> end of "world" (11)
        assert_eq!(find_word_forward(&c, 5), 11);
        // already at end
        assert_eq!(find_word_forward(&c, 11), 11);
    }

    #[test]
    fn skips_punctuation_runs() {
        let c = chars("a.,b");
        // from index 1 ('.'): skip non-word ".," (1->3), then word "b" (3->4)
        assert_eq!(find_word_forward(&c, 1), 4);
        assert_eq!(find_word_backward(&c, 4), 3); // from end, word "b" -> 3
        assert_eq!(find_word_backward(&c, 3), 0); // skip ".," then word "a" -> 0
    }

    #[test]
    fn unicode_word_chars() {
        let c = chars("café déjà");
        assert_eq!(find_word_forward(&c, 0), 4); // "café"
        assert_eq!(find_word_backward(&c, 9), 5); // start of "déjà"
    }
}
