//! The word-level diff engine for `edit`/`write` tool blocks: tokenize,
//! LCS-pair the old/new lines, and render capped, width-aware diff rows
//! with intra-line change highlighting. Pure algorithm + row rendering;
//! no `App` state.

use super::tool_frame::ToolFrame;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use super::theme;

/// Max lines shown per side of a diff block before truncating.
pub(crate) const DIFF_CAP: usize = 40;

/// Above this many `old × new` line cells, skip the O(n·m) line-pairing +
/// per-line [`word_diff`] and fall back to whole-line highlighting. This bounds
/// the CPU and transient memory a pathologically large `edit`/`write` diff can
/// spend on the render thread — intra-line highlighting is a nicety that isn't
/// worth stalling the TUI for. See [`should_word_diff`].
pub(crate) const WORD_DIFF_CELL_BUDGET: usize = 20_000;

/// Whether a diff with `old_len` removed and `new_len` added lines is small
/// enough to word-diff (see [`WORD_DIFF_CELL_BUDGET`]); above the budget we
/// render whole-line highlights instead.
pub(crate) fn should_word_diff(old_len: usize, new_len: usize) -> bool {
    old_len.saturating_mul(new_len) <= WORD_DIFF_CELL_BUDGET
}

/// A contiguous run of one diff line: `text` plus whether it differs from the
/// counterpart line. `changed` drives the background (strong vs. dim); the
/// foreground stays the side's red/green. Produced by [`word_diff`].
pub(crate) struct Seg<'a> {
    pub(crate) text: &'a str,
    pub(crate) changed: bool,
}

/// Split `line` into word-boundary tokens: maximal runs of one character class
/// — word (`char::is_alphanumeric` or `_`), whitespace, or other. Concatenating
/// the tokens reproduces `line` exactly, and every slice falls on a UTF-8 char
/// boundary. Sole caller: [`word_diff`].
pub(crate) fn tokenize(line: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut cur: Option<u8> = None;
    for (i, ch) in line.char_indices() {
        let class = if ch.is_alphanumeric() || ch == '_' {
            0
        } else if ch.is_whitespace() {
            1
        } else {
            2
        };
        if cur.is_some_and(|c| c != class) {
            tokens.push(&line[start..i]);
            start = i;
        }
        cur = Some(class);
    }
    if !line.is_empty() {
        tokens.push(&line[start..]);
    }
    tokens
}

/// Word-diff two lines, returning `(removed_segments, added_segments)`.
/// Tokenizes both ([`tokenize`]), strips the common token prefix and (non-
/// overlapping) common token suffix, and marks the differing middle. Each side
/// coalesces to at most three [`Seg`]s (unchanged prefix, changed middle,
/// unchanged suffix); identical lines yield a single unchanged `Seg`.
pub(crate) fn word_diff<'a>(old: &'a str, new: &'a str) -> (Vec<Seg<'a>>, Vec<Seg<'a>>) {
    let ot = tokenize(old);
    let nt = tokenize(new);
    // Common token prefix.
    let mut p = 0;
    while p < ot.len() && p < nt.len() && ot[p] == nt[p] {
        p += 1;
    }
    // Common token suffix, not overlapping the prefix on either side.
    let mut s = 0;
    while s < ot.len() - p && s < nt.len() - p && ot[ot.len() - 1 - s] == nt[nt.len() - 1 - s] {
        s += 1;
    }
    // Build one side's segments from its original slice: unchanged prefix bytes,
    // the changed middle, unchanged suffix bytes. Prefix/suffix token counts are
    // equality-based, so they are identical for both sides.
    let side = |line: &'a str, toks: &[&'a str]| -> Vec<Seg<'a>> {
        let pre_end: usize = toks[..p].iter().map(|t| t.len()).sum();
        let suf_len: usize = toks[toks.len() - s..].iter().map(|t| t.len()).sum();
        let suf_start = line.len() - suf_len;
        let mut segs = Vec::new();
        if p > 0 {
            segs.push(Seg {
                text: &line[..pre_end],
                changed: false,
            });
        }
        if pre_end < suf_start {
            segs.push(Seg {
                text: &line[pre_end..suf_start],
                changed: true,
            });
        }
        if s > 0 {
            segs.push(Seg {
                text: &line[suf_start..],
                changed: false,
            });
        }
        segs
    };
    (side(old, &ot), side(new, &nt))
}

/// Align `old` lines to `new` lines by a longest-common-subsequence pass and
/// return, per side, the counterpart line to word-diff against. `None` means the
/// line has no counterpart (a pure insertion/deletion) and is highlighted end to
/// end. Identical (LCS-anchored) lines get themselves as counterpart → no
/// highlight; replaced runs are paired positionally by [`pair_run`].
pub(crate) fn pair_lines<'a>(
    old: &[&'a str],
    new: &[&'a str],
) -> (Vec<Option<&'a str>>, Vec<Option<&'a str>>) {
    let (n, m) = (old.len(), new.len());
    let mut old_cp: Vec<Option<&'a str>> = vec![None; n];
    let mut new_cp: Vec<Option<&'a str>> = vec![None; m];
    // Bottom-up LCS: dp[i][j] = LCS length of old[i..] and new[j..].
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if old[i] == new[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    // Forward walk: anchor equal lines to themselves, and buffer the intervening
    // deleted/inserted indices to pair positionally at each anchor.
    let mut dels: Vec<usize> = Vec::new();
    let mut ins: Vec<usize> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old[i] == new[j] {
            pair_run(&dels, &ins, old, new, &mut old_cp, &mut new_cp);
            dels.clear();
            ins.clear();
            old_cp[i] = Some(new[j]);
            new_cp[j] = Some(old[i]);
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            dels.push(i);
            i += 1;
        } else {
            ins.push(j);
            j += 1;
        }
    }
    while i < n {
        dels.push(i);
        i += 1;
    }
    while j < m {
        ins.push(j);
        j += 1;
    }
    pair_run(&dels, &ins, old, new, &mut old_cp, &mut new_cp);
    (old_cp, new_cp)
}

/// Pair one replace-run for word-diffing: the k-th deleted line is matched to
/// the k-th inserted line; surplus deletions/insertions stay `None` (rendered
/// whole). Helper for [`pair_lines`].
pub(crate) fn pair_run<'a>(
    dels: &[usize],
    ins: &[usize],
    old: &[&'a str],
    new: &[&'a str],
    old_cp: &mut [Option<&'a str>],
    new_cp: &mut [Option<&'a str>],
) {
    for t in 0..dels.len().min(ins.len()) {
        old_cp[dels[t]] = Some(new[ins[t]]);
        new_cp[ins[t]] = Some(old[dels[t]]);
    }
}

/// Render a stacked word-level diff: all removed (`old`) lines, then all added
/// (`new`) lines. Lines are first aligned by [`pair_lines`]; each row is either
/// word-diffed against its counterpart ([`word_diff`]) or, when unpaired,
/// highlighted whole. Preserves the [`DIFF_CAP`] per-side cap and the width-
/// independent one-Span-per-[`Seg`] output.
pub(super) fn push_diff(frame: &mut ToolFrame, old: &str, new: &str) {
    let old_rows: Vec<&str> = old.lines().filter(|l| !l.is_empty()).collect();
    let new_rows: Vec<&str> = new.lines().filter(|l| !l.is_empty()).collect();
    // A pathologically large diff (e.g. a multi-thousand-line `write`) would make
    // the O(n·m) pairing + per-line word-diff stall the render thread, so above a
    // budget we skip pairing entirely: every row stays unpaired (`None`) and is
    // highlighted whole — the same fallback the unpaired path already renders.
    let (old_cp, new_cp) = if should_word_diff(old_rows.len(), new_rows.len()) {
        pair_lines(&old_rows, &new_rows)
    } else {
        (vec![None; old_rows.len()], vec![None; new_rows.len()])
    };
    // Removed rows: word-diff against the paired new line, else highlight whole.
    let removed: Vec<Vec<Seg>> = old_rows
        .iter()
        .enumerate()
        .map(|(i, &row)| match old_cp[i] {
            Some(o) => word_diff(row, o).0,
            None => vec![Seg {
                text: row,
                changed: true,
            }],
        })
        .collect();
    // Added rows: word-diff the paired old line against this row, else whole.
    let added: Vec<Vec<Seg>> = new_rows
        .iter()
        .enumerate()
        .map(|(j, &row)| match new_cp[j] {
            Some(o) => word_diff(o, row).1,
            None => vec![Seg {
                text: row,
                changed: true,
            }],
        })
        .collect();
    let palette = theme::palette();
    push_diff_block(
        frame,
        &removed,
        DiffRowStyle {
            marker: "- ",
            fg: palette.tool_diff_removed,
            base_bg: palette.tool_diff_removed_bg,
            strong_bg: palette.tool_diff_removed_strong_bg,
        },
    );
    push_diff_block(
        frame,
        &added,
        DiffRowStyle {
            marker: "+ ",
            fg: palette.tool_diff_added,
            base_bg: palette.tool_diff_added_bg,
            strong_bg: palette.tool_diff_added_strong_bg,
        },
    );
}

/// Visual palette and gutter marker for one side of a stacked diff.
struct DiffRowStyle {
    marker: &'static str,
    fg: Color,
    base_bg: Color,
    strong_bg: Color,
}

/// Emit one side of a stacked diff from precomputed [`Seg`] rows, capped at
/// [`DIFF_CAP`] logical rows.
fn push_diff_block(frame: &mut ToolFrame, rows: &[Vec<Seg<'_>>], style: DiffRowStyle) {
    let mut band = Style::default().fg(style.fg);
    if let Some(bg) = theme::surface(style.base_bg) {
        band = band.bg(bg);
    }
    let strong_bg = theme::surface(style.strong_bg);
    for row in rows.iter().take(DIFF_CAP) {
        let spans = row
            .iter()
            .map(|seg| {
                let span_style = if seg.changed {
                    match strong_bg {
                        Some(bg) => band.bg(bg),
                        None => band.add_modifier(ratatui::style::Modifier::BOLD),
                    }
                } else {
                    band
                };
                Span::styled(seg.text.to_owned(), span_style)
            })
            .collect::<Vec<_>>();
        frame.diff_row(style.marker, Line::from(spans), band);
    }
    if rows.len() > DIFF_CAP {
        frame.row(Line::from(Span::styled(
            format!("… {} more", rows.len() - DIFF_CAP),
            Style::default().fg(theme::MUTED),
        )));
    }
}
