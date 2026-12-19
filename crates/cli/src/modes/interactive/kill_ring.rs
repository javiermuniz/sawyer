//! Emacs-style kill ring for the editor.
//!
//! Tracks killed (deleted) text. Consecutive kills accumulate into one entry.
//! [`KillRing::peek`] reads the latest entry, and [`KillRing::rotate`] cycles
//! entries for yank-pop. Pure state, unit-tested below.

#[derive(Default)]
pub struct KillRing {
    ring: Vec<String>,
}

impl KillRing {
    /// Add killed `text` to the ring.
    ///
    /// * `prepend` — when accumulating, a backward deletion prepends (so the
    ///   killed run reads left-to-right); a forward deletion appends.
    /// * `accumulate` — merge into the most recent entry instead of pushing a
    ///   new one (set when the previous action was also a kill).
    pub fn push(&mut self, text: &str, prepend: bool, accumulate: bool) {
        if text.is_empty() {
            return;
        }
        if accumulate {
            if let Some(last) = self.ring.pop() {
                let merged = if prepend {
                    format!("{text}{last}")
                } else {
                    format!("{last}{text}")
                };
                self.ring.push(merged);
                return;
            }
        }
        self.ring.push(text.to_string());
    }

    /// The most recent entry, without modifying the ring.
    pub fn peek(&self) -> Option<&str> {
        self.ring.last().map(String::as_str)
    }

    /// Move the last entry to the front (yank-pop cycling).
    pub fn rotate(&mut self) {
        if self.ring.len() > 1 {
            if let Some(last) = self.ring.pop() {
                self.ring.insert(0, last);
            }
        }
    }

    /// Return true when the ring holds more than one entry for yank-pop cycling.
    pub fn can_rotate(&self) -> bool {
        self.ring.len() > 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_and_peek() {
        let mut r = KillRing::default();
        assert!(r.ring.is_empty());
        r.push("hello", false, false);
        assert_eq!(r.peek(), Some("hello"));
        assert_eq!(r.ring.len(), 1);
    }

    #[test]
    fn empty_text_is_ignored() {
        let mut r = KillRing::default();
        r.push("", false, false);
        assert!(r.ring.is_empty());
    }

    #[test]
    fn accumulate_appends_on_forward_kill() {
        let mut r = KillRing::default();
        r.push("foo", false, false);
        r.push("bar", false, true); // forward deletion: append
        assert_eq!(r.peek(), Some("foobar"));
        assert_eq!(r.ring.len(), 1);
    }

    #[test]
    fn accumulate_prepends_on_backward_kill() {
        let mut r = KillRing::default();
        r.push("bar", true, false);
        r.push("foo", true, true); // backward deletion: prepend
        assert_eq!(r.peek(), Some("foobar"));
        assert_eq!(r.ring.len(), 1);
    }

    #[test]
    fn no_accumulate_pushes_new_entry() {
        let mut r = KillRing::default();
        r.push("a", false, false);
        r.push("b", false, false);
        assert_eq!(r.ring.len(), 2);
        assert!(r.can_rotate());
        assert_eq!(r.peek(), Some("b"));
    }

    #[test]
    fn rotate_cycles_to_older_entry() {
        let mut r = KillRing::default();
        r.push("first", false, false);
        r.push("second", false, false);
        assert_eq!(r.peek(), Some("second"));
        r.rotate();
        assert_eq!(r.peek(), Some("first"));
        r.rotate();
        assert_eq!(r.peek(), Some("second"));
    }

    #[test]
    fn rotate_noop_with_one_entry() {
        let mut r = KillRing::default();
        r.push("only", false, false);
        assert!(!r.can_rotate());
        r.rotate();
        assert_eq!(r.peek(), Some("only"));
    }
}
