use super::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};
use tokio::io::{AsyncRead, AsyncReadExt};

#[derive(Default)]
pub(super) struct Window {
    pub prefix: String,
    pub first_bytes: usize,
    // Number of newline bytes seen. split('\n') includes one more line at EOF.
    pub newlines: usize,
}

impl Window {
    fn push(&mut self, text: &str, start: usize, end: usize) {
        // A returned line can lose one CR. Keep enough input for every CR and
        // one extra character to prove truncation, even at a UTF-8 boundary.
        const CAP: usize = DEFAULT_MAX_BYTES + DEFAULT_MAX_LINES + 8;
        for part in text.split_inclusive('\n') {
            let newline = part.ends_with('\n');
            if self.newlines == start {
                self.first_bytes += part.len() - usize::from(newline);
            }
            if (start..end).contains(&self.newlines) && self.prefix.len() < CAP {
                let keep_newline = self.newlines + 1 < end;
                let len = part.len() - usize::from(newline && !keep_newline);
                let mut n = len.min(CAP - self.prefix.len());
                while !part.is_char_boundary(n) {
                    n += 1;
                }
                self.prefix.push_str(&part[..n]);
            }
            self.newlines += usize::from(newline);
        }
    }
}

pub(super) async fn scan(
    mut reader: impl AsyncRead + Unpin,
    start: usize,
    limit: Option<usize>,
) -> std::io::Result<Window> {
    let end = start.saturating_add(limit.unwrap_or(usize::MAX));
    let mut window = Window::default();
    let mut buf = [0u8; 16 * 1024];
    let mut carry = 0;
    loop {
        let n = reader.read(&mut buf[carry..]).await?;
        let len = carry + n;
        // Incomplete code points need the next chunk before lossy decoding.
        let cut = if n == 0 {
            len
        } else {
            incomplete_suffix(&buf[..len])
        };
        window.push(&String::from_utf8_lossy(&buf[..cut]), start, end);
        if n == 0 {
            return Ok(window);
        }
        buf.copy_within(cut..len, 0);
        carry = len - cut;
    }
}

fn incomplete_suffix(buf: &[u8]) -> usize {
    for i in (buf.len().saturating_sub(3)..buf.len()).rev() {
        if buf[i] & 0xc0 != 0x80 {
            if buf[i] >= 0xc2
                && std::str::from_utf8(&buf[i..]).is_err_and(|e| e.error_len().is_none())
            {
                return i;
            }
            break;
        }
    }
    buf.len()
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn prop_read_window_matches_whole_file(
            bytes in prop::collection::vec(prop_oneof![Just(b'\n'), Just(b'\r'), any::<u8>()], 0..192),
            cut in 0..192usize, start in 0..12usize, limit in prop::option::of(0..12usize),
        ) {
            let cut = cut.min(bytes.len());
            let reader = bytes[..cut].chain(&bytes[cut..]);
            let actual = futures::executor::block_on(scan(reader, start, limit)).unwrap();
            let decoded = String::from_utf8_lossy(&bytes);
            let lines: Vec<_> = decoded.split('\n').collect();
            prop_assert_eq!(actual.newlines + 1, lines.len());
            prop_assert_eq!(actual.first_bytes, lines.get(start).map_or(0, |line| line.len()));
            let selected: Vec<_> = lines.iter().copied().skip(start).take(limit.unwrap_or(usize::MAX)).collect();
            prop_assert_eq!(actual.prefix, selected.join("\n"));
        }
    }
}
