use super::super::app::{ActiveTurn, AppInit, PendingPlan, SubagentView};
use super::super::word_diff::{should_word_diff, word_diff};
use super::*;

const DOCK_H: u16 = 12;

fn turn_with(init: impl FnOnce(&mut ActiveTurn)) -> Option<ActiveTurn> {
    let mut turn = ActiveTurn::unclocked();
    init(&mut turn);
    Some(turn)
}

#[test]
fn window_options_keeps_cursor_visible_and_fits_budget() {
    // All single-row options, budget 3: a 5-item list windows to 3 around the
    // cursor.
    let h = [1usize, 1, 1, 1, 1];
    // Cursor at the top: shows the first 3.
    assert_eq!(window_options(&h, 0, 3), (0, 3));
    // Cursor at the bottom: shows the last 3 (cursor stays visible).
    let (s, e) = window_options(&h, 4, 3);
    assert!(s <= 4 && e == 5 && e - s == 3, "got ({s},{e})");
    // Everything fits when the budget is large.
    assert_eq!(window_options(&h, 2, 10), (0, 5));
    // Degenerate budgets never panic.
    assert_eq!(window_options(&h, 2, 0), (0, 0));
    assert_eq!(window_options(&[], 0, 3), (0, 0));
}

#[test]
fn window_options_does_not_split_a_label_detail_block() {
    // Each option is 2 rows (label + detail). Budget 3 fits exactly one whole
    // block (never 1.5).
    let h = [2usize, 2, 2];
    let (s, e) = window_options(&h, 1, 3);
    assert_eq!(e - s, 1, "only one 2-row block fits in 3 rows: ({s},{e})");
    assert!(s <= 1 && 1 < e, "cursor stays visible");
    // Budget 4 fits two whole blocks.
    let (s, e) = window_options(&h, 0, 4);
    assert_eq!((s, e), (0, 2));
}

#[test]
fn compact_count_formats() {
    assert_eq!(compact_count(900), "900");
    assert_eq!(compact_count(1500), "1.5k");
    assert_eq!(compact_count(12000), "12k");
    assert_eq!(compact_count(1_200_000), "1.2M");
}

#[test]
fn diff_item_renders_minus_and_plus_lines() {
    let mut out = Vec::new();
    render_item(
        &Item::Diff {
            label: None,
            path: "a.rs".into(),
            old: "x\n".into(),
            new: "y\n".into(),
        },
        false,
        &mut out,
    );
    let joined: String = out
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(joined.contains("a.rs"));
    assert!(joined.contains("- x"));
    assert!(joined.contains("+ y"));
}

#[test]
fn diff_header_shows_frame_and_diffstat() {
    let mut out = Vec::new();
    render_item(
        &Item::Diff {
            label: Some("edit Updating the test fixture".into()),
            path: "a.rs".into(),
            old: "x\ny\n".into(),
            new: "z\n".into(),
        },
        false,
        &mut out,
    );
    let joined: String = out
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(joined.contains("edit Updating the test fixture"));
    assert!(joined.contains("╭─ a.rs"), "framed header: {joined:?}");
    assert!(joined.contains("+1"), "added count: {joined:?}");
    assert!(joined.contains("−2"), "removed count: {joined:?}");
    assert!(joined.contains("╰─"), "closing cap: {joined:?}");
}

// --- M4: word-level intra-line diff highlighting ---

fn render_diff(out: &mut Vec<Line<'static>>, old: &str, new: &str, width: usize) {
    let mut frame = ToolFrame::open(out, width, Line::default());
    push_diff(&mut frame, old, new);
    frame.close();
}

/// Background of the first span whose exact text is `text`, searched only on
/// lines whose gutter (first span) contains `gutter` (`"-"` removed / `"+"`
/// added) — so an identical token on the opposite side isn't matched first.
fn content_bg(out: &[Line], gutter: &str, text: &str) -> Option<Color> {
    out.iter()
        .filter(|l| {
            l.spans
                .first()
                .is_some_and(|s| s.content.as_ref().contains(gutter))
        })
        .flat_map(|l| l.spans.iter())
        .find(|s| s.content.as_ref() == text)
        .and_then(|s| s.style.bg)
}

#[test]
fn word_diff_highlights_changed_tokens_only() {
    let (rm, ad) = word_diff("let x = foo();", "let x = bar();");
    assert!(rm.iter().any(|s| s.text == "foo" && s.changed));
    assert!(ad.iter().any(|s| s.text == "bar" && s.changed));
    // The shared prefix "let x = " and suffix "();" carry no highlight.
    for s in &rm {
        if s.text != "foo" {
            assert!(
                !s.changed,
                "removed prefix/suffix highlighted: {:?}",
                s.text
            );
        }
    }
    for s in &ad {
        if s.text != "bar" {
            assert!(!s.changed, "added prefix/suffix highlighted: {:?}", s.text);
        }
    }
}

#[test]
fn word_diff_identical_line_has_no_highlight() {
    let (rm, ad) = word_diff("same line", "same line");
    assert_eq!(rm.len(), 1, "identical line coalesces to one seg");
    assert_eq!(ad.len(), 1);
    assert!(rm.iter().all(|s| !s.changed));
    assert!(ad.iter().all(|s| !s.changed));
}

#[test]
fn pure_insertion_renders_fully_added() {
    // "bar" is an unpaired insertion → whole-highlighted (strong bg); "foo"
    // is LCS-anchored on the added side → no highlight (dim bg). Pairing thus
    // prevents over-highlighting a line that didn't actually change.
    let mut out = Vec::new();
    render_diff(&mut out, "foo\n", "foo\nbar\n", 0);
    assert_eq!(
        content_bg(&out, "+", "bar"),
        Some(theme::TOOL_DIFF_ADDED_STRONG_BG),
        "inserted line is fully highlighted"
    );
    assert_eq!(
        content_bg(&out, "+", "foo"),
        Some(theme::TOOL_DIFF_ADDED_BG),
        "anchored line keeps the dim line bg"
    );
}

#[test]
fn diff_pair_renders_mixed_bg() {
    // A replaced pair word-diffs: only "foo" gets the strong bg; the shared
    // "let x = " prefix keeps the dim line bg.
    let mut out = Vec::new();
    render_diff(&mut out, "let x = foo();\n", "let x = bar();\n", 0);
    assert_eq!(
        content_bg(&out, "-", "foo"),
        Some(theme::TOOL_DIFF_REMOVED_STRONG_BG),
        "changed token gets the strong bg"
    );
    assert_eq!(
        content_bg(&out, "-", "let x = "),
        Some(theme::TOOL_DIFF_REMOVED_BG),
        "unchanged prefix keeps the dim line bg"
    );
}

#[test]
fn large_diff_falls_back_to_whole_line_highlight() {
    // Above the cell budget, pairing/word-diff is skipped: every row renders
    // as a single whole-line strong-bg span (no intra-line highlight), and it
    // must not stall or panic. 200×200 = 40k cells > WORD_DIFF_CELL_BUDGET.
    assert!(should_word_diff(40, 40));
    assert!(!should_word_diff(200, 200));
    assert!(should_word_diff(usize::MAX, 0)); // saturating_mul guard
    let old: String = (0..200).map(|i| format!("old line {i}\n")).collect();
    let new: String = (0..200).map(|i| format!("new line {i}\n")).collect();
    let mut out = Vec::new();
    render_diff(&mut out, &old, &new, 0); // must not panic
                                          // First removed row is highlighted whole (fallback), not word-diffed.
    assert_eq!(
        content_bg(&out, "-", "old line 0"),
        Some(theme::TOOL_DIFF_REMOVED_STRONG_BG),
        "fallback highlights the whole line"
    );
}

/// Total display width of a rendered line's spans.
fn line_width(line: &Line) -> usize {
    line.spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

#[test]
fn unicode_diff_reflow_keeps_markers_and_band_width() {
    let path = "界/".repeat(30);
    for width in [16, 100] {
        let mut rows = Vec::new();
        render_diff(&mut rows, &path, "", width);
        let band: Vec<_> = rows
            .iter()
            .filter(|r| r.spans[0].style.bg.is_some())
            .collect();
        assert!(band.iter().all(|r| line_width(r) == width));
        assert_eq!(band[0].spans[0].content, "│ - ");
        assert!(band.iter().skip(1).all(|r| r.spans[0].content == "│   "));
        let content: String = band
            .iter()
            .flat_map(|r| &r.spans)
            .filter(|s| s.style.bg == Some(theme::TOOL_DIFF_REMOVED_STRONG_BG))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(content, path);
    }
}

#[test]
fn diff_rows_fill_background_to_width() {
    // With a real width, every ± row reaches exactly `width` columns and ends
    // in a base-bg pad span so the highlight band runs to the edge.
    let mut out = Vec::new();
    let width = 40;
    render_diff(&mut out, "let x = foo();\n", "let x = bar();\n", width);
    let rows: Vec<&Line> = out
        .iter()
        .filter(|l| {
            l.spans
                .first()
                .is_some_and(|s| s.content.as_ref().starts_with('│'))
        })
        .collect();
    assert!(!rows.is_empty(), "got diff rows");
    for row in rows {
        assert_eq!(line_width(row), width, "row fills to width");
        let last = row.spans.last().unwrap();
        assert!(
            last.content.chars().all(|c| c == ' '),
            "row ends in a padding span: {:?}",
            last.content
        );
        let base = if row.spans[0].content.contains('-') {
            theme::TOOL_DIFF_REMOVED_BG
        } else {
            theme::TOOL_DIFF_ADDED_BG
        };
        assert_eq!(last.style.bg, Some(base), "pad carries the base band bg");
    }
}

#[test]
fn diff_changed_token_bg_survives_full_bleed() {
    // Full-bleed padding must not disturb the per-token strong-bg highlight.
    let mut out = Vec::new();
    render_diff(&mut out, "let x = foo();\n", "let x = bar();\n", 40);
    assert_eq!(
        content_bg(&out, "-", "foo"),
        Some(theme::TOOL_DIFF_REMOVED_STRONG_BG),
    );
    assert_eq!(
        content_bg(&out, "+", "bar"),
        Some(theme::TOOL_DIFF_ADDED_STRONG_BG),
    );
}

#[test]
fn over_wide_diff_row_hard_wraps_into_solid_band() {
    // A row longer than the content area wraps onto a continuation gutter;
    // every visual row still fills to the edge with the band bg.
    let mut out = Vec::new();
    let width = 20;
    let long = "a".repeat(60);
    render_diff(&mut out, &format!("{long}\n"), "", width);
    let rows: Vec<&Line> = out
        .iter()
        .filter(|l| {
            l.spans
                .first()
                .is_some_and(|s| s.content.as_ref().starts_with('│'))
        })
        .collect();
    assert!(
        rows.len() > 1,
        "one logical row wrapped to several visual rows"
    );
    for row in &rows {
        assert_eq!(line_width(row), width, "each wrapped row fills to width");
    }
    // First row carries the `-` sign; wrapped rows use the blank gutter.
    assert!(rows[0].spans[0].content.contains('-'));
    assert!(!rows[1].spans[0].content.contains('-'));
}

#[test]
fn generic_results_reflow_without_losing_content_or_repeating_labels() {
    use sawyer_agent::{AgentEvent, AgentToolResult};
    let path = format!("/tmp/{}/result", "界👩‍💻".repeat(12));
    for name in [
        "start_worktree",
        "ledger_read",
        "branch_brief",
        "unknown_tool",
    ] {
        let mut app = app_with(vec![]);
        app.on_agent_event(&AgentEvent::ToolExecutionStart {
            tool_call_id: "1".into(),
            tool_name: name.into(),
            args: serde_json::json!({}),
        });
        app.on_agent_event(&AgentEvent::ToolExecutionEnd {
            tool_call_id: "1".into(),
            tool_name: name.into(),
            result: AgentToolResult::text(format!("  path:\n\n{path}")),
            is_error: false,
        });
        let mut cache = TranscriptCache::default();
        for width in [100, 20] {
            let (rows, reset) = drain_to_scrollback(&app, &mut cache, width);
            assert_eq!(reset, width == 20);
            assert!(rows.iter().all(|r| line_width(r) <= width as usize));
            let text: Vec<_> = rows.iter().map(line_text).collect();
            let joined = text.concat();
            assert_eq!(joined.matches(name).count(), 1, "{joined}");
            assert_eq!(joined.matches('╭').count(), 1);
            assert_eq!(joined.matches('╰').count(), 1);
            let body: Vec<_> = text
                .iter()
                .filter_map(|s| s.strip_prefix("  │ ").map(str::trim_end))
                .collect();
            assert_eq!(&body[..2], &["  path:", ""]);
            assert_eq!(body[2..].concat(), path);
        }
    }
}

#[test]
fn subagent_frame_keeps_status_preview_stats_and_transcript_path() {
    let path = format!("/tmp/{}/transcript", "child".repeat(10));
    for status in [SubagentStatus::Completed, SubagentStatus::Error] {
        let item = Item::SubagentNotification {
            agent_type: "Explore".into(),
            display_name: "one".into(),
            description: "lookup".into(),
            status,
            result_preview: Some("  found\n\nend".into()),
            tokens: 42,
            duration_ms: 1500,
            transcript_path: Some(path.clone()),
        };
        for width in [22, 100] {
            let mut rows = Vec::new();
            render_item_at(&item, false, width, &mut rows);
            assert!(rows.iter().all(|r| line_width(r) <= width));
            let text: Vec<_> = rows.iter().map(line_text).collect();
            assert!(text[0].starts_with("  ╭─ "));
            let cap = text.iter().position(|s| s == "  ╰─").unwrap();
            let content: String = rows[..cap]
                .iter()
                .flat_map(|row| row.spans.iter().skip(2))
                .map(|span| span.content.as_ref())
                .collect();
            assert!(content.contains(status_label(status)));
            assert!(
                content.contains(&format!("lookup  foundend42 tok · 1.5s · {path}")),
                "{content}"
            );
            assert!(text.iter().any(|s| s == "  │ "));
        }
    }
}

#[test]
fn tool_result_truncates_unless_expanded() {
    let output = (0..20)
        .map(|i| format!("line{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut collapsed = Vec::new();
    render_item(
        &Item::ToolResult {
            output: output.clone(),
            is_error: false,
            summary: None,
            collapsed: None,
            command: None,
            detail: ToolDetail::Plain,
        },
        false,
        &mut collapsed,
    );
    let joined: String = collapsed
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(joined.contains("more lines"), "collapsed shows a hint");

    let mut expanded = Vec::new();
    render_item(
        &Item::ToolResult {
            output,
            is_error: false,
            summary: None,
            collapsed: None,
            command: None,
            detail: ToolDetail::Plain,
        },
        true,
        &mut expanded,
    );
    assert!(expanded.len() > collapsed.len());
}

#[test]
fn tool_line_splits_name_and_args() {
    let mut out = Vec::new();
    render_item(
        &Item::Tool {
            label: "bash cargo test -p sawyer-cli".to_string(),
        },
        false,
        &mut out,
    );
    let spans = &out[0].spans;
    // `⏺ <name>` in the tool-label color; the arg summary stays muted.
    assert!(spans[0].content.starts_with("• bash"));
    assert_eq!(spans[0].style.fg, Some(theme::TOOL_LABEL));
    assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
    assert!(!spans[1].style.add_modifier.contains(Modifier::BOLD));
    assert_eq!(spans[1].content, " cargo test -p sawyer-cli");
    assert_eq!(spans[1].style.fg, Some(theme::MUTED));
}

#[test]
fn tool_result_summary_is_exit_code_colored() {
    let mut ok = Vec::new();
    render_item(
        &Item::ToolResult {
            output: String::new(),
            is_error: false,
            summary: Some("291 passed".to_string()),
            collapsed: None,
            command: None,
            detail: ToolDetail::Plain,
        },
        false,
        &mut ok,
    );
    assert_eq!(ok[0].spans[1].style.fg, Some(theme::SUCCESS));

    let mut err = Vec::new();
    render_item(
        &Item::ToolResult {
            output: String::new(),
            is_error: true,
            summary: Some("exit 101".to_string()),
            collapsed: None,
            command: None,
            detail: ToolDetail::Plain,
        },
        false,
        &mut err,
    );
    assert_eq!(err[0].spans[1].style.fg, Some(theme::ERROR));
}

#[test]
fn collapsed_read_is_one_line_and_hides_content_until_expanded() {
    let item = Item::ToolResult {
        output: "aaa\nbbb\nccc".to_string(),
        is_error: false,
        summary: Some("3 lines".to_string()),
        collapsed: Some("read src/x.rs".to_string()),
        command: None,
        detail: ToolDetail::Read {
            highlighted: Default::default(),
            path: Some("src/x.rs".to_string()),
            offset: 1,
        },
    };
    // Collapsed: exactly one line — caret, cyan name, muted arg, green stat.
    let mut c = Vec::new();
    render_item(&item, false, &mut c);
    assert_eq!(c.len(), 1, "no file content when collapsed");
    assert_eq!(c[0].spans[0].content, "▸ ");
    assert_eq!(c[0].spans[1].content, "read");
    assert!(c[0].spans[1].style.add_modifier.contains(Modifier::BOLD));
    assert!(!c[0].spans[2].style.add_modifier.contains(Modifier::BOLD));
    assert_eq!(c[0].spans[1].style.fg, Some(theme::TOOL_LABEL));
    assert_eq!(c[0].spans[2].content, " src/x.rs");
    assert_eq!(c[0].spans[2].style.fg, Some(theme::MUTED));
    let stat = c[0].spans.last().unwrap();
    assert_eq!(stat.content, "3 lines");
    assert_eq!(stat.style.fg, Some(theme::SUCCESS));

    // Ctrl-O (expand_tools): caret flips and every content line shows.
    let mut e = Vec::new();
    render_item(&item, true, &mut e);
    assert!(line_text(&e[0]).starts_with("╭─ ▾ read"));
    let joined: String = e
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(
        joined.contains("aaa") && joined.contains("ccc"),
        "all lines shown"
    );
}

#[test]
fn collapsed_read_error_shows_red_stat_and_auto_expands() {
    let item = Item::ToolResult {
        output: "No such file or directory".to_string(),
        is_error: true,
        summary: Some("not found".to_string()),
        collapsed: Some("read nope.rs".to_string()),
        command: None,
        detail: ToolDetail::Read {
            highlighted: Default::default(),
            path: Some("nope.rs".to_string()),
            offset: 1,
        },
    };
    // Even collapsed (expand_tools == false) an error auto-expands its content
    // and the stat reads red.
    let mut out = Vec::new();
    render_item(&item, false, &mut out);
    assert_eq!(
        out[0].spans[1].content, "▾ ",
        "error auto-expands the caret"
    );
    assert_eq!(out[0].spans.last().unwrap().style.fg, Some(theme::ERROR));
    let joined: String = out
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(joined.contains("No such file"), "error body is visible");
}

#[test]
fn collapsed_bash_shows_description_status_and_command_echo() {
    let item = Item::ToolResult {
        output: "added 412 packages\n291 passed".to_string(),
        is_error: false,
        summary: Some("291 passed".to_string()),
        collapsed: Some("bash install deps and run the suite".to_string()),
        command: Some("npm ci && npm test".to_string()),
        detail: ToolDetail::Bash,
    };
    // Collapsed: one line — caret, cyan `bash`, muted description, green stat.
    // No command echo, no output.
    let mut c = Vec::new();
    render_item(&item, false, &mut c);
    assert_eq!(c.len(), 1, "collapsed bash is a single line");
    assert_eq!(c[0].spans[0].content, "$ ");
    assert_eq!(c[0].spans[0].style.fg, Some(theme::WARNING));
    assert_eq!(c[0].spans[1].content, "bash");
    assert_eq!(c[0].spans[1].style.fg, Some(theme::TOOL_LABEL));
    assert_eq!(c[0].spans[2].content, " install deps and run the suite");
    let stat = c[0].spans.last().unwrap();
    assert_eq!(stat.content, "291 passed");
    assert_eq!(stat.style.fg, Some(theme::SUCCESS));

    // Expanded: the green `$ command` echo comes first, then the output.
    let mut e = Vec::new();
    render_item(&item, true, &mut e);
    assert!(line_text(&e[0]).starts_with("╭─ ▾ bash"));
    let echo = &e[1];
    assert_eq!(line_text(echo), "│ $ npm ci && npm test");
    assert_eq!(echo.spans[1].style.fg, Some(theme::BASH_MODE));
    let joined: String = e
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(joined.contains("291 passed"), "output shown when expanded");
}

#[test]
fn collapsed_bash_error_auto_expands_with_red_status_and_command() {
    let item = Item::ToolResult {
        output: "error[E0432]: unresolved import".to_string(),
        is_error: true,
        summary: Some("exited with code 101".to_string()),
        collapsed: Some("bash run the build check".to_string()),
        command: Some("cargo check".to_string()),
        detail: ToolDetail::Bash,
    };
    // expand_tools == false, but an error auto-expands: caret flips, stat is
    // red, the command echoes, and the failure body is visible.
    let mut out = Vec::new();
    render_item(&item, false, &mut out);
    assert!(line_text(&out[0]).starts_with("╭─ ▾ bash"));
    assert_eq!(out[0].spans.last().unwrap().content, "exited with code 101");
    assert_eq!(out[0].spans.last().unwrap().style.fg, Some(theme::ERROR));
    assert_eq!(line_text(&out[1]), "│ $ cargo check");
    assert_eq!(out[1].spans[1].style.fg, Some(theme::BASH_MODE));
    let joined: String = out
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(joined.contains("E0432"), "error body is visible");
}

#[test]
fn user_is_emphasized_and_assistant_markdown_is_unadorned() {
    let mut out = Vec::new();
    render_item(&Item::User("hello\nworld".into()), false, &mut out);
    assert_eq!(out[0].spans[0].content, "❯ ");
    assert_eq!(out[0].spans[0].style.fg, Some(theme::USER_PROMPT));
    assert_eq!(out[1].spans[0].content, "  ", "continuation indents");

    let mut a = Vec::new();
    render_item(
        &Item::Assistant {
            lines: vec![Line::from("done")],
            marker: true,
        },
        false,
        &mut a,
    );
    assert_eq!(a[0].spans[0].content, "done");
}

#[test]
fn assistant_continuation_block_suppresses_marker() {
    // A follow-on block of the same reply (marker == false) renders flush-left
    // with no `⏺` glyph, so a multi-block answer shows the marker only once.
    let mut out = Vec::new();
    render_item(
        &Item::Assistant {
            lines: vec![Line::from("second block")],
            marker: false,
        },
        false,
        &mut out,
    );
    assert_eq!(out[0].spans[0].content, "second block");
    assert!(out
        .iter()
        .all(|l| l.spans.first().map(|s| s.content.as_ref()) != Some("⏺ ")));
}

#[test]
fn shortcut_hints_keep_whole_key_label_pairs() {
    let app = app_with(Vec::new());
    assert!(line_text(&shortcut_line(&app, 80)).contains("/:commands  │  @:files"));
    assert!(shortcut_line(&app, 5).spans.is_empty());
    assert_eq!(line_text(&shortcut_line(&app, 12)), "  /:commands");
}

#[test]
fn composer_shows_plan_caption_only_in_plan_mode() {
    let mut app = app_with(system_lines(1));
    let normal = buf_text(&render_dock(&app, 100, DOCK_H));
    assert!(!normal.contains(" · plan"), "no pill in normal mode");
    app.agent_mode = AgentMode::Plan;
    let plan = buf_text(&render_dock(&app, 100, DOCK_H));
    assert!(plan.contains(" · plan"), "pill shows in plan mode");
}

#[test]
fn tool_result_error_shows_tail_preview_and_expands_on_ctrl_o() {
    let output = (0..20)
        .map(|i| format!("line{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let item = Item::ToolResult {
        output: output.clone(),
        is_error: true,
        summary: None,
        collapsed: None,
        command: None,
        detail: ToolDetail::Plain,
    };

    // Collapsed errors show a muted dim hint and the last 6 lines.
    let mut collapsed = Vec::new();
    render_item(&item, false, &mut collapsed);
    let collapsed_rows: Vec<String> = collapsed.iter().map(line_text).collect();
    assert_eq!(
        collapsed_rows[1], "│ … 14 earlier lines (Ctrl-O to expand)",
        "hint appears above the visible tail: {collapsed_rows:?}"
    );
    let hint_span = &collapsed[1].spans[1];
    assert_eq!(hint_span.style.fg, Some(theme::MUTED));
    assert!(hint_span.style.add_modifier.contains(Modifier::DIM));
    for i in 0..14 {
        let needle = format!("line{i}");
        assert!(
            !collapsed_rows
                .iter()
                .any(|row| row == &format!("│ {needle}")),
            "earlier line {needle} stays hidden: {collapsed_rows:?}"
        );
    }
    for (offset, i) in (14..20).enumerate() {
        let row = &collapsed[2 + offset];
        assert_eq!(line_text(row), format!("│ line{i}"));
        assert_eq!(row.spans[1].style.fg, Some(theme::ERROR));
    }

    // Expanded errors show all 20 lines without a hint.
    let mut expanded = Vec::new();
    render_item(&item, true, &mut expanded);
    let expanded_rows: Vec<String> = expanded.iter().map(line_text).collect();
    assert!(
        !expanded_rows.iter().any(|row| row.contains("Ctrl-O")),
        "expanded error hides hint: {expanded_rows:?}"
    );
    for (offset, i) in (0..20).enumerate() {
        let row = &expanded[1 + offset];
        assert_eq!(line_text(row), format!("│ line{i}"));
        assert_eq!(row.spans[1].style.fg, Some(theme::ERROR));
    }

    // The identical output as a success truncates before line19 and shows
    // the hint.
    let mut ok = Vec::new();
    render_item(
        &Item::ToolResult {
            output,
            is_error: false,
            summary: None,
            collapsed: None,
            command: None,
            detail: ToolDetail::Plain,
        },
        false,
        &mut ok,
    );
    let ok_joined: String = ok
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(
        !ok_joined.contains("line19"),
        "success truncates at the cap"
    );
    assert!(ok_joined.contains("more lines"), "success shows the hint");
}

#[test]
fn collapsible_bash_error_shows_command_and_tail_preview() {
    let output = (0..12)
        .map(|i| format!("err{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let item = Item::ToolResult {
        output,
        is_error: true,
        summary: Some("exited with code 101".to_string()),
        collapsed: Some("bash run test suite".to_string()),
        command: Some("cargo test".to_string()),
        detail: ToolDetail::Bash,
    };

    // Collapsed bash errors keep the command echo above the hint and tail.
    let mut collapsed = Vec::new();
    render_item(&item, false, &mut collapsed);
    assert!(line_text(&collapsed[0]).starts_with("╭─ ▾ bash failed"));
    assert_eq!(
        collapsed[0].spans.last().unwrap().style.fg,
        Some(theme::ERROR)
    );
    assert_eq!(line_text(&collapsed[1]), "│ $ cargo test");
    assert_eq!(collapsed[1].spans[1].style.fg, Some(theme::BASH_MODE));
    assert_eq!(
        line_text(&collapsed[2]),
        "│ … 6 earlier lines (Ctrl-O to expand)"
    );
    assert_eq!(collapsed[2].spans[1].style.fg, Some(theme::MUTED));
    assert!(collapsed[2].spans[1]
        .style
        .add_modifier
        .contains(Modifier::DIM));
    let collapsed_rows: Vec<String> = collapsed.iter().map(line_text).collect();
    for i in 0..6 {
        assert!(!collapsed_rows.iter().any(|row| row == &format!("│ err{i}")));
    }
    for (offset, i) in (6..12).enumerate() {
        let row = &collapsed[3 + offset];
        assert_eq!(line_text(row), format!("│ err{i}"));
        assert_eq!(row.spans[1].style.fg, Some(theme::ERROR));
    }

    // Expanded bash errors show the command echo and all 12 lines.
    let mut expanded = Vec::new();
    render_item(&item, true, &mut expanded);
    assert_eq!(line_text(&expanded[1]), "│ $ cargo test");
    let expanded_rows: Vec<String> = expanded.iter().map(line_text).collect();
    assert!(!expanded_rows.iter().any(|row| row.contains("Ctrl-O")));
    for (offset, i) in (0..12).enumerate() {
        assert_eq!(expanded_rows[2 + offset], format!("│ err{i}"));
    }
}

#[test]
fn short_tool_errors_show_all_lines_without_hint() {
    for count in [1usize, 6usize] {
        let output = (0..count)
            .map(|i| format!("short{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        for collapsed in [None, Some("bash check".to_string())] {
            let item = Item::ToolResult {
                output: output.clone(),
                is_error: true,
                summary: Some("exit 1".to_string()),
                collapsed,
                command: None,
                detail: ToolDetail::Plain,
            };
            let mut out = Vec::new();
            render_item(&item, false, &mut out);
            let rows: Vec<String> = out.iter().map(line_text).collect();
            assert!(
                !rows.iter().any(|row| row.contains("Ctrl-O")),
                "short error omits hint: {rows:?}"
            );
            for i in 0..count {
                assert!(rows.iter().any(|row| row == &format!("│ short{i}")));
            }
        }
    }
}

#[test]
fn seven_line_tool_error_uses_singular_earlier_line_hint() {
    let output = (0..7)
        .map(|i| format!("row{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let item = Item::ToolResult {
        output,
        is_error: true,
        summary: None,
        collapsed: Some("read broken.rs".to_string()),
        command: None,
        detail: ToolDetail::Plain,
    };

    let mut collapsed = Vec::new();
    render_item(&item, false, &mut collapsed);
    assert_eq!(
        line_text(&collapsed[1]),
        "│ … 1 earlier line (Ctrl-O to expand)"
    );
    let rows: Vec<String> = collapsed.iter().map(line_text).collect();
    assert!(!rows.iter().any(|row| row == "│ row0"));
    for i in 1..7 {
        assert!(rows.iter().any(|row| row == &format!("│ row{i}")));
    }

    let mut expanded = Vec::new();
    render_item(&item, true, &mut expanded);
    let expanded_rows: Vec<String> = expanded.iter().map(line_text).collect();
    assert!(!expanded_rows.iter().any(|row| row.contains("Ctrl-O")));
    for i in 0..7 {
        assert!(expanded_rows.iter().any(|row| row == &format!("│ row{i}")));
    }
}

#[test]
fn standalone_error_renders_single_and_multiline_with_tail_preview() {
    // Empty error emits only the red prefix.
    let mut empty = Vec::new();
    render_item(&Item::Error(String::new()), false, &mut empty);
    assert_eq!(empty.len(), 1);
    assert_eq!(empty[0].spans.len(), 1);
    assert_eq!(empty[0].spans[0].content, "error: ");
    assert_eq!(empty[0].spans[0].style.fg, Some(theme::ERROR));

    // Single-line errors keep one red span in both states.
    for expand in [false, true] {
        let mut single = Vec::new();
        render_item(&Item::Error("connection lost".into()), expand, &mut single);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].spans.len(), 1);
        assert_eq!(single[0].spans[0].content, "error: connection lost");
        assert_eq!(single[0].spans[0].style.fg, Some(theme::ERROR));
    }

    // Short multi-line errors (6 lines) show all lines without a hint.
    let short_text = (0..6)
        .map(|i| format!("msg{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut short = Vec::new();
    render_item(&Item::Error(short_text), false, &mut short);
    assert_eq!(short.len(), 6);
    assert_eq!(line_text(&short[0]), "error: msg0");
    assert_eq!(short[0].spans[0].style.fg, Some(theme::ERROR));
    for (i, row) in short.iter().enumerate().skip(1) {
        assert_eq!(line_text(row), format!("       msg{i}"));
        assert_eq!(row.spans[0].style.fg, Some(theme::ERROR));
    }

    // Seven-line errors use the singular earlier-line hint when collapsed.
    let seven_text = (0..7)
        .map(|i| format!("s{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut seven = Vec::new();
    render_item(&Item::Error(seven_text), false, &mut seven);
    assert_eq!(seven.len(), 7);
    assert_eq!(
        line_text(&seven[0]),
        "error: … 1 earlier line (Ctrl-O to expand)"
    );
    assert_eq!(seven[0].spans[0].content, "error: ");
    assert_eq!(seven[0].spans[0].style.fg, Some(theme::ERROR));
    assert_eq!(seven[0].spans[1].style.fg, Some(theme::MUTED));
    assert!(seven[0].spans[1].style.add_modifier.contains(Modifier::DIM));

    // Long multi-line errors collapse to the last 6 lines and expand on Ctrl-O.
    let long_text = (0..10)
        .map(|i| format!("detail{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut collapsed = Vec::new();
    render_item(&Item::Error(long_text.clone()), false, &mut collapsed);
    assert_eq!(collapsed.len(), 7);
    assert_eq!(
        line_text(&collapsed[0]),
        "error: … 4 earlier lines (Ctrl-O to expand)"
    );
    assert_eq!(collapsed[0].spans[0].style.fg, Some(theme::ERROR));
    assert_eq!(collapsed[0].spans[1].style.fg, Some(theme::MUTED));
    assert!(collapsed[0].spans[1]
        .style
        .add_modifier
        .contains(Modifier::DIM));
    for (offset, i) in (4..10).enumerate() {
        assert_eq!(
            line_text(&collapsed[1 + offset]),
            format!("       detail{i}")
        );
        assert_eq!(collapsed[1 + offset].spans[0].style.fg, Some(theme::ERROR));
    }

    let mut expanded = Vec::new();
    render_item(&Item::Error(long_text), true, &mut expanded);
    assert_eq!(expanded.len(), 10);
    assert_eq!(line_text(&expanded[0]), "error: detail0");
    assert_eq!(expanded[0].spans[0].style.fg, Some(theme::ERROR));
    for (i, row) in expanded.iter().enumerate().skip(1) {
        assert_eq!(line_text(row), format!("       detail{i}"));
        assert_eq!(row.spans[0].style.fg, Some(theme::ERROR));
    }
}

#[test]
fn drain_to_scrollback_re_emits_long_error_when_expand_tools_toggles() {
    let tool_output = (0..12)
        .map(|i| format!("trace{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let err_text = (0..10)
        .map(|i| format!("cause{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut app = app_with(vec![
        Item::ToolResult {
            output: tool_output,
            is_error: true,
            summary: Some("exit 1".to_string()),
            collapsed: Some("bash build".to_string()),
            command: Some("cargo build".to_string()),
            detail: ToolDetail::Bash,
        },
        Item::Error(err_text),
    ]);
    let mut cache = TranscriptCache::default();

    let (collapsed, reset1) = drain_to_scrollback(&app, &mut cache, 80);
    assert!(!reset1);
    let collapsed_text = collapsed
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(collapsed_text.contains("… 6 earlier lines (Ctrl-O to expand)"));
    assert!(collapsed_text.contains("… 4 earlier lines (Ctrl-O to expand)"));
    assert!(!collapsed_text.contains("trace0"));
    assert!(collapsed_text.contains("trace11"));
    assert!(!collapsed_text.contains("cause0"));
    assert!(collapsed_text.contains("cause9"));

    app.expand_tools = true;
    let (expanded, reset2) = drain_to_scrollback(&app, &mut cache, 80);
    assert!(reset2);
    let expanded_text = expanded
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!expanded_text.contains("earlier lines"));
    assert!(expanded_text.contains("trace0"));
    assert!(expanded_text.contains("trace11"));
    assert!(expanded_text.contains("cause0"));
    assert!(expanded_text.contains("cause9"));

    app.expand_tools = false;
    let (recollapsed, reset3) = drain_to_scrollback(&app, &mut cache, 80);
    assert!(reset3);
    let recollapsed_text = recollapsed
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(recollapsed_text.contains("… 6 earlier lines (Ctrl-O to expand)"));
    assert!(recollapsed_text.contains("… 4 earlier lines (Ctrl-O to expand)"));
    assert!(!recollapsed_text.contains("trace0"));
    assert!(recollapsed_text.contains("trace11"));
    assert!(!recollapsed_text.contains("cause0"));
    assert!(recollapsed_text.contains("cause9"));
}

#[test]
fn error_tail_preview_trims_trailing_blank_lines() {
    // Blank-only tool error output emits only the frame chrome.
    let blank_tool = Item::ToolResult {
        output: "\n\n".to_string(),
        is_error: true,
        summary: Some("exit 1".to_string()),
        collapsed: None,
        command: None,
        detail: ToolDetail::Plain,
    };
    let mut out = Vec::new();
    render_item(&blank_tool, false, &mut out);
    assert_eq!(out.len(), 2, "header and closing cap only: {out:?}");
    assert!(!out.iter().any(|row| line_text(row).contains("Ctrl-O")));

    // Whitespace-only trailing lines are trimmed without hiding real lines.
    let ws_tool = Item::ToolResult {
        output: "err0\nerr1\n   \n\t\n".to_string(),
        is_error: true,
        summary: None,
        collapsed: None,
        command: None,
        detail: ToolDetail::Plain,
    };
    out.clear();
    render_item(&ws_tool, false, &mut out);
    let rows: Vec<String> = out.iter().map(line_text).collect();
    assert_eq!(rows.len(), 4, "header, two error rows, and cap: {rows:?}");
    assert_eq!(rows[1], "│ err0");
    assert_eq!(rows[2], "│ err1");

    // Seven trailing newlines after one real line do not trigger a collapse hint.
    let fatal_text = "fatal error\n\n\n\n\n\n\n";
    let fatal_tool = Item::ToolResult {
        output: fatal_text.to_string(),
        is_error: true,
        summary: None,
        collapsed: None,
        command: None,
        detail: ToolDetail::Plain,
    };
    out.clear();
    render_item(&fatal_tool, false, &mut out);
    let fatal_rows: Vec<String> = out.iter().map(line_text).collect();
    assert_eq!(fatal_rows.len(), 3, "{fatal_rows:?}");
    assert_eq!(fatal_rows[1], "│ fatal error");
    assert!(!fatal_rows.iter().any(|row| row.contains("Ctrl-O")));

    out.clear();
    render_item(&Item::Error(fatal_text.to_string()), false, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(line_text(&out[0]), "error: fatal error");

    // Blank-only standalone error emits the red prefix alone.
    out.clear();
    render_item(&Item::Error("\n\n".to_string()), false, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].spans.len(), 1);
    assert_eq!(out[0].spans[0].content, "error: ");
    assert_eq!(out[0].spans[0].style.fg, Some(theme::ERROR));

    // Long errors with trailing blank lines count only the non-blank tail.
    let mut padded = (0..10)
        .map(|i| format!("e{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    padded.push_str("\n\n   \n");
    out.clear();
    render_item(&Item::Error(padded), false, &mut out);
    assert_eq!(out.len(), 7);
    assert_eq!(
        line_text(&out[0]),
        "error: … 4 earlier lines (Ctrl-O to expand)"
    );
    assert_eq!(line_text(&out[1]), "       e4");
    assert_eq!(line_text(&out[6]), "       e9");
}

#[test]
fn error_tail_preview_handles_crlf_line_endings() {
    let text = (0..8)
        .map(|i| format!("crlf{i}"))
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n";

    let tool = Item::ToolResult {
        output: text.clone(),
        is_error: true,
        summary: None,
        collapsed: None,
        command: None,
        detail: ToolDetail::Plain,
    };
    let mut collapsed = Vec::new();
    render_item(&tool, false, &mut collapsed);
    let rows: Vec<String> = collapsed.iter().map(line_text).collect();
    assert_eq!(rows[1], "│ … 2 earlier lines (Ctrl-O to expand)");
    assert!(!rows.iter().any(|row| row.contains('\r')));
    assert_eq!(rows[2], "│ crlf2");
    assert_eq!(rows[7], "│ crlf7");

    let mut standalone = Vec::new();
    render_item(&Item::Error(text.clone()), false, &mut standalone);
    assert_eq!(
        line_text(&standalone[0]),
        "error: … 2 earlier lines (Ctrl-O to expand)"
    );
    assert!(!standalone.iter().any(|row| line_text(row).contains('\r')));
    assert_eq!(line_text(&standalone[1]), "       crlf2");
    assert_eq!(line_text(&standalone[6]), "       crlf7");

    let mut expanded = Vec::new();
    render_item(&Item::Error(text), true, &mut expanded);
    assert_eq!(expanded.len(), 8);
    assert_eq!(line_text(&expanded[0]), "error: crlf0");
    assert_eq!(line_text(&expanded[7]), "       crlf7");
}

#[test]
fn empty_failed_tool_result_keeps_command_echo_without_body() {
    let item = Item::ToolResult {
        output: String::new(),
        is_error: true,
        summary: Some("exited with code 1".to_string()),
        collapsed: Some("bash fail silently".to_string()),
        command: Some("false".to_string()),
        detail: ToolDetail::Bash,
    };
    for expand in [false, true] {
        let mut out = Vec::new();
        render_item(&item, expand, &mut out);
        assert_eq!(out.len(), 3, "header, command echo, and cap: {out:?}");
        assert!(line_text(&out[0]).starts_with("╭─ ▾ bash failed"));
        assert_eq!(line_text(&out[1]), "│ $ false");
        assert_eq!(out[1].spans[1].style.fg, Some(theme::BASH_MODE));
        assert_eq!(line_text(&out[2]), "╰─");
    }
}

#[test]
fn multiline_open_skill_error_uses_tail_preview() {
    let output = (0..9)
        .map(|i| format!("skill_err{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let item = Item::ToolResult {
        output,
        is_error: true,
        summary: Some("invalid skill".to_string()),
        collapsed: Some("open_skill broken".to_string()),
        command: None,
        detail: ToolDetail::Skill {
            description: Some("Broken skill.".to_string()),
            rendered: Vec::new(),
        },
    };

    let mut collapsed = Vec::new();
    render_item(&item, false, &mut collapsed);
    let rows: Vec<String> = collapsed.iter().map(line_text).collect();
    assert!(rows[0].starts_with("╭─ ▾ open_skill failed"));
    assert_eq!(collapsed[0].spans[0].style.fg, Some(theme::ERROR));
    assert_eq!(rows[1], "│ … 3 earlier lines (Ctrl-O to expand)");
    for i in 0..3 {
        assert!(!rows.iter().any(|row| row == &format!("│ skill_err{i}")));
    }
    for (offset, i) in (3..9).enumerate() {
        assert_eq!(rows[2 + offset], format!("│ skill_err{i}"));
        assert_eq!(collapsed[2 + offset].spans[1].style.fg, Some(theme::ERROR));
    }

    let mut expanded = Vec::new();
    render_item(&item, true, &mut expanded);
    let expanded_rows: Vec<String> = expanded.iter().map(line_text).collect();
    assert!(!expanded_rows.iter().any(|row| row.contains("Ctrl-O")));
    for (offset, i) in (0..9).enumerate() {
        assert_eq!(expanded_rows[1 + offset], format!("│ skill_err{i}"));
    }
}

#[test]
fn error_items_wrap_cleanly_at_narrow_and_normal_widths() {
    let body = (0..9)
        .map(|i| format!("line{i}"))
        .chain(std::iter::once(
            "long-error-segment-that-wraps-across-forty-columns-cleanly".to_string(),
        ))
        .collect::<Vec<_>>()
        .join("\n");
    let tool = Item::ToolResult {
        output: body.clone(),
        is_error: true,
        summary: Some("exit 1".to_string()),
        collapsed: Some("bash run check".to_string()),
        command: Some("cargo check".to_string()),
        detail: ToolDetail::Bash,
    };
    let standalone = Item::Error(body);

    // Narrow width (6): every row fits and Item::Error omits blank indent rows.
    for expand in [false, true] {
        let mut tool_rows = Vec::new();
        render_item_at(&tool, expand, 6, &mut tool_rows);
        assert!(tool_rows.iter().all(|row| line_width(row) <= 6));

        let mut err_rows = Vec::new();
        render_item_at(&standalone, expand, 6, &mut err_rows);
        assert!(err_rows.iter().all(|row| line_width(row) <= 6));
        assert!(
            err_rows.iter().all(|row| !line_text(row).trim().is_empty()),
            "narrow width omits blank indent rows: {:?}",
            err_rows.iter().map(line_text).collect::<Vec<_>>()
        );
    }

    // Normal width (40): every row fits and keeps the 2-cell transcript inset.
    for expand in [false, true] {
        let mut tool_rows = Vec::new();
        render_item_at(&tool, expand, 40, &mut tool_rows);
        assert!(tool_rows.iter().all(|row| line_width(row) <= 40));
        assert!(tool_rows.iter().all(|row| line_text(row).starts_with("  ")));

        let mut err_rows = Vec::new();
        render_item_at(&standalone, expand, 40, &mut err_rows);
        assert!(err_rows.iter().all(|row| line_width(row) <= 40));
        assert!(err_rows.iter().all(|row| line_text(row).starts_with("  ")));
        let joined: String = err_rows
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        if expand {
            assert!(!joined.contains("Ctrl-O"));
            assert!(joined.contains("  error: line0"));
            assert!(joined.contains("         line1"));
        } else {
            assert!(joined.contains("earlier lines"));
            assert!(!joined.contains("line0"));
            assert!(joined.contains("         line4"));
        }
    }
}

#[test]
fn thinking_collapses_to_summary_and_expands_with_ctrl_o() {
    let item = Item::Thinking {
        rendered: vec![Line::from(Span::raw("secret reasoning".to_string()))],
        secs: Some(8),
        count: 42,
    };
    // Collapsed (expand_tools == false): only the one-line summary shows; the
    // reasoning body stays hidden.
    let mut collapsed = Vec::new();
    render_item(&item, false, &mut collapsed);
    let joined: String = collapsed
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
        .collect();
    assert!(
        joined.contains("thought for 8s · 42 lines"),
        "summary: {joined:?}"
    );
    assert!(
        !joined.contains("secret reasoning"),
        "body hidden when collapsed"
    );

    // Ctrl-O (expand_tools == true): summary stays, full reasoning appears.
    let mut expanded = Vec::new();
    render_item(&item, true, &mut expanded);
    let joined: String = expanded
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
        .collect();
    assert!(joined.contains("thought for 8s · 42 lines"), "summary kept");
    assert!(
        joined.contains("secret reasoning"),
        "body shown when expanded"
    );
}

#[test]
fn thinking_summary_omits_time_without_clock_and_singularizes() {
    let one = Item::Thinking {
        rendered: vec![Line::from("x".to_string())],
        secs: None,
        count: 1,
    };
    let mut out = Vec::new();
    render_item(&one, false, &mut out);
    let joined: String = out
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
        .collect();
    assert!(
        joined.contains("thought · 1 line"),
        "no clock, singular: {joined:?}"
    );
}

#[test]
fn live_thinking_tail_shown_only_when_expanded() {
    // Ctrl-O on: the live band shows a bounded reasoning tail (newest lines).
    let mut app = app_with(Vec::new());
    app.expand_tools = true;
    app.active_turn = turn_with(|t| t.thinking = Some("l1\n\nl2\n\nl3\n\nl4\n\nl5".to_string()));
    let rows = live_preview_rows(&app, 40, 80);
    let text: Vec<String> = rows
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    let joined = text.join("\n");
    let body_rows = text.iter().filter(|l| l.starts_with('┃')).count();
    assert!(body_rows <= THINKING_TAIL, "tail bounded: {joined:?}");
    assert!(joined.contains("l5"), "newest line kept: {joined:?}");
    assert!(!joined.contains("l1"), "older line dropped: {joined:?}");
}

#[test]
fn live_thinking_collapsed_by_default_shows_no_reasoning_text() {
    // Default (expand_tools == false): no live reasoning text; the spinner
    // still reports the `thinking` phase.
    let mut app = app_with(Vec::new());
    app.active_turn = turn_with(|t| t.thinking = Some("private reasoning line".to_string()));
    let rows = live_preview_rows(&app, 40, 80);
    let joined: String = rows
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
        .collect();
    assert!(
        !joined.contains("private reasoning"),
        "collapsed hides text"
    );
    // The status spinner still reports the `thinking` phase.
    assert!(
        joined.contains("thinking"),
        "spinner still shown: {joined:?}"
    );
}

use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;
use sawyer_ai::{Api, Model, ModelCost, Provider};

fn model() -> Model {
    Model {
        id: "m".into(),
        name: "m".into(),
        api: Api::from("sawyer"),
        provider: Provider::from("local"),
        base_url: String::new(),
        reasoning: false,
        thinking_level_map: None,
        input: Vec::new(),
        cost: ModelCost::default(),
        context_window: 8192,
        max_tokens: 4096,
        headers: None,
        compat: None,
    }
}

fn launch_app() -> App {
    let m = model();
    App::new(AppInit {
        models: vec![m.clone()],
        model: m,
        thinking: None,
        source_label: "personal (anthropic)".into(),
        git_branch: Some("main"),
        cwd: "/w".into(),
        cwd_path: std::path::PathBuf::from("/w"),
        session_name: None,
        initial_messages: &[],
        skills: &[],
        enable_skill_commands: true,
    })
}

fn app_with(items: Vec<Item>) -> App {
    let mut app = launch_app();
    app.items = items;
    app
}

fn system_lines(n: usize) -> Vec<Item> {
    (0..n).map(|i| Item::System(format!("line{i}"))).collect()
}

/// Render the dock into an in-memory buffer (no TTY needed).
fn render_dock(app: &App, w: u16, h: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    let mut cache = ViewCache::default();
    terminal
        .draw(|frame| draw_dock(frame, app, &mut cache))
        .unwrap();
    terminal.backend().buffer().clone()
}

/// Flatten a `Line`'s spans to plain text.
fn line_text(line: &Line) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn live_preview_wraps_streaming_text_before_capping_rows() {
    let mut app = app_with(Vec::new());
    app.active_turn = turn_with(|t| t.text = Some("abcdefghijklmnopqrstuvwx".into()));
    let mut rows = live_preview_rows(&app, 3, 12);
    rows.pop();
    assert_eq!(
        rows.iter().map(line_text).collect::<Vec<_>>(),
        ["  ijklmnop", "  qrstuvwx"]
    );
    app.active_turn
        .as_mut()
        .unwrap()
        .text
        .as_mut()
        .unwrap()
        .push_str("yz012345");
    let mut rows = live_preview_rows(&app, 3, 12);
    rows.pop();
    assert_eq!(
        rows.iter().map(line_text).collect::<Vec<_>>(),
        ["  qrstuvwx", "  yz012345"]
    );
}

#[test]
fn live_preview_reflows_on_resize_and_reserves_status() {
    let mut app = app_with(Vec::new());
    app.active_turn = turn_with(|t| t.text = Some("abcdefghijklmnopqrstuvwxyz012345".into()));
    for width in [16, 8, 12, 1, 32] {
        let rows = live_preview_rows(&app, 3, width);
        assert!(rows.len() <= 3);
        assert!(rows.iter().all(|row| spans_width(&row.spans) <= width));
        assert!(line_text(rows.last().unwrap()).contains(if width == 1 { "…" } else { "s" }));
    }
    let narrow = live_preview_rows(&app, 3, 8);
    assert_eq!(line_text(&narrow[1]), "  2345");
    let wide = live_preview_rows(&app, 3, 16);
    assert_eq!(line_text(&wide[1]), "  yz012345");
}

#[test]
fn live_preview_wrap_keeps_whitespace_styles_and_graphemes() {
    let style = Style::default().fg(Color::Cyan);
    let rows = hard_wrap_line(
        Line::from(Span::styled("  x  👩‍💻e\u{301}界".to_string(), style)),
        5,
    );
    assert_eq!(
        rows.iter().map(line_text).collect::<Vec<_>>(),
        ["  x  ", "👩‍💻e\u{301}界"]
    );
    assert!(rows
        .iter()
        .flat_map(|row| &row.spans)
        .all(|span| span.style == style));
    assert!(rows.iter().all(|row| spans_width(&row.spans) <= 5));
    assert_eq!(line_text(&hard_wrap_line(Line::from("界"), 1)[0]), "�");
}

#[test]
fn live_preview_has_no_rows_without_available_space() {
    let mut app = app_with(Vec::new());
    app.active_turn = turn_with(|t| t.text = Some("a long unfinished paragraph".into()));
    assert!(live_preview_rows(&app, 0, 80).is_empty());
    assert!(live_preview_rows(&app, 5, 0).is_empty());
}

#[test]
fn live_preview_wraps_tool_progress_and_entire_mutable_text() {
    let mut app = app_with(Vec::new());
    app.active_turn = turn_with(|t| t.tool_output = Some("abcdefghijklmnop".into()));
    let mut rows = live_preview_rows(&app, 3, 6);
    rows.pop();
    assert_eq!(
        rows.iter()
            .map(|r| line_text(r).trim_end().to_string())
            .collect::<Vec<_>>(),
        ["│ mnop", "╰─"]
    );

    let turn = app.active_turn.as_mut().unwrap();
    turn.tool_output = None;
    turn.text = Some("abcdefghijklmnop".into());
    let mut rows = live_preview_rows(&app, 10, 12);
    rows.pop();
    assert_eq!(
        rows.iter().map(line_text).collect::<Vec<_>>(),
        ["  abcdefgh", "  ijklmnop"]
    );
}

#[test]
fn dock_cursor_tracks_draft_across_resize() {
    let mut app = app_with(Vec::new());
    app.editor.set_text("abcdefghijklmnop");
    let mut terminal = Terminal::new(TestBackend::new(16, DOCK_H)).unwrap();
    let mut cache = ViewCache::default();
    for width in [16, 8, 20, 4, 16] {
        terminal.backend_mut().resize(width, DOCK_H);
        terminal.resize(Rect::new(0, 0, width, DOCK_H)).unwrap();
        terminal
            .draw(|frame| draw_dock(frame, &app, &mut cache))
            .unwrap();
        let (x, y) = terminal.get_cursor_position().unwrap().into();
        assert!(x < width && y < DOCK_H);
        assert_eq!(
            terminal.backend().buffer()[(x, y)].symbol(),
            " ",
            "insertion cursor has its own cell at width {width}"
        );
        let inset = if width >= 8 { 4 } else { 0 };
        assert_eq!(x as usize, inset + 16 % composer_text_width(width));
    }
    assert_eq!(app.editor.text(), "abcdefghijklmnop");
}

#[test]
fn dock_small_panes_keep_all_render_modes_in_bounds() {
    let mut app = app_with(Vec::new());
    app.editor.set_text("wide 👩‍💻 draft\nsecond line");
    app.subagents = vec![running_view("a1")];
    app.active_turn = turn_with(|t| {
        t.text = Some("unfinished assistant paragraph with many words".into());
        t.tool_output = Some("tool output continues across narrow panes".into());
    });
    for mode in [Mode::Normal, Mode::ModelPicker, Mode::Ledger] {
        let is_normal = mode.is_normal();
        app.mode = mode;
        for width in [1, 2, 8, 20] {
            for height in [1, 2, 4, 6, DOCK_H] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let mut cache = ViewCache::default();
                terminal
                    .draw(|frame| draw_dock(frame, &app, &mut cache))
                    .unwrap();
                assert_eq!(
                    terminal.backend().buffer().area,
                    Rect::new(0, 0, width, height)
                );
                if is_normal {
                    let cursor = terminal.get_cursor_position().unwrap();
                    assert!(
                        cursor.x < width && cursor.y < height,
                        "cursor {cursor:?} outside {width}×{height}"
                    );
                }
            }
        }
    }
}

#[test]
fn measured_dock_has_no_idle_gap_and_tracks_draft_height() {
    let mut app = app_with(Vec::new());
    assert_eq!(dock_height(&app, 40, 80), 4);
    let idle = render_dock(&app, 80, dock_height(&app, 40, 80));
    let text = buf_text(&idle);
    assert!(text.lines().next().unwrap().contains('╭'));
    assert!(!text.contains("/w") && !text.contains("% context"));
    app.editor.set_text("one\ntwo\nthree");
    assert_eq!(dock_height(&app, 40, 80), 6);
    app.editor.set_text("abcdefgh");
    assert!(dock_height(&app, 40, 10) > 4, "wrapping grows the composer");
    app.editor.set_text("");
    assert_eq!(dock_height(&app, 40, 80), 4);
    app.subagents = vec![running_view("a1")];
    assert_eq!(dock_height(&app, 40, 80), 5);
}

#[test]
fn measured_live_dock_grows_then_shrinks_on_completion() {
    let mut app = app_with(Vec::new());
    app.start_turn();
    assert_eq!(dock_height(&app, 40, 80), 5, "status occupies one row");
    app.active_turn.as_mut().unwrap().tool_output =
        Some((0..100).map(|i| format!("progress {i}\n")).collect());
    let height = dock_height(&app, 24, 40);
    assert!(height > 5 && height <= 12);
    let text = buf_text(&render_dock(&app, 40, height));
    assert!(text.contains("progress 7"), "{text}");
    assert!(text.contains("working"), "{text}");
    app.end_turn();
    assert_eq!(dock_height(&app, 24, 40), 4);
}

#[test]
fn measured_modals_and_tiny_panes_use_only_available_rows() {
    let mut app = app_with(Vec::new());
    app.mode = Mode::ModelPicker;
    assert!(
        dock_height(&app, 40, 80) > 4,
        "wide model preview requests room"
    );
    app.mode = Mode::PlanGate(PendingPlan {
        title: None,
        plan: "1. step".into(),
        edited: false,
    });
    assert_eq!(dock_height(&app, 40, 80), 3);
    app.mode = Mode::Normal;
    app.editor.set_text("a multiline\ndraft\nwith more\nrows");
    let ask_args = serde_json::json!({
        "questions": [{
            "id": "q1",
            "kind": "text",
            "prompt": "name?"
        }]
    });
    let parsed_ask = sawyer_tools::ask_user::parse_questions(&ask_args).unwrap();
    let modes = [
        Mode::Normal,
        Mode::ModelPicker,
        Mode::Ledger,
        Mode::PlanGate(PendingPlan {
            title: None,
            plan: "1. step".into(),
            edited: false,
        }),
        Mode::Ask(Box::new(AskState::from_args(
            "ask-tiny".into(),
            parsed_ask,
            ask_args,
        ))),
    ];
    for mode in modes {
        app.mode = mode;
        for rows in 0..=8 {
            let height = dock_height(&app, rows, 10);
            assert!(height <= rows);
            if height > 0 {
                render_dock(&app, 10, height);
            }
        }
    }
}

#[test]
fn measured_ask_requests_wrapped_question_room_then_releases_it() {
    let mut app = app_with(Vec::new());
    let args = serde_json::json!({"questions": [{"id": "layout", "kind": "single", "prompt": "Choose the layout for this terminal", "options": [{"label": "Compact", "value": "compact", "detail": "Keep the composer close to the conversation"}, {"label": "Expanded", "value": "expanded"}]}]});
    let parsed = sawyer_tools::ask_user::parse_questions(&args).unwrap();
    app.mode = Mode::Ask(Box::new(AskState::from_args("ask-1".into(), parsed, args)));
    let wide = dock_height(&app, 60, 100);
    let narrow = dock_height(&app, 60, 32);
    assert!(wide > 4 && narrow > wide);
    assert!(narrow <= 30);
    let text = buf_text(&render_dock(&app, 100, wide));
    assert!(text.contains("Choose the layout"), "{text}");
    assert!(text.contains("Compact"), "{text}");
    assert!(text.contains("Expanded"), "{text}");
    app.mode = Mode::Normal;
    assert_eq!(dock_height(&app, 60, 100), 4);
}

fn paint_inline_pipeline(
    terminal: &mut super::super::terminal::InlineTerminal<TestBackend>,
    app: &App,
    cache: &mut TranscriptCache,
) -> bool {
    terminal.autoresize().unwrap();
    let size = terminal.size().unwrap();
    let live_height = dock_height(app, size.height, size.width);
    let (lines, reset) = drain_to_scrollback(app, cache, size.width);
    if reset {
        // Width replay is an explicit transcript reset in the production shell.
        // A fresh backend models its clear+purge without writing terminal bytes.
        *terminal.backend_mut().unwrap() = TestBackend::new(size.width, size.height);
        terminal.clear().unwrap();
    }
    terminal
        .insert_history(lines, size.width, live_height)
        .unwrap();
    let mut view_cache = ViewCache::default();
    terminal
        .draw(|frame| draw_dock(frame, app, &mut view_cache))
        .unwrap();
    reset
}

#[test]
fn inline_pipeline_commits_stream_once_and_releases_live_rows() {
    use sawyer_agent::AgentEvent;
    use sawyer_ai::{AssistantContent, AssistantMessage, Message, TextContent};
    let mut app = app_with(Vec::new());
    app.items.push(Item::User("start turn".into()));
    let mut terminal = super::super::terminal::InlineTerminal::new(
        TestBackend::new(60, 24),
        dock_height(&app, 24, 60),
    )
    .unwrap();
    let mut cache = TranscriptCache::default();
    paint_inline_pipeline(&mut terminal, &app, &mut cache);
    app.active_turn = turn_with(|t| t.text = Some("UNIQUE_STREAM_CONTENT".into()));
    paint_inline_pipeline(&mut terminal, &app, &mut cache);
    let live = terminal.viewport_area();
    assert_eq!(live.height, 6, "one content row plus status grows the dock");
    app.on_agent_event(&AgentEvent::MessageEnd {
        message: Message::Assistant(AssistantMessage {
            content: vec![AssistantContent::Text(TextContent {
                text: "UNIQUE_STREAM_CONTENT".into(),
                text_signature: None,
            })],
            ..Default::default()
        }),
    });
    app.end_turn();
    paint_inline_pipeline(&mut terminal, &app, &mut cache);
    let idle = terminal.viewport_area();
    assert_eq!(idle.height, 4);
    assert!(drain_to_scrollback(&app, &mut cache, 60).0.is_empty());
    {
        let backend = terminal.backend().unwrap();
        let all = format!(
            "{}{}",
            buf_text(backend.scrollback()),
            buf_text(backend.buffer())
        );
        assert_eq!(all.matches("UNIQUE_STREAM_CONTENT").count(), 1, "{all}");
        assert_eq!(all.matches("start turn").count(), 1, "{all}");
        let first_dock_row: String = (0..60)
            .map(|x| backend.buffer()[(x, idle.y)].symbol())
            .collect();
        assert!(
            first_dock_row.contains('╭'),
            "no idle gap before the composer: {first_dock_row}"
        );
    }
    app.editor.set_text("one\ntwo\nthree\nfour");
    paint_inline_pipeline(&mut terminal, &app, &mut cache);
    assert_eq!(terminal.viewport_area().height, 7);
    app.editor.set_text("");
    terminal.backend_mut().unwrap().resize(60, 18);
    assert!(!paint_inline_pipeline(&mut terminal, &app, &mut cache));
    assert_eq!(terminal.viewport_area().height, 4);
    {
        let backend = terminal.backend().unwrap();
        let all = format!(
            "{}{}",
            buf_text(backend.scrollback()),
            buf_text(backend.buffer())
        );
        assert_eq!(
            all.matches("UNIQUE_STREAM_CONTENT").count(),
            1,
            "height resize keeps history: {all}"
        );
    }
    terminal.backend_mut().unwrap().resize(32, 18);
    assert!(paint_inline_pipeline(&mut terminal, &app, &mut cache));
    {
        let backend = terminal.backend().unwrap();
        let all = format!(
            "{}{}",
            buf_text(backend.scrollback()),
            buf_text(backend.buffer())
        );
        assert_eq!(
            all.matches("UNIQUE_STREAM_CONTENT").count(),
            1,
            "width replay emits history once: {all}"
        );
    }
}

#[test]
fn assistant_live_and_final_rows_share_inset_and_wrap_geometry() {
    let text = "A styled **answer** with 👩‍💻 unicode and a long line that wraps.";
    let mut app = app_with(Vec::new());
    app.active_turn = turn_with(|t| t.text = Some(text.into()));
    for width in [4, 7, 8, 20, 60] {
        let mut live = live_preview_rows(&app, 100, width);
        live.pop(); // Trailing status row is not part of finalized content.
        let mut final_rows = Vec::new();
        render_item_at(
            &Item::Assistant {
                lines: markdown::render(text),
                marker: true,
            },
            false,
            width,
            &mut final_rows,
        );
        final_rows.pop(); // Finalized message separator is not mutable content.
        assert_eq!(
            live.iter().map(line_text).collect::<Vec<_>>(),
            final_rows.iter().map(line_text).collect::<Vec<_>>(),
            "width {width}"
        );
        assert!(live.iter().all(|row| spans_width(&row.spans) <= width));
    }
}

#[test]
fn width_replay_rebuilds_assistant_rows_from_source_once() {
    let app = app_with(vec![Item::Assistant {
        lines: markdown::render("abcdefghijklmnopqrstuvwx"),
        marker: true,
    }]);
    let mut cache = TranscriptCache::default();
    let (wide, reset) = drain_to_scrollback(&app, &mut cache, 28);
    assert!(!reset);
    assert_eq!(line_text(&wide[0]), "  abcdefghijklmnopqrstuvwx");
    let (narrow, reset) = drain_to_scrollback(&app, &mut cache, 12);
    assert!(reset);
    assert_eq!(
        narrow.iter().map(line_text).collect::<Vec<_>>(),
        ["  abcdefgh", "  ijklmnop", "  qrstuvwx", ""]
    );
    assert!(drain_to_scrollback(&app, &mut cache, 12).0.is_empty());
    let (wide_again, reset) = drain_to_scrollback(&app, &mut cache, 28);
    assert!(reset);
    assert_eq!(wide_again, wide);
    assert!(drain_to_scrollback(&app, &mut cache, 28).0.is_empty());
}

#[test]
fn dock_live_tool_and_fleet_survive_resize_and_completion() {
    let mut app = app_with(Vec::new());
    app.subagents = vec![running_view("a1")];
    app.active_turn = turn_with(|t| {
        t.active_tool = Some("running tests".into());
        t.tool_output = Some("old progress\n0123456789abcdefghijklmnopqrstuvwxyz".into());
    });
    app.editor.set_text("draft survives");
    for width in [80, 32, 60] {
        let text = buf_text(&render_dock(&app, width, DOCK_H));
        assert!(text.contains("running tests"), "{text}");
        assert!(
            text.contains("uvwxyz"),
            "newest tool tail stays visible: {text}"
        );
        assert!(text.contains("fleet"), "{text}");
        assert!(text.contains("draft survives"), "{text}");
    }
    app.end_turn();
    let text = buf_text(&render_dock(&app, 80, DOCK_H));
    assert!(
        !text.contains("uvwxyz"),
        "the live tail leaves the overlay after completion: {text}"
    );
    assert!(
        text.contains("fleet"),
        "background fleet remains visible: {text}"
    );
    assert_eq!(app.editor.text(), "draft survives");
}

fn buf_text(buf: &Buffer) -> String {
    let mut s = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s.push('\n');
    }
    s
}

#[test]
fn drain_to_scrollback_folds_new_items_once() {
    let mut app = app_with(system_lines(30));
    let mut cache = TranscriptCache::default();

    let (first, _) = drain_to_scrollback(&app, &mut cache, 80);
    assert!(!first.is_empty(), "all 30 items produce scrollback lines");
    assert_eq!(cache.processed, 30);
    assert_eq!(cache.flushed, cache.logical.len());
    // Nothing new since → nothing to flush.
    assert!(drain_to_scrollback(&app, &mut cache, 80).0.is_empty());

    app.items.push(Item::System("line30".into()));
    let (next, _) = drain_to_scrollback(&app, &mut cache, 80);
    assert_eq!(cache.processed, 31);
    // Only the new item is returned — finalized history isn't re-flushed.
    assert_eq!(next.len(), 1);
    assert!(line_text(&next[0]).contains("line30"));
}

#[test]
fn drain_to_scrollback_reemits_all_on_width_change() {
    // insert_before hard-wraps at emit time, so a width change re-emits the
    // whole transcript (and asks the caller to clear first).
    let app = app_with(system_lines(30));
    let mut cache = TranscriptCache::default();
    let (_, reset) = drain_to_scrollback(&app, &mut cache, 80);
    assert!(!reset, "first flush never resets");

    let (all, reset) = drain_to_scrollback(&app, &mut cache, 60);
    assert!(reset, "a width change requests a clear");
    assert_eq!(
        all.len(),
        cache.logical.len(),
        "whole transcript re-emitted"
    );

    // Same width again → nothing to re-emit.
    let (none, reset) = drain_to_scrollback(&app, &mut cache, 60);
    assert!(!reset);
    assert!(none.is_empty());
}

#[test]
fn launch_mark_uses_half_blocks_and_theme_colors() {
    use ratatui::widgets::{Widget, Wrap};
    use theme::ThemeKind::{Ansi, Dark, Light};

    let app = launch_app();
    let [Item::Header(header)] = app.items.as_slice() else {
        panic!("missing launch header");
    };
    let paper = Color::Rgb(0xf7, 0xf5, 0xee);
    let ink = Color::Rgb(0x16, 0x19, 0x22);
    for (kind, outline, title) in [
        (Dark, paper, Color::Rgb(0xc8, 0xf5, 0x60)),
        (Light, ink, Color::Rgb(0x1c, 0x5c, 0x2e)),
        (Ansi, Color::White, Color::Green),
    ] {
        let mut rows = Vec::new();
        header.render(80, &kind.palette().header, &mut rows);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, rows.len() as u16));
        Paragraph::new(rows)
            .wrap(Wrap { trim: false })
            .render(buf.area, &mut buf);
        let color = |rgb, ansi| if kind == Ansi { ansi } else { rgb };
        let blue = color(Color::Rgb(0x2f, 0x5d, 0xff), Color::Blue);
        let yellow = color(Color::Rgb(0xff, 0xd8, 0x4d), Color::Yellow);
        let green = color(Color::Rgb(0xc8, 0xf5, 0x60), Color::Green);
        let black = color(ink, Color::Black);
        let red = color(Color::Rgb(0xf0, 0x5d, 0x68), Color::Red);
        for (x, y, glyph, fg, bg) in [
            (0, 0, "▄", outline, Color::Reset),
            (1, 0, "▀", outline, yellow),
            (16, 0, " ", Color::Reset, Color::Reset),
            (0, 1, "█", outline, Color::Reset),
            (2, 1, "▀", red, yellow),
            (5, 1, "▀", blue, yellow),
            (8, 1, "▀", black, yellow),
            (16, 1, "█", blue, Color::Reset),
            (2, 2, "▀", black, green),
            (6, 4, "▀", black, color(paper, Color::White)),
            (1, 6, "▀", outline, Color::Reset),
            (2, 6, "▀", outline, blue),
            (10, 6, "█", blue, Color::Reset),
        ] {
            let cell = &buf[(2 + x, 1 + y)];
            assert_eq!(
                (cell.symbol(), cell.fg, cell.bg),
                (glyph, fg, bg),
                "{kind:?} ({x},{y})"
            );
        }
        assert_eq!(buf[(23, 2)].fg, title);
        assert!(buf[(23, 2)].modifier.contains(Modifier::BOLD));
        for y in 3..=5 {
            assert!(buf[(23, y)].modifier.contains(Modifier::DIM));
        }
        assert_eq!(buf[(2, 9)].fg, theme::WARNING);
        assert!(buf[(2, 9)].modifier.contains(Modifier::DIM));
    }
}

#[test]
fn launch_header_reflows_at_49_columns_and_wraps_the_warning() {
    let app = launch_app();
    let mut cache = TranscriptCache::default();
    let metadata = [
        concat!("Sawyer ", env!("CARGO_PKG_VERSION")),
        "personal (anthropic)",
        "m",
        "/w (main)",
    ];
    let (wide, reset) = drain_to_scrollback(&app, &mut cache, 49);
    assert!(!reset);
    assert_eq!(wide[0].width(), 0);
    for row in &wide[1..=7] {
        let text = line_text(row);
        assert!(text.starts_with("  "));
        assert_eq!(
            text.chars()
                .skip(2)
                .take(17)
                .filter(|c| "▀▄█ ".contains(*c))
                .count(),
            17
        );
    }
    for (row, text) in wide[2..=5].iter().zip(metadata) {
        assert_eq!(
            line_text(row).chars().skip(19).collect::<String>(),
            format!("    {text}")
        );
    }
    assert_eq!(wide[8].width(), 0);
    let (narrow, reset) = drain_to_scrollback(&app, &mut cache, 48);
    assert!(reset);
    assert_eq!(narrow[0].width(), 0);
    for (row, text) in narrow[1..=4].iter().zip(metadata) {
        assert_eq!(line_text(row), format!("  {text}"));
    }
    assert_eq!(narrow[5].width(), 0);
    assert_eq!(narrow.last().unwrap().width(), 0);
    let warning = &narrow[6..narrow.len() - 1];
    let mut words = Vec::new();
    for (i, row) in warning.iter().enumerate() {
        let prefix = if i == 0 { "  ⚠ " } else { "    " };
        words.push(line_text(row).strip_prefix(prefix).unwrap().to_owned());
    }
    assert_eq!(
        words.join(" "),
        crate::banner::SAFETY_WARNING_LINES.join(" ")
    );
    assert_eq!(drain_to_scrollback(&app, &mut cache, 49), (wide, true));
    assert_eq!(drain_to_scrollback(&app, &mut cache, 49), (vec![], false));
}

#[test]
fn launch_header_fits_graphemes_and_keeps_metadata_on_single_rows() {
    let mut app = launch_app();
    app.model.id = "a👩‍💻界abc".into();
    app.cwd = format!("\x1b[31mrepo\x1b[0m\n{}", "x".repeat(30));
    app.context_cleared(None);
    let mut rows = Vec::new();
    for width in 1..=80 {
        rows.clear();
        render_item_at(&app.items[0], false, width, &mut rows);
        assert!(rows.iter().all(|row| row.width() <= width), "width {width}");
        if width == 6 {
            assert_eq!(line_text(&rows[1]), "  Saw…");
            assert_eq!(line_text(&rows[3]), "  a👩‍💻…");
        }
        if width == 49 {
            let directory = line_text(&rows[5]).chars().skip(23).collect::<String>();
            assert_eq!(directory, format!("repo {}…", "x".repeat(20)));
        }
    }
}

#[test]
fn clear_and_new_reemit_the_header_and_notice_even_at_the_same_item_count() {
    let mut app = launch_app();
    app.items.push(Item::System("old conversation".into()));
    let mut cache = TranscriptCache::default();
    let (before, _) = drain_to_scrollback(&app, &mut cache, 80);
    assert!(line_text(&before[5]).ends_with("/w (main)"));
    assert!(line_text(before.last().unwrap()).contains("old conversation"));

    app.model.id = "changed".into();
    app.thinking = Some(sawyer_ai::ThinkingLevel::High);
    app.context_cleared(Some("feature"));
    let (after, reset) = drain_to_scrollback(&app, &mut cache, 80);
    assert!(reset, "erase the terminal on /clear");
    assert!(line_text(&after[4]).ends_with("changed (high)"));
    assert!(line_text(&after[5]).ends_with("/w (feature)"));
    assert!(line_text(&after[9]).starts_with("  ⚠ "));
    assert_eq!(line_text(after.last().unwrap()), "  · context cleared");
    assert_eq!(drain_to_scrollback(&app, &mut cache, 80), (vec![], false));

    app.thinking = None;
    app.new_session_opened(None);
    let (new, reset) = drain_to_scrollback(&app, &mut cache, 80);
    assert!(!reset, "keep native scrollback on /new");
    assert_eq!(new.len(), after.len());
    assert!(line_text(&new[4]).ends_with("changed"));
    assert!(line_text(&new[5]).ends_with("/w"));
    assert!(line_text(&new[9]).starts_with("  ⚠ "));
    assert_eq!(line_text(new.last().unwrap()), "  · new session");
    assert_eq!(drain_to_scrollback(&app, &mut cache, 80), (vec![], false));
}

#[test]
fn drain_to_scrollback_resets_on_shrink() {
    // A /new shrinks `items`; already-flushed lines stay in
    // scrollback, and the cache re-folds the new (smaller) list fresh.
    let mut app = app_with(system_lines(30));
    let mut cache = TranscriptCache::default();
    let _ = drain_to_scrollback(&app, &mut cache, 80);
    assert_eq!(cache.processed, 30);

    app.items = vec![Item::System("fresh".into())];
    let (after, _) = drain_to_scrollback(&app, &mut cache, 80);
    assert_eq!(cache.processed, 1);
    assert_eq!(cache.flushed, cache.logical.len());
    assert_eq!(after.len(), cache.logical.len());
    assert!(after.iter().any(|l| line_text(l).contains("fresh")));
    assert!(!after.iter().any(|l| line_text(l).contains("line29")));
}

#[test]
fn dock_shows_composer_not_transcript() {
    // The dock is only the composer (overlay band + editor + footer); the
    // transcript lives in native scrollback, so finalized items never render
    // in the dock buffer.
    let app = app_with(system_lines(30));
    let text = buf_text(&render_dock(&app, 60, DOCK_H));
    assert!(
        text.contains("/:commands") && text.contains("╭"),
        "composer and shortcut footer render in the dock"
    );
    assert!(
        !text.contains("line0"),
        "transcript is not drawn in the dock"
    );
}

#[test]
fn model_picker_dock_shows_list_and_preview() {
    // A wide dock splits the picker into a list pane + a preview card for the
    // highlighted model. `context`/the compact context window are preview-only
    // (no list row carries them), so finding them proves the preview rendered.
    let mut app = app_with(system_lines(1));
    app.mode = Mode::ModelPicker;
    let text = buf_text(&render_dock(&app, 100, DOCK_H));
    assert!(text.contains("pick a model"), "list pane renders");
    assert!(text.contains("context"), "preview shows the context field");
    assert!(
        text.contains("8.2k"),
        "preview shows the compact context window (8192 tokens)"
    );
    assert!(text.contains("local"), "preview shows the provider");
}

#[test]
fn model_picker_narrow_hides_preview() {
    // Below 60 cols the splitter collapses to list-only, so the preview-only
    // `context` field is absent while the list still renders.
    let mut app = app_with(system_lines(1));
    app.mode = Mode::ModelPicker;
    let text = buf_text(&render_dock(&app, 50, DOCK_H));
    assert!(text.contains("pick a model"), "list still renders");
    assert!(
        !text.contains("8.2k"),
        "no preview pane below the min width"
    );
}

// --- M2: status-line sparkline + phase ---

#[test]
fn sparkline_empty_below_two_and_ramps() {
    assert_eq!(sparkline(&[]), "");
    assert_eq!(sparkline(&[9]), "");
    assert_eq!(sparkline(&[0, 1, 2, 3]), "⣀⣤⣶⣿");
    assert_eq!(sparkline(&[0, 0]), "⣀⣀");
}

#[test]
fn status_phase_reflects_current_activity() {
    assert_eq!(
        status_phase(Some("editing view.rs"), true, true),
        "editing view.rs"
    );
    assert_eq!(status_phase(None, true, true), "responding");
    assert_eq!(status_phase(None, false, true), "thinking");
    assert_eq!(status_phase(None, false, false), "working");
}

#[test]
fn status_line_shows_phase_and_elapsed() {
    let mut app = app_with(system_lines(1));
    app.active_turn = turn_with(|t| {
        t.started = Some(std::time::Instant::now());
        t.text = Some("hi".into());
    });
    let text = buf_text(&render_dock(&app, 60, DOCK_H));
    assert!(text.contains("responding"), "phase verb renders");
    assert!(text.contains("0s"), "elapsed seconds render");
}

#[test]
fn automatic_compaction_replaces_turn_metrics_until_output_resumes() {
    use sawyer_agent::AgentEvent;
    use std::time::{Duration, Instant};

    let mut app = app_with(Vec::new());
    app.active_turn = turn_with(|turn| {
        turn.started = Some(Instant::now() - Duration::from_secs(60));
        turn.turn_chars = 160;
        turn.rate_samples = vec![0, 3];
    });
    for (overflow, label) in [
        (false, "compacting context"),
        (true, "compacting context (overflow)"),
    ] {
        app.on_agent_event(&AgentEvent::CompactionStart { overflow });
        let rows = live_preview_rows(&app, 1, 100);
        let status = line_text(&rows[0]);
        let (frame, rest) = status.split_once(' ').expect("spinner");
        assert!(SPINNER_FRAMES.contains(&frame));
        assert_eq!(rest, format!("{label} 0s (esc to interrupt)"));
        assert!(!status.contains("tok"));
        assert!(!status.contains(['⣀', '⣿']));
    }
    app.on_agent_event(&AgentEvent::MessageStart {
        message: sawyer_ai::Message::Assistant(Default::default()),
    });
    let status = line_text(&live_preview_rows(&app, 1, 100)[0]);
    assert!(
        status.contains("working 60s · 40 tok ⣀⣿ (esc to interrupt)"),
        "{status}"
    );
}

#[test]
fn manual_compaction_renders_a_live_clock_below_both_queues() {
    use std::time::Duration;

    let mut app = app_with(Vec::new());
    let idle_height = dock_height(&app, 30, 100);
    app.start_manual_compaction();
    *app.manual_compaction.as_mut().expect("clock") -= Duration::from_secs(7);
    assert!(has_live_preview(&app));
    assert_eq!(dock_height(&app, 30, 100), idle_height + 1);
    assert_eq!(
        line_text(&shortcut_line(&app, 100)),
        "  ctrl+c:cancel  │  ctrl+o:details"
    );
    app.queued.push("run tests".into());
    app.queued_messages.push(
        super::super::ingress::parse_agent_message("[msg #1 from peer] done").expect("message"),
    );
    app.editor.set_text("draft");
    let rows = live_preview_rows(&app, 3, 100);
    assert_eq!(line_text(&rows[0]), "⧗ 1 queued: run tests");
    assert_eq!(line_text(&rows[1]), "⧗ 1 msg queued: peer");
    let status = line_text(&rows[2]);
    let (frame, rest) = status.split_once(' ').expect("spinner");
    assert!(SPINNER_FRAMES.contains(&frame));
    assert_eq!(rest, "compacting context 7s (esc to cancel)");
    assert!(line_text(&live_preview_rows(&app, 1, 100)[0]).contains("compacting context"));
    assert_eq!(
        line_text(&shortcut_line(&app, 100)),
        "  ctrl+c:cancel  │  enter:queue  │  ctrl+o:details"
    );
    let dock = buf_text(&render_dock(&app, 100, dock_height(&app, 30, 100)));
    assert!(
        dock.contains("compacting context") && dock.contains("draft"),
        "{dock}"
    );
    app.editor.set_text("/session");
    assert_eq!(
        line_text(&shortcut_line(&app, 100)),
        "  enter:command  │  tab:complete  │  esc:back"
    );
    app.editor.clear();
    app.end_manual_compaction();
    assert!(!has_live_preview(&app));
    assert!(!line_text(&shortcut_line(&app, 100)).contains("cancel"));
}

#[test]
fn manual_and_automatic_compaction_render_the_same_notices() {
    use super::super::ManualCompactionOutcome;
    use sawyer_agent::{compaction::InputOmission, AgentEvent};

    let lines = |app: &App| {
        let mut rows = Vec::new();
        for item in &app.items {
            render_item(item, false, &mut rows);
        }
        rows.iter().map(line_text).collect::<Vec<_>>()
    };
    let mut manual = app_with(Vec::new());
    manual.start_manual_compaction();
    ManualCompactionOutcome::Compacted {
        before: 1200,
        after: 800,
        omission: InputOmission {
            omitted_messages: 2,
            truncated_items: 1,
        },
    }
    .apply(&mut manual);
    let mut auto = app_with(Vec::new());
    auto.on_agent_event(&AgentEvent::Compaction {
        tokens_before: 1200,
        tokens_after: 800,
        omitted_messages: 2,
        truncated_items: 1,
    });
    assert_eq!(lines(&manual), lines(&auto));
    assert_eq!(
        lines(&manual),
        [
            "⊙ compacted context — 1200 → 800 tokens (−400 reclaimed)",
            "⟳ the summary input did not fit: 2 messages left out, 1 items shortened",
        ]
    );
    assert!(!manual.is_compacting());
    for (outcome, expected) in [
        (ManualCompactionOutcome::Nothing, "· nothing to compact yet"),
        (
            ManualCompactionOutcome::Cancelled,
            "⊙ compaction cancelled — full context kept",
        ),
        (
            ManualCompactionOutcome::Failed("offline".into()),
            "⟳ compaction failed, full context kept: offline",
        ),
    ] {
        manual.items.clear();
        manual.start_manual_compaction();
        outcome.apply(&mut manual);
        assert!(!manual.is_compacting());
        assert_eq!(lines(&manual), [expected]);
    }
}

#[test]
fn live_tool_uses_committed_result_geometry_and_style() {
    let mut app = app_with(vec![]);
    app.active_turn = turn_with(|t| t.tool_output = Some("line one\nline two".into()));
    let mut rows = live_preview_rows(&app, 10, 80);
    rows.pop();
    let mut committed = Vec::new();
    render_item_at(
        &app.live_tool_item().unwrap(),
        app.expand_tools,
        80,
        &mut committed,
    );
    assert_eq!(rows, committed);
    assert!(rows
        .iter()
        .map(line_text)
        .collect::<String>()
        .contains("│ line two"));
}

#[test]
fn tool_reducer_transitions_keep_shared_collapsed_and_expanded_geometry() {
    use sawyer_agent::{AgentEvent, AgentToolResult};
    for expanded in [false, true] {
        for is_error in [false, true] {
            let mut app = app_with(Vec::new());
            app.expand_tools = expanded;
            let args = serde_json::json!({"command": "printf abcdefghijklmnopqrstuvwxyz", "description": "run a long output check"});
            app.on_agent_event(&AgentEvent::ToolExecutionStart {
                tool_call_id: "bash-1".into(),
                tool_name: "bash".into(),
                args: args.clone(),
            });
            let start = live_preview_rows(&app, 100, 24);
            assert!(start
                .iter()
                .map(line_text)
                .collect::<String>()
                .contains("bash"));
            assert!(!start
                .iter()
                .map(line_text)
                .collect::<String>()
                .contains("exit ok"));
            app.on_agent_event(&AgentEvent::ToolExecutionUpdate {
                tool_call_id: "bash-1".into(),
                tool_name: "bash".into(),
                args,
                partial_result: AgentToolResult::text(
                    "abcdefghijklmnopqrstuvwxyz\nsecond output line",
                ),
            });
            let live = app.live_tool_item().unwrap();
            for width in [6, 24, 80] {
                let mut rendered = Vec::new();
                render_item_at(&live, expanded, width, &mut rendered);
                let mut preview = live_preview_rows(&app, 100, width);
                preview.pop();
                assert_eq!(preview, rendered);
                if !expanded {
                    assert_eq!(rendered.len(), 1, "folded call at width {width}");
                }
                assert!(rendered.iter().all(|row| spans_width(&row.spans) <= width));
            }
            app.on_agent_event(&AgentEvent::ToolExecutionEnd {
                tool_call_id: "bash-1".into(),
                tool_name: "bash".into(),
                result: AgentToolResult::text("abcdefghijklmnopqrstuvwxyz\nsecond output line"),
                is_error,
            });
            assert!(app.live_tool_item().is_none());
            let mut finalized = match app.items.last().unwrap() {
                Item::ToolResult {
                    output,
                    is_error,
                    summary,
                    collapsed,
                    command,
                    detail,
                } => Item::ToolResult {
                    output: output.clone(),
                    is_error: *is_error,
                    summary: summary.clone(),
                    collapsed: collapsed.clone(),
                    command: command.clone(),
                    detail: detail.clone(),
                },
                _ => panic!("expected completed tool result"),
            };
            if let Item::ToolResult {
                summary,
                is_error: result_error,
                ..
            } = &mut finalized
            {
                assert_eq!(*result_error, is_error);
                assert!(
                    summary.is_some(),
                    "completion contributes the actual outcome"
                );
                *summary = None;
                // Error expansion/color are an actual outcome change. Compare
                // geometry using the same error mode on the mutable snapshot.
            } else {
                panic!("expected completed tool result");
            }
            let mut same_mode_live = live;
            if let Item::ToolResult {
                is_error: live_error,
                ..
            } = &mut same_mode_live
            {
                *live_error = is_error;
            }
            for width in [6, 24, 80] {
                let mut before = Vec::new();
                let mut after = Vec::new();
                render_item_at(&same_mode_live, expanded, width, &mut before);
                render_item_at(&finalized, expanded, width, &mut after);
                assert_eq!(before, after);
            }
        }
    }
}

#[test]
fn inline_tool_commit_keeps_composer_row_when_result_height_matches_live() {
    use sawyer_agent::{AgentEvent, AgentToolResult};
    for expanded in [false, true] {
        let mut app = app_with(Vec::new());
        app.expand_tools = expanded;
        app.start_turn();
        let args = serde_json::json!({"command": "printf short", "description": "check output"});
        app.on_agent_event(&AgentEvent::ToolExecutionStart {
            tool_call_id: "t1".into(),
            tool_name: "bash".into(),
            args: args.clone(),
        });
        app.on_agent_event(&AgentEvent::ToolExecutionUpdate {
            tool_call_id: "t1".into(),
            tool_name: "bash".into(),
            args,
            partial_result: AgentToolResult::text("short"),
        });
        let mut terminal = super::super::terminal::InlineTerminal::new(
            TestBackend::new(80, 30),
            dock_height(&app, 30, 80),
        )
        .unwrap();
        let mut cache = TranscriptCache::default();
        paint_inline_pipeline(&mut terminal, &app, &mut cache);
        let before = terminal.viewport_area();
        app.on_agent_event(&AgentEvent::ToolExecutionEnd {
            tool_call_id: "t1".into(),
            tool_name: "bash".into(),
            result: AgentToolResult::text("short"),
            is_error: false,
        });
        paint_inline_pipeline(&mut terminal, &app, &mut cache);
        let after = terminal.viewport_area();
        assert_eq!(
            before.bottom(),
            after.bottom(),
            "composer row stays fixed as equal-height tool rows commit, expanded={expanded}"
        );
        {
            let backend = terminal.backend().unwrap();
            let all = format!(
                "{}{}",
                buf_text(backend.scrollback()),
                buf_text(backend.buffer())
            );
            assert_eq!(all.matches("check output").count(), 1, "{all}");
            if expanded {
                assert_eq!(all.matches("│ short").count(), 1, "{all}");
            }
        }
        assert!(drain_to_scrollback(&app, &mut cache, 80).0.is_empty());
    }
}

#[test]
fn queued_chips_render_in_overlay_band() {
    let mut app = app_with(system_lines(1));
    app.start_turn();
    app.queued = vec!["fix tests".into(), "update docs".into()];
    let text = buf_text(&render_dock(&app, 80, DOCK_H));
    assert!(
        text.contains("queued"),
        "the queued summary renders: {text:?}"
    );
    assert!(
        text.contains("fix tests"),
        "the first chip renders: {text:?}"
    );
}

// --- M5: agent fleet focus cycling + drill lane ---

/// A `Running` sub-agent view literal for the widget/drill-lane render tests.
fn running_view(id: &str) -> SubagentView {
    SubagentView {
        id: id.into(),
        agent_type: "Explore".into(),
        display_name: "Explore".into(),
        description: "find auth".into(),
        status: SubagentStatus::Running,
        turns: 3,
        max_turns: Some(30),
        tool_uses: 2,
        tokens: 1234,
        active_tools: vec!["grep".into()],
        started_at: std::time::Instant::now(),
    }
}

#[test]
fn fleet_glance_shows_steering_scope_when_focused() {
    // A focused agent turns the footer hint into a violet `steering → Name` scope
    // (with its active tool), so Enter's target is explicit.
    let mut app = app_with(system_lines(1));
    app.subagents = vec![running_view("a1")];
    app.focused_subagent = Some("a1".into());
    let text = buf_text(&render_dock(&app, 100, DOCK_H));
    assert!(text.contains("fleet"), "the glance renders: {text:?}");
    assert!(text.contains("◀"), "the focused agent is marked: {text:?}");
    assert!(
        text.contains("steering"),
        "the steering scope shows the target: {text:?}"
    );
    assert!(
        text.contains("grep"),
        "the focused active tool renders: {text:?}"
    );
}

#[test]
fn fleet_glance_in_footer_lists_agents_and_marks_focus() {
    // The always-on footer glance lists running agents and marks the focused one
    // — shown without expanding the card section.
    let mut app = app_with(system_lines(1));
    app.subagents = vec![running_view("a1"), running_view("a2")];
    app.focused_subagent = Some("a1".into());
    let text = buf_text(&render_dock(&app, 100, DOCK_H));
    assert!(
        text.contains("fleet"),
        "the footer glance renders: {text:?}"
    );
    assert!(text.contains("◀"), "the focused agent is marked: {text:?}");
}

#[test]
fn fleet_glance_hidden_when_empty() {
    // No sub-agents → no footer glance (invariant lock).
    let app = app_with(system_lines(1));
    let text = buf_text(&render_dock(&app, 80, DOCK_H));
    assert!(!text.contains("fleet"), "glance hidden with no sub-agents");
}

fn running_job(short_id: &str, desc: &str) -> JobView {
    JobView {
        id: format!("job_{short_id}"),
        short_id: short_id.into(),
        description: desc.into(),
        command: format!("cmd {short_id}"),
        started_at: std::time::Instant::now(),
        output_tail: format!("output from {short_id}\nsecond line"),
    }
}

#[test]
fn jobs_glance_hidden_when_zero() {
    let app = app_with(system_lines(1));
    assert_eq!(dock_height(&app, 40, 80), 4);
    let text = buf_text(&render_dock(&app, 80, dock_height(&app, 40, 80)));
    assert!(
        !text.contains("● jobs"),
        "jobs glance hidden with no running jobs: {text:?}"
    );
}

#[test]
fn jobs_glance_in_footer_shows_descriptions_and_short_ids() {
    let mut app = app_with(system_lines(1));
    app.running_jobs = vec![running_job("bg-1", "Run workspace unit tests")];
    let h = dock_height(&app, 40, 90);
    assert_eq!(h, 5);
    let text = buf_text(&render_dock(&app, 90, h));
    assert!(
        text.contains("● jobs")
            && text.contains("[bg-1]")
            && text.contains("Run workspace unit tests")
            && text.contains("(/tasks)"),
        "jobs glance renders description, short id, and hint: {text:?}"
    );
    assert!(
        !text.contains("/tasks: 1 running"),
        "shortcut row stays free of the old inline counter: {text:?}"
    );

    app.running_jobs = vec![
        running_job("bg-1", "Run unit tests"),
        running_job("bg-2", "Build website"),
    ];
    let text = buf_text(&render_dock(&app, 100, dock_height(&app, 40, 100)));
    assert!(
        text.contains("[bg-1]") && text.contains("[bg-2]"),
        "multiple running jobs render in footer: {text:?}"
    );
}

#[test]
fn jobs_glance_drops_hint_on_narrow_width() {
    let mut app = app_with(system_lines(1));
    app.running_jobs = vec![running_job("bg-1", "Run workspace unit tests")];
    let text = buf_text(&render_dock(&app, 32, dock_height(&app, 40, 32)));
    assert!(
        text.contains("● jobs") && text.contains("[bg-1]"),
        "prefix and first handle fit on narrow width: {text:?}"
    );
    assert!(
        !text.contains("(/tasks)"),
        "hint drops before truncating the job entry: {text:?}"
    );
}

#[test]
fn jobs_glance_coexists_with_fleet_glance_and_grows_dock() {
    let mut app = app_with(system_lines(1));
    app.running_jobs = vec![
        running_job("bg-1", "Run unit tests"),
        running_job("bg-2", "Build website"),
    ];
    app.subagents = vec![running_view("a1")];
    let h = dock_height(&app, 40, 100);
    assert_eq!(h, 6);
    let text = buf_text(&render_dock(&app, 100, h));
    assert!(
        text.contains("● jobs") && text.contains("[bg-1]"),
        "jobs glance renders alongside fleet glance: {text:?}"
    );
    assert!(
        text.contains("● fleet"),
        "fleet glance renders alongside jobs glance: {text:?}"
    );
}

#[test]
fn job_notification_renders_framed_success_and_failure_cards() {
    let ok = Item::JobNotification {
        id: "job_1111".into(),
        short_id: "bg-1".into(),
        description: "Run workspace tests".into(),
        command: "cargo test --workspace".into(),
        status: "succeeded".into(),
        exit_code: Some(0),
        elapsed_ms: 18_400,
        summary: Some("42 passed".into()),
        output: "line 1\nline 2\nline 3\nline 4\ntest result: ok. 42 passed".into(),
    };
    let mut collapsed = Vec::new();
    render_item_at(&ok, false, 100, &mut collapsed);
    let text: String = collapsed
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("✓ job Run workspace tests — succeeded"),
        "{text}"
    );
    assert!(text.contains("$ cargo test --workspace"), "{text}");
    assert!(
        text.contains("… 2 earlier lines (Ctrl-O to expand)"),
        "{text}"
    );
    assert!(
        text.contains("42 passed · 18.4s · exit 0 · /tasks bg-1"),
        "{text}"
    );

    let mut expanded = Vec::new();
    render_item_at(&ok, true, 100, &mut expanded);
    let exp_text: String = expanded
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        exp_text.contains("line 1"),
        "Ctrl-O reveals earlier output: {exp_text}"
    );

    let fail = Item::JobNotification {
        id: "job_2222".into(),
        short_id: "bg-2".into(),
        description: "Build website bundle".into(),
        command: "npm run build".into(),
        status: "failed".into(),
        exit_code: Some(1),
        elapsed_ms: 8_200,
        summary: None,
        output: "error TS2345: mismatch".into(),
    };
    let mut fail_lines = Vec::new();
    render_item_at(&fail, false, 100, &mut fail_lines);
    let fail_text: String = fail_lines
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        fail_text.contains("✗ job Build website bundle — failed (exit 1)"),
        "{fail_text}"
    );
    assert!(fail_text.contains("error TS2345: mismatch"), "{fail_text}");
    assert!(
        fail_text.contains("8.2s · exit 1 · /tasks bg-2"),
        "{fail_text}"
    );
}

#[test]
fn tasks_workbench_shows_only_running_tasks_and_live_preview() {
    let mut app = app_with(system_lines(1));
    app.running_jobs = vec![
        running_job("bg-1", "Run workspace unit tests"),
        running_job("bg-2", "Watch TUI benchmarks"),
    ];
    let mut live_agent = running_view("live-1");
    live_agent.display_name = "live-agent".into();
    let mut finished_agent = running_view("done-1");
    finished_agent.display_name = "done-agent".into();
    finished_agent.status = SubagentStatus::Completed;
    app.subagents = vec![live_agent, finished_agent];
    app.mode = Mode::Tasks;

    let h = dock_height(&app, 40, 100);
    let text = buf_text(&render_dock(&app, 100, h));
    let workbench_only: String = text
        .lines()
        .take_while(|line| !line.contains("● jobs"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(app.active_task_count(), 3);
    assert!(
        workbench_only.contains("tasks — 3 running"),
        "{workbench_only}"
    );
    assert!(
        workbench_only.contains("bg-1") && workbench_only.contains("Run workspace unit tests"),
        "{workbench_only}"
    );
    assert!(
        workbench_only.contains("bg-2") && workbench_only.contains("Watch TUI benchmarks"),
        "{workbench_only}"
    );
    assert!(workbench_only.contains("live-agent"), "{workbench_only}");
    assert!(
        !workbench_only.contains("done-agent"),
        "completed tasks excluded from workbench: {workbench_only}"
    );
    assert!(
        workbench_only.contains("live output") && workbench_only.contains("output from bg-1"),
        "{workbench_only}"
    );

    // Narrow width drops the preview pane while keeping the running list.
    let narrow_h = dock_height(&app, 40, 52);
    let narrow = buf_text(&render_dock(&app, 52, narrow_h));
    assert!(narrow.contains("tasks — 3 running"), "{narrow}");
    assert!(
        !narrow.contains("live output"),
        "preview hidden below 60 cols: {narrow}"
    );
}

// --- M7: tool ledger overlay ---

#[test]
fn ledger_dock_shows_entries_with_error_glyph() {
    let mut app = app_with(system_lines(1));
    app.ledger.push(LedgerEntry {
        tool_name: "bash".into(),
        label: "bash cargo test".into(),
        is_error: true,
        summary: Some("exit fail".into()),
    });
    app.mode = Mode::Ledger;
    let text = buf_text(&render_dock(&app, 100, DOCK_H));
    assert!(text.contains("✗"), "error glyph renders");
    assert!(text.contains("bash"), "tool badge renders");
    assert!(text.contains("tool ledger"), "titled overlay renders");
}

// --- M8: context notices + /context breakdown ---

#[test]
fn context_pct_color_matches_footer_thresholds() {
    // Boundary parity with the footer's >70 / >90 thresholds.
    assert_eq!(pct_color(70), theme::MUTED);
    assert_eq!(pct_color(71), theme::WARNING);
    assert_eq!(pct_color(90), theme::WARNING);
    assert_eq!(pct_color(91), theme::ERROR);
}

#[test]
fn context_item_renders_percent_and_estimate_label() {
    use super::super::app::estimate_context;
    let mut out = Vec::new();
    // used=950 / window=1000 → 95%, which colors red (>90) via pct_color.
    // The non-empty transcript gives the user category tokens, so its
    // breakdown row draws a bar.
    render_item(
        &Item::Context(estimate_context(&[Item::User("x".repeat(400))], 1000, 950)),
        false,
        &mut out,
    );
    let joined: String = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(joined.contains("95%"), "percent renders: {joined:?}");
    assert!(
        joined.contains("estimated"),
        "estimate label renders: {joined:?}"
    );
    // The per-category bar is the third block-glyph site the tofu fix
    // touched (beside the header meter and the dock meter, pinned below).
    // Pin it on its own row so a regression to a non-face glyph is visible.
    let user_row = out
        .iter()
        .map(line_text)
        .find(|l| l.contains("user"))
        .expect("user category row renders");
    assert!(
        user_row.contains('\u{2588}'),
        "category bar draws block glyphs: {user_row:?}"
    );
    // The header span carrying the percent is colored by pct_color (red at 95%).
    let pct_fg = out
        .iter()
        .flat_map(|l| l.spans.iter())
        .find(|s| s.content.contains("95%"))
        .and_then(|s| s.style.fg);
    assert_eq!(pct_fg, Some(theme::ERROR), "95% is red like the footer");
}

#[test]
fn plan_item_renders_violet_framed_card() {
    let mut out = Vec::new();
    render_item(
        &Item::Plan {
            title: Some("migrate cache".to_string()),
            lines: markdown::render("1. do it\n2. test it"),
            edited: false,
        },
        false,
        &mut out,
    );
    let joined: String = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(joined.contains("╭ plan · migrate cache"), "{joined:?}");
    assert!(joined.contains("│ "), "body carries the gutter: {joined:?}");
    assert!(joined.contains("╰─"), "frame cap: {joined:?}");
    assert!(!joined.contains("(edited)"), "unedited card: {joined:?}");
    // The frame is violet (plan-mode color).
    let frame_fg = out
        .iter()
        .flat_map(|l| l.spans.iter())
        .find(|s| s.content.contains("╭ plan"))
        .and_then(|s| s.style.fg);
    assert_eq!(frame_fg, Some(theme::THINKING_TEXT));

    // Edited + untitled variant.
    let mut out = Vec::new();
    render_item(
        &Item::Plan {
            title: None,
            lines: markdown::render("x"),
            edited: true,
        },
        false,
        &mut out,
    );
    let joined: String = out.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        joined.contains("╭ plan (edited)"),
        "no-title header with edited marker: {joined:?}"
    );
    assert!(!joined.contains(" · "), "no title separator: {joined:?}");
}

#[test]
fn truncate_spans_preserves_styles_and_fits_exactly() {
    let styled = |s: &str, c: Color| Span::styled(s.to_string(), Style::default().fg(c));
    // Under budget: untouched.
    let spans = vec![styled("abc", theme::SUCCESS), styled("def", theme::DIM)];
    assert_eq!(truncate_spans(spans.clone(), 10).len(), 2);
    // Exact width: untouched (no ellipsis).
    let kept = truncate_spans(spans.clone(), 6);
    assert_eq!(kept.len(), 2);
    assert!(!kept.iter().any(|s| s.content.contains('…')));
    // Cut mid-second-span: first span intact with style, ellipsis dim.
    let cut = truncate_spans(spans, 5);
    assert_eq!(cut[0].content.as_ref(), "abc");
    assert_eq!(cut[0].style.fg, Some(theme::SUCCESS));
    assert_eq!(cut.last().unwrap().content.as_ref(), "…");
    let total: usize = cut
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    assert!(total <= 5, "cut result fits: {total}");
}

#[test]
fn wrap_spans_wraps_without_truncating_and_keeps_styles() {
    let styled = |s: &str, c: Color| Span::styled(s.to_string(), Style::default().fg(c));
    // A styled sentence longer than the width wraps across lines and never
    // introduces a truncation ellipsis — every word survives.
    let spans = vec![
        styled("alpha ", theme::TEXT),
        styled("bravo charlie delta", theme::DIM),
    ];
    let lines = wrap_spans(spans, 12);
    assert!(lines.len() > 1, "long text wraps: {}", lines.len());
    let joined: String = lines
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(!joined.contains('…'), "no ellipsis: {joined:?}");
    for word in ["alpha", "bravo", "charlie", "delta"] {
        assert!(joined.contains(word), "kept {word:?}: {joined:?}");
    }
    // No rendered line exceeds the width.
    for line in &lines {
        let w: usize = line
            .spans
            .iter()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        assert!(w <= 12, "line fits width: {w}");
    }
    // The DIM color rides through onto the wrapped continuation.
    assert!(
        lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .any(|s| s.content.contains("charlie") && s.style.fg == Some(theme::DIM)),
        "style preserved after the wrap"
    );
}

#[test]
fn wrap_spans_hard_splits_an_overlong_word() {
    // A single word wider than the line is split rather than truncated.
    let spans = vec![Span::styled(
        "  supercalifragilistic".to_string(),
        Style::default(),
    )];
    let lines = wrap_spans(spans, 8);
    assert!(lines.len() > 1, "overlong word splits");
    let joined: String = lines
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(!joined.contains('…'), "no ellipsis: {joined:?}");
    assert!(
        joined.replace(' ', "").contains("supercalifragilistic"),
        "all letters survive: {joined:?}"
    );
}

// --- plan-gate chooser ---

fn app_in_plan_gate() -> App {
    let mut app = app_with(Vec::new());
    app.mode = Mode::PlanGate(PendingPlan {
        title: Some("migrate cache".to_string()),
        plan: "1. do it".to_string(),
        edited: false,
    });
    app
}

#[test]
fn plan_gate_chooser_renders_options_and_title() {
    let app = app_in_plan_gate();
    let text = buf_text(&render_dock(&app, 100, DOCK_H));
    assert!(text.contains("◇ plan ready · migrate cache"), "{text}");
    assert!(text.contains("[1] approve & build"), "{text}");
    assert!(text.contains("[2] edit in $EDITOR (ctrl+g)"), "{text}");
    assert!(text.contains("[3] keep planning"), "{text}");
    assert!(text.contains("esc dismiss"), "{text}");
    // Modal: the composer is hidden while the chooser owns the dock.
    assert!(
        !text.contains('❯'),
        "composer hidden under the gate: {text}"
    );
}

#[test]
fn plan_gate_narrow_width_truncates_without_panic() {
    let app = app_in_plan_gate();
    let text = buf_text(&render_dock(&app, 30, DOCK_H));
    assert!(text.contains('…'), "truncated: {text}");
}

#[test]
fn composer_has_rounded_chrome_prefix_and_border_captions() {
    let mut app = app_with(Vec::new());
    app.session_name = Some("TUI polish".into());
    app.editor.set_text("draft");
    let buffer = render_dock(&app, 80, DOCK_H);
    let text = buf_text(&buffer);
    assert!(text.contains("╭") && text.contains("╮") && text.contains("╰") && text.contains("╯"));
    assert!(text.contains("│ ❯ draft"), "{text}");
    let top = text.lines().find(|line| line.contains('╭')).unwrap();
    assert!(top.contains("TUI polish") && top.ends_with('╮'));
    let bottom = text.lines().find(|line| line.contains('╰')).unwrap();
    assert!(bottom.contains("m · off") && bottom.ends_with('╯'));
    assert!(text.contains("/:commands  │  @:files"));
    assert!(
        !text.contains('░'),
        "the instrument bar no longer competes with the composer"
    );
    let (_, y) = (0..DOCK_H)
        .flat_map(|y| (0..80).map(move |x| (x, y)))
        .find(|&(x, y)| buffer[(x, y)].symbol() == "d")
        .unwrap();
    assert_eq!(
        buffer[(4, y)].symbol(),
        "d",
        "text begins after padding and prefix"
    );
}

#[test]
fn composer_width_tracks_chrome_and_tiny_fallback() {
    for width in 0..=100 {
        let text_width = composer_text_width(width);
        assert!(text_width >= 1);
        if width >= 8 {
            assert_eq!(text_width + 6, width as usize);
        } else {
            assert_eq!(text_width, usize::from(width).max(1));
        }
    }
}

#[test]
fn transcript_uses_shared_inset_and_neutral_assistant_body() {
    let mut rows = Vec::new();
    render_item_at(&Item::User("hello".into()), false, 80, &mut rows);
    render_item_at(
        &Item::Assistant {
            lines: vec![Line::from("answer")],
            marker: true,
        },
        false,
        80,
        &mut rows,
    );
    assert_eq!(line_text(&rows[0]).trim_end(), "  ❯ hello");
    assert_eq!(line_text(&rows[2]), "  answer");
}

#[test]
fn theme_presets_configure_surfaces_and_ansi_clears_fills() {
    let dark = theme::ThemeKind::Dark.palette();
    let light = theme::ThemeKind::Light.palette();
    let ansi = theme::ThemeKind::Ansi.palette();
    assert_ne!(dark.user_msg_bg, Color::Reset);
    assert_ne!(light.user_msg_bg, Color::Reset);
    assert_ne!(dark.agent_msg_bg, Color::Reset);
    assert_ne!(light.agent_msg_bg, Color::Reset);
    assert_ne!(dark.agent_msg_bg, dark.user_msg_bg);
    assert_ne!(light.agent_msg_bg, light.user_msg_bg);
    assert_eq!(dark.tool_success_bg, Color::Reset);
    assert_eq!(light.tool_success_bg, Color::Reset);
    assert_ne!(dark.tool_error_bg, Color::Reset);
    assert_ne!(light.tool_error_bg, Color::Reset);
    assert_ne!(dark.tool_diff_added_bg, light.tool_diff_added_bg);
    assert_ne!(dark.syntax.keyword, light.syntax.keyword);
    assert_eq!(ansi.user_msg_bg, Color::Reset);
    assert_eq!(ansi.agent_msg_bg, Color::Reset);
    assert_eq!(ansi.tool_success_bg, Color::Reset);
    assert_eq!(ansi.tool_error_bg, Color::Reset);
    assert_eq!(ansi.ask_bg, Color::Reset);
    assert_eq!(ansi.ask_danger_bg, Color::Reset);
    assert_eq!(ansi.selected_bg, Color::Reset);
    assert_eq!(ansi.plan_bg, Color::Reset);
    assert_eq!(ansi.code_block_bg, Color::Reset);
}

#[test]
fn theme_resolution_warns_on_invalid_effective_values() {
    use theme::ThemeKind::{self, Ansi, Dark, Light};
    assert_eq!(ThemeKind::resolve(None, None), (Dark, None));
    assert_eq!(ThemeKind::resolve(Some("LIGHT"), Some(" ")), (Light, None));
    assert_eq!(
        ThemeKind::resolve(Some("light"), Some("ansi")),
        (Ansi, None)
    );
    for (setting, env, source) in [
        ("lihgt", None, "settings.json"),
        ("light", Some("Light-mode"), "SAWYER_THEME"),
    ] {
        let (preset, warning) = ThemeKind::resolve(Some(setting), env);
        assert_eq!(preset, Dark);
        let warning = warning.expect("invalid preset warning");
        assert!(warning.contains(source));
        assert!(warning.contains("dark, light, or ansi"));
    }
}

#[test]
fn open_skill_opens_with_six_line_default_and_expands_on_ctrl_o() {
    let long_body: Vec<Line<'static>> = (1..=9).map(|i| Line::from(format!("step {i}"))).collect();
    let long_skill = Item::ToolResult {
        output: String::new(),
        is_error: false,
        summary: Some("9 lines".to_string()),
        collapsed: Some("open_skill release".to_string()),
        command: None,
        detail: ToolDetail::Skill {
            description: Some("Release workflow checklist.".to_string()),
            rendered: long_body,
        },
    };
    let mut default_out = Vec::new();
    render_item(&long_skill, false, &mut default_out);
    let default_text: Vec<String> = default_out.iter().map(line_text).collect();
    assert!(default_text[0].starts_with("╭─ ✦ open_skill release"));
    assert!(default_text[1].contains("Release workflow checklist."));
    assert!(default_text.iter().any(|l| l.contains("step 6")));
    assert!(!default_text.iter().any(|l| l.contains("step 7")));
    assert!(default_text
        .iter()
        .any(|l| l.contains("… 3 more lines (Ctrl-O to expand)")));

    let mut expanded_out = Vec::new();
    render_item(&long_skill, true, &mut expanded_out);
    let expanded_text: Vec<String> = expanded_out.iter().map(line_text).collect();
    assert!(expanded_text.iter().any(|l| l.contains("step 9")));
    assert!(!expanded_text.iter().any(|l| l.contains("more lines")));

    // <= 6 lines omits the footer.
    let short_skill = Item::ToolResult {
        output: String::new(),
        is_error: false,
        summary: Some("3 lines".to_string()),
        collapsed: Some("open_skill short".to_string()),
        command: None,
        detail: ToolDetail::Skill {
            description: None,
            rendered: (1..=3).map(|i| Line::from(format!("item {i}"))).collect(),
        },
    };
    let mut short_out = Vec::new();
    render_item(&short_skill, false, &mut short_out);
    let short_joined = short_out
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(short_joined.contains("item 3"));
    assert!(!short_joined.contains("Ctrl-O"));
}

#[test]
fn failed_tool_has_red_frame_and_no_cross_prefix_on_body_lines() {
    let item = Item::ToolResult {
        output: "permission denied\nsecond line".to_string(),
        is_error: true,
        summary: Some("permission denied".to_string()),
        collapsed: Some("read /root/secret".to_string()),
        command: None,
        detail: ToolDetail::Read {
            highlighted: Default::default(),
            path: Some("/root/secret".to_string()),
            offset: 1,
        },
    };
    let mut out = Vec::new();
    render_item(&item, false, &mut out);
    assert_eq!(out[0].spans[0].style.fg, Some(theme::ERROR));
    assert!(line_text(&out[0]).contains("read failed"));
    let body = line_text(&out[1]);
    assert!(body.contains("permission denied"));
    assert!(!body.contains('✗'), "no per-line ✗ prefix: {body}");
}

#[test]
fn expanded_builtins_render_rich_views() {
    // read: line numbers from offset + syntax highlighting.
    let read_item = Item::ToolResult {
        output:
            "fn main() {}\nlet x = 1;\n\n[Showing lines 10-11 of 20. Use offset=12 to continue.]"
                .to_string(),
        is_error: false,
        summary: Some("2 lines (+9 more)".to_string()),
        collapsed: Some("read src/main.rs".to_string()),
        command: None,
        detail: ToolDetail::Read {
            highlighted: Default::default(),
            path: Some("src/main.rs".to_string()),
            offset: 10,
        },
    };
    let mut out = Vec::new();
    render_item(&read_item, true, &mut out);
    let read_text: Vec<String> = out.iter().map(line_text).collect();
    assert!(read_text[1].contains("10  fn main"));
    assert!(read_text[2].contains("11  let x"));
    assert!(read_text[3].contains("[Showing lines"));

    // grep: Blue bold file headers, Yellow line numbers, dim context.
    let grep_item = Item::ToolResult {
        output: "src/a.rs-4-ctx\nsrc/a.rs:5:hit\n".to_string(),
        is_error: false,
        summary: Some("1 match in 1 file".to_string()),
        collapsed: Some("grep hit".to_string()),
        command: None,
        detail: ToolDetail::Grep,
    };
    out.clear();
    render_item(&grep_item, true, &mut out);
    assert_eq!(out[1].spans[1].content, "src/a.rs");
    assert_eq!(out[1].spans[1].style.fg, Some(theme::BLUE));
    assert!(out[1].spans[1].style.add_modifier.contains(Modifier::BOLD));
    assert!(out[3]
        .spans
        .iter()
        .any(|s| s.content == "5:" && s.style.fg == Some(theme::YELLOW)));

    // ls: dirs Blue bold.
    let ls_item = Item::ToolResult {
        output: "src/\nCargo.toml".to_string(),
        is_error: false,
        summary: Some("2 entries".to_string()),
        collapsed: Some("ls .".to_string()),
        command: None,
        detail: ToolDetail::Ls,
    };
    out.clear();
    render_item(&ls_item, true, &mut out);
    assert_eq!(out[1].spans[1].style.fg, Some(theme::BLUE));
    assert!(out[1].spans[1].style.add_modifier.contains(Modifier::BOLD));

    // find: dim parent path.
    let find_item = Item::ToolResult {
        output: "crates/cli/src/main.rs".to_string(),
        is_error: false,
        summary: Some("1 result".to_string()),
        collapsed: Some("find *.rs".to_string()),
        command: None,
        detail: ToolDetail::Find,
    };
    out.clear();
    render_item(&find_item, true, &mut out);
    assert_eq!(out[1].spans[1].content, "crates/cli/src/");
    assert_eq!(out[1].spans[1].style.fg, Some(theme::DARK_GRAY));

    // empty bash: dim (no output).
    let bash_item = Item::ToolResult {
        output: String::new(),
        is_error: false,
        summary: Some("done".to_string()),
        collapsed: Some("bash true".to_string()),
        command: Some("true".to_string()),
        detail: ToolDetail::Bash,
    };
    out.clear();
    render_item(&bash_item, true, &mut out);
    assert!(out.iter().any(|l| line_text(l).contains("(no output)")));
}

#[test]
fn ask_panel_renders_card_stepper_recommended_custom_row_and_danger_match() {
    let args = serde_json::json!({
        "reason": "Choose visual defaults",
        "questions": [
            {
                "id": "color",
                "header": "Color",
                "kind": "single",
                "prompt": "Which theme?",
                "allow_freeform": true,
                "options": [
                    { "value": "dark", "label": "Dark surfaces", "detail": "Subtle truecolor fills", "recommended": true },
                    { "value": "ansi", "label": "ANSI only" }
                ]
            },
            {
                "id": "confirm",
                "header": "Reset",
                "kind": "confirm",
                "prompt": "Delete cache?",
                "danger": true,
                "confirm_token": "delete",
                "options": [
                    { "value": "no", "label": "Keep cache", "recommended": true },
                    { "value": "yes", "label": "Delete cache" }
                ]
            },
            { "id": "notes", "kind": "text", "header": "Notes", "prompt": "Any notes?" }
        ]
    });
    let parsed = sawyer_tools::ask_user::parse_questions(&args).unwrap();
    let mut state = AskState::from_args("ask-2".into(), parsed, args);
    let mut app = app_with(Vec::new());
    app.mode = Mode::Ask(Box::new(state.clone()));
    let h = dock_height(&app, 40, 90);
    let buf = render_dock(&app, 90, h);
    let text = buf_text(&buf);
    assert!(
        text.contains('╭') && text.contains('╰'),
        "rounded card: {text}"
    );
    assert!(text.contains("Color] current"), "stepper active: {text}");
    assert!(text.contains("Notes pending"), "{text}");
    assert!(text.contains("Dark surfaces focused selected"), "{text}");
    assert!(text.contains("★ recommended"), "recommended label: {text}");
    assert!(
        text.contains("Type a custom answer… [e]"),
        "explicit custom row: {text}"
    );

    // Editing uses the custom row itself, leaving room for every option.
    state.items[0].editing = true;
    state.items[0].text = "My theme".into();
    app.mode = Mode::Ask(Box::new(state.clone()));
    let editing = buf_text(&render_dock(&app, 90, dock_height(&app, 40, 90)));
    for label in [
        "Dark surfaces",
        "ANSI only",
        "Editing custom answer: My theme",
    ] {
        assert!(editing.contains(label), "{editing}");
    }

    // Move to the danger question and type the matching token.
    state.q = 1;
    state.items[1].chosen = vec![1];
    state.items[1].editing = true;
    state.items[1].text = "delete".to_string();
    app.mode = Mode::Ask(Box::new(state));
    let h2 = dock_height(&app, 40, 90);
    let buf2 = render_dock(&app, 90, h2);
    let text2 = buf_text(&buf2);
    assert!(
        text2.contains("⚠ confirmation required"),
        "danger header: {text2}"
    );
    assert!(text2.contains("✓ matches"), "live match indicator: {text2}");
    assert!(text2.contains("Color answered"), "answered step: {text2}");
}

#[test]
fn ask_receipt_renders_single_line_and_batch_frame() {
    let mut single = Vec::new();
    render_item(
        &Item::AskReceipt {
            pairs: vec![("Theme".to_string(), "Dark".to_string())],
        },
        false,
        &mut single,
    );
    assert_eq!(line_text(&single[0]), "◈ Theme  →  Dark");

    let mut batch = Vec::new();
    render_item(
        &Item::AskReceipt {
            pairs: vec![
                ("Color".to_string(), "Dark".to_string()),
                ("Tools".to_string(), "Unified".to_string()),
            ],
        },
        false,
        &mut batch,
    );
    let joined = batch.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(joined.contains("╭─ ◈ answered (2 questions)"));
    assert!(joined.contains("Color  →  Dark"));
    assert!(joined.contains("Tools  →  Unified"));
    assert!(joined.contains("╰─"));
}

#[test]
fn drain_to_scrollback_resets_when_expand_tools_toggles() {
    let mut app = app_with(vec![Item::ToolResult {
        output: "line1\nline2".to_string(),
        is_error: false,
        summary: Some("2 lines".to_string()),
        collapsed: Some("read src/a.rs".to_string()),
        command: None,
        detail: ToolDetail::Read {
            highlighted: Default::default(),
            path: Some("src/a.rs".to_string()),
            offset: 1,
        },
    }]);
    let mut cache = TranscriptCache::default();
    let (collapsed, reset1) = drain_to_scrollback(&app, &mut cache, 80);
    assert!(!reset1);
    assert_eq!(collapsed.len(), 1);

    app.expand_tools = true;
    let (expanded, reset2) = drain_to_scrollback(&app, &mut cache, 80);
    assert!(reset2, "Ctrl-O toggle requests clear and re-emit");
    assert!(expanded.len() > 1);
}

#[test]
fn fenced_code_block_in_assistant_shades_full_content_width() {
    let lines = markdown::render("```rust\nlet x = 1;\n```");
    let mut out = Vec::new();
    render_item_at(
        &Item::Assistant {
            lines,
            marker: true,
        },
        false,
        80,
        &mut out,
    );
    // 80 cols with 2-cell left/right inset -> 76-col content width + 2-cell left inset = 78.
    let code_rows: Vec<&Line<'static>> = out.iter().filter(|l| !l.spans.is_empty()).collect();
    assert_eq!(code_rows.len(), 3, "top, code, bottom rows");
    for row in code_rows {
        assert_eq!(
            line_width(row),
            78,
            "shaded code row fills full content width: {:?}",
            line_text(row)
        );
        assert_eq!(
            row.spans.last().unwrap().style.bg,
            Some(theme::DARK_PALETTE.code_block_bg)
        );
    }
}

#[test]
fn inline_pipeline_streams_completed_blocks_into_scrollback_before_message_end() {
    use sawyer_agent::AgentEvent;
    use sawyer_ai::{
        AssistantContent, AssistantMessage, AssistantMessageEvent, Message, TextContent,
    };
    let mut app = app_with(Vec::new());
    app.items.push(Item::User("explain".into()));
    let mut terminal = super::super::terminal::InlineTerminal::new(
        TestBackend::new(60, 20),
        dock_height(&app, 20, 60),
    )
    .unwrap();
    let mut cache = TranscriptCache::default();
    paint_inline_pipeline(&mut terminal, &app, &mut cache);

    // Stream first completed paragraph plus start of second paragraph.
    app.on_agent_event(&AgentEvent::MessageUpdate {
        assistant_message_event: Box::new(AssistantMessageEvent::TextDelta {
            delta: "PARA_ONE_COMMITTED\n\nPARA_TWO_LIVE".into(),
            content_index: 0,
        }),
    });
    paint_inline_pipeline(&mut terminal, &app, &mut cache);
    {
        let backend = terminal.backend().unwrap();
        let scroll = buf_text(backend.scrollback());
        let screen = buf_text(backend.buffer());
        assert!(
            scroll.contains("PARA_ONE_COMMITTED") || screen.contains("PARA_ONE_COMMITTED"),
            "first paragraph emitted before MessageEnd"
        );
        // Live dock holds only the tail, not the already-committed first paragraph.
        let live = live_preview_rows(&app, 10, 60)
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !live.contains("PARA_ONE_COMMITTED"),
            "committed block left dock: {live}"
        );
        assert!(
            live.contains("PARA_TWO_LIVE"),
            "active tail stays in dock: {live}"
        );
    }

    // Finish the message: each paragraph appears exactly once total.
    app.on_agent_event(&AgentEvent::MessageEnd {
        message: Message::Assistant(AssistantMessage {
            content: vec![AssistantContent::Text(TextContent {
                text: "PARA_ONE_COMMITTED\n\nPARA_TWO_LIVE".into(),
                text_signature: None,
            })],
            ..Default::default()
        }),
    });
    app.end_turn();
    paint_inline_pipeline(&mut terminal, &app, &mut cache);
    let backend = terminal.backend().unwrap();
    let all = format!(
        "{}{}",
        buf_text(backend.scrollback()),
        buf_text(backend.buffer())
    );
    assert_eq!(all.matches("PARA_ONE_COMMITTED").count(), 1, "{all}");
    assert_eq!(all.matches("PARA_TWO_LIVE").count(), 1, "{all}");
}

#[test]
fn expanded_replay_reuses_read_and_subagent_highlighting() {
    let requests = || markdown::ASSET_REQUESTS.with(std::cell::Cell::get);
    let mut app = app_with(vec![
        Item::ToolResult {
            output: "fn main() {}".into(),
            is_error: false,
            summary: None,
            collapsed: Some("read src/main.rs".into()),
            command: None,
            detail: ToolDetail::Read {
                path: Some("src/main.rs".into()),
                offset: 1,
                highlighted: Default::default(),
            },
        },
        Item::ToolResult {
            output: "```rust\nfn helper() {}\n```".into(),
            is_error: false,
            summary: None,
            collapsed: Some("Agent".into()),
            command: None,
            detail: ToolDetail::Subagent {
                rendered: Default::default(),
            },
        },
    ]);
    let mut cache = TranscriptCache::default();
    let before = requests();
    drain_to_scrollback(&app, &mut cache, 80);
    assert_eq!(requests(), before);
    app.expand_tools = true;
    let (first, _) = drain_to_scrollback(&app, &mut cache, 80);
    let after = requests();
    assert!(after >= before + 2);
    drain_to_scrollback(&app, &mut cache, 60);
    app.expand_tools = false;
    drain_to_scrollback(&app, &mut cache, 60);
    app.expand_tools = true;
    let (again, _) = drain_to_scrollback(&app, &mut cache, 80);
    assert_eq!(first, again);
    assert_eq!(requests(), after);
}

#[test]
fn expanded_inline_replay_keeps_latest_rows_past_u16_limit() {
    let mut app = app_with(vec![
        Item::ToolResult {
            output: "x\n".repeat(usize::from(u16::MAX) + 1),
            is_error: false,
            summary: None,
            collapsed: Some("bash".into()),
            command: None,
            detail: ToolDetail::Bash,
        },
        Item::User("END".into()),
    ]);
    let mut terminal = super::super::terminal::InlineTerminal::new(
        TestBackend::new(12, 24),
        dock_height(&app, 24, 12),
    )
    .unwrap();
    let mut cache = TranscriptCache::default();
    paint_inline_pipeline(&mut terminal, &app, &mut cache);
    app.expand_tools = true;
    assert!(paint_inline_pipeline(&mut terminal, &app, &mut cache));
    let backend = terminal.backend().unwrap();
    assert!(buf_text(backend.buffer()).contains("END"));
    assert!(backend.scrollback().area.height > 65_500);
}

#[test]
fn expanded_grep_keeps_context_under_the_hit_path() {
    let item = Item::ToolResult {
        output: "docs/2024-12-01-notes.md-4-before\ndocs/2024-12-01-notes.md:5:hit\ndocs/2024-12-01-notes.md-6-started at 12:30:00 today".into(),
        is_error: false, summary: None, collapsed: Some("grep hit".into()), command: None,
        detail: ToolDetail::Grep,
    };
    let mut out = Vec::new();
    render_item(&item, true, &mut out);
    assert_eq!(out[1].spans[1].content, "docs/2024-12-01-notes.md");
    assert!(line_text(&out[2]).ends_with("4-before"));
    assert!(line_text(&out[3]).ends_with("5:hit"));
    assert!(line_text(&out[4]).ends_with("6-started at 12:30:00 today"));
}

#[test]
fn protocol_picker_names_each_key_and_option_without_styles() {
    let mut app = app_with(Vec::new());
    app.mode = Mode::ProtocolPicker(Box::new(model()));
    let text = buf_text(&render_dock(&app, 90, dock_height(&app, 40, 90)));
    assert!(text.contains("Choose API protocol for m"));
    for (i, api) in super::super::protocol::OPTIONS.iter().enumerate() {
        assert!(text.contains(&format!("{}. {api}", i + 1)));
    }
}

#[test]
fn agent_message_renders_direct_reply_group_remote_and_pty_fallback() {
    use super::super::ingress::HostMessage;

    // 1. Direct message via structured host ingress item.
    let direct = HostMessage {
        id: "14".into(),
        from: "feat/api-claude".into(),
        reply_to: None,
        target: None,
        remote: None,
        text: "Renamed ExportRow to CsvRow in core/src/export.rs.".into(),
        failed: false,
        steer: false,
    };
    let mut structured_out = Vec::new();
    render_item_at(
        &Item::AgentMessage(direct.clone()),
        false,
        80,
        &mut structured_out,
    );

    // 2. Identical rendering via PTY-paste / resume fallback on Item::User.
    let mut fallback_out = Vec::new();
    render_item_at(
        &Item::User(direct.format_wire_line()),
        false,
        80,
        &mut fallback_out,
    );
    assert_eq!(structured_out, fallback_out);

    let header = line_text(&structured_out[0]);
    let body = line_text(&structured_out[1]);
    assert!(header.contains("┃ "), "cyan left border: {header:?}");
    assert!(header.contains("feat/api-claude"));
    assert!(header.contains("#14"));
    assert!(!header.contains("❯"), "must not render as human prompt");
    assert!(body.contains("Renamed ExportRow to CsvRow in core/src/export.rs."));

    // Border foreground is cyan, distinct from user prompt blue.
    let border_span = structured_out[0]
        .spans
        .iter()
        .find(|s| s.content.as_ref() == "┃ ")
        .expect("border span");
    assert_eq!(border_span.style.fg, Some(theme::CYAN));

    // 3. Threaded reply (`re #14`).
    let mut reply_out = Vec::new();
    render_item(
        &Item::User("[msg #15 from feat/api-claude re #14] Updated all call sites.".into()),
        false,
        &mut reply_out,
    );
    let reply_header = line_text(&reply_out[0]);
    assert!(reply_header.contains("feat/api-claude"));
    assert!(reply_header.contains("#15"));
    assert!(reply_header.contains("re #14"));
    assert!(line_text(&reply_out[1]).contains("Updated all call sites."));

    // 4. Group broadcast (`-> #project`).
    let mut group_out = Vec::new();
    render_item(
        &Item::User("[msg #16 from feat/api-claude -> #project] Rebasing main now.".into()),
        false,
        &mut group_out,
    );
    let group_header = line_text(&group_out[0]);
    assert!(group_header.contains("→ #project"));
    assert!(group_header.contains("#16"));

    // 5. Cross-machine remote label (`(Ana · macbook)`).
    let mut remote_out = Vec::new();
    render_item(
        &Item::User(
            "[msg #17 from ana/fix-dates-codex (Ana · macbook)] Does csv.rs parse UTC?".into(),
        ),
        false,
        &mut remote_out,
    );
    let remote_header = line_text(&remote_out[0]);
    assert!(remote_header.contains("ana/fix-dates-codex"));
    assert!(remote_header.contains("(Ana · macbook)"));
    assert!(remote_header.contains("#17"));
}

#[test]
fn agent_message_failure_notice_renders_red_border_and_error_surface() {
    let mut out = Vec::new();
    render_item_at(
        &Item::User("[msg #18 failed -> feat/old-codex] unreachable (session exited)".into()),
        false,
        80,
        &mut out,
    );
    let header = line_text(&out[0]);
    let body = line_text(&out[1]);
    assert!(header.contains("┃ "));
    assert!(header.contains("✗ failed"));
    assert!(header.contains("feat/old-codex"));
    assert!(header.contains("#18"));
    assert!(body.contains("unreachable (session exited)"));

    let border_span = out[0]
        .spans
        .iter()
        .find(|s| s.content.as_ref() == "┃ ")
        .expect("red border span");
    assert_eq!(border_span.style.fg, Some(theme::ERROR));
}

#[test]
fn agent_message_respects_dark_light_and_ansi_themes() {
    use super::super::ingress::HostMessage;

    let incoming = HostMessage {
        id: "14".into(),
        from: "feat/api-claude".into(),
        reply_to: None,
        target: None,
        remote: None,
        text: "hello".into(),
        failed: false,
        steer: false,
    };
    let failure = HostMessage {
        id: "18".into(),
        from: String::new(),
        reply_to: None,
        target: Some("feat/old-codex".into()),
        remote: None,
        text: "unreachable (session exited)".into(),
        failed: true,
        steer: false,
    };

    for (kind, expect_bg) in [
        (theme::ThemeKind::Dark, true),
        (theme::ThemeKind::Light, true),
        (theme::ThemeKind::Ansi, false),
    ] {
        let palette = kind.palette();
        let mut ok_rows = Vec::new();
        render_agent_message_with_palette(&incoming, palette, 60, &mut ok_rows);
        let ok_border = &ok_rows[0].spans[0];
        assert_eq!(ok_border.style.fg, Some(theme::CYAN));
        if expect_bg {
            assert_eq!(ok_border.style.bg, Some(palette.agent_msg_bg));
            assert_ne!(palette.agent_msg_bg, palette.user_msg_bg);
        } else {
            assert_eq!(ok_border.style.bg, None);
        }

        let mut err_rows = Vec::new();
        render_agent_message_with_palette(&failure, palette, 60, &mut err_rows);
        let err_border = &err_rows[0].spans[0];
        assert_eq!(err_border.style.fg, Some(theme::ERROR));
        if expect_bg {
            assert_eq!(err_border.style.bg, Some(palette.tool_error_bg));
        } else {
            assert_eq!(err_border.style.bg, None);
        }
    }
}

#[test]
fn agent_message_multiline_and_narrow_wrap_keep_clean_alignment() {
    use super::super::ingress::HostMessage;

    let multiline = HostMessage {
        id: "22".into(),
        from: "feat/api-claude".into(),
        reply_to: Some("21".into()),
        target: Some("#project".into()),
        remote: None,
        text: "First line with enough words to wrap cleanly across a narrow terminal.\nSecond explicit line.".into(),
        failed: false,
        steer: false,
    };
    let mut out = Vec::new();
    let width = 36usize;
    render_item_at(&Item::AgentMessage(multiline), false, width, &mut out);

    // Every non-empty row keeps the inset + `┃ ` border and stays within terminal width.
    let non_empty: Vec<&Line<'static>> = out.iter().filter(|l| !l.spans.is_empty()).collect();
    assert!(
        non_empty.len() >= 4,
        "expected header + wrapped multiline rows, got {}",
        non_empty.len()
    );
    for row in &non_empty {
        let text = line_text(row);
        assert!(text.starts_with("  ┃ "), "aligned left border: {text:?}");
        assert!(
            row.width() <= width,
            "row width {} exceeds {width}: {text:?}",
            row.width()
        );
    }
    let all: String = non_empty
        .iter()
        .map(|r| line_text(r))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all.contains("Second explicit line."));
}

#[test]
fn dock_queue_summary_distinguishes_incoming_agent_messages_from_human_chips() {
    use super::super::ingress::HostMessage;

    let mut app = app_with(Vec::new());
    app.active_turn = turn_with(|_| {});
    app.queued.push("check tests".into());
    app.queued_messages.push(HostMessage {
        id: "14".into(),
        from: "feat/api-claude".into(),
        reply_to: None,
        target: None,
        remote: None,
        text: "Renamed ExportRow".into(),
        failed: false,
        steer: false,
    });

    let rows = live_preview_rows(&app, 10, 80);
    let human_row = rows
        .iter()
        .find(|r| line_text(r).contains("⧗ 1 queued: check tests"))
        .expect("human queued chip row");
    let msg_row = rows
        .iter()
        .find(|r| line_text(r).contains("⧗ 1 msg queued: feat/api-claude"))
        .expect("incoming agent message queue row");

    assert_eq!(human_row.spans[0].style.fg, Some(theme::THINKING_TEXT));
    assert_eq!(msg_row.spans[0].style.fg, Some(theme::CYAN));

    // Plural count and idle dock rendering when held.
    app.active_turn = None;
    app.queued.clear();
    app.queued_messages.push(HostMessage {
        id: "15".into(),
        from: "feat/db-codex".into(),
        reply_to: None,
        target: None,
        remote: None,
        text: "Schema migrated".into(),
        failed: false,
        steer: false,
    });
    let dock = buf_text(&render_dock(&app, 80, dock_height(&app, 30, 80)));
    assert!(
        dock.contains("⧗ 2 msgs queued: feat/api-claude, feat/db-codex"),
        "dock text: {dock:?}"
    );
}

fn nested_row(id: &str, label: &str, status: NestedStatus, state: &str) -> NestedRow {
    NestedRow {
        id: id.into(),
        label: label.into(),
        status,
        state: state.into(),
    }
}

#[test]
fn a_nested_call_row_ends_with_its_state_as_a_word() {
    let item = Item::NestedCalls {
        parent: None,
        calls: vec![
            nested_row("tc1.1", "read a.txt", NestedStatus::Completed, "completed"),
            nested_row(
                "tc1.2",
                "read b.txt",
                NestedStatus::Skipped,
                "skipped (policy_denied)",
            ),
        ],
    };
    let mut out = Vec::new();
    render_item(&item, false, &mut out);
    // The text has the state without a color.
    let rows: Vec<String> = out.iter().map(line_text).collect();
    assert_eq!(
        rows,
        [
            "  ├─ read a.txt  ·  completed",
            "  └─ read b.txt  ·  skipped (policy_denied)"
        ]
    );
    // The color is one more sign of the state.
    assert_eq!(out[0].spans.last().unwrap().style.fg, Some(theme::SUCCESS));
    assert_eq!(out[1].spans.last().unwrap().style.fg, Some(theme::WARNING));

    // A narrow pane wraps a row. Each character of the state stays.
    let mut narrow = Vec::new();
    render_item_at(&item, false, 24, &mut narrow);
    assert!(narrow.len() > 2);
    let text: String = narrow
        .iter()
        .map(|line| line_text(line).trim().to_owned())
        .collect();
    assert!(text.contains("completed"), "{text}");
    assert!(text.contains("(policy_denied)"), "{text}");
}

#[test]
fn a_group_of_nested_calls_can_have_the_label_of_its_call() {
    let item = Item::NestedCalls {
        parent: Some("exec read two files".into()),
        calls: vec![nested_row(
            "tc1.1",
            "read a.txt",
            NestedStatus::Running,
            "running",
        )],
    };
    let mut out = Vec::new();
    render_item(&item, false, &mut out);
    let rows: Vec<String> = out.iter().map(line_text).collect();
    assert_eq!(
        rows,
        [
            "  calls of exec read two files",
            "  └─ read a.txt  ·  running"
        ]
    );
}

#[test]
fn ctrl_o_shows_the_script_of_a_exec_row() {
    let item = Item::Script {
        label: "exec".into(),
        code: "const a = 1;\na + 1".into(),
    };
    let mut collapsed = Vec::new();
    render_item(&item, false, &mut collapsed);
    let text: String = collapsed.iter().map(line_text).collect();
    assert!(text.contains("exec (Ctrl-O to read the script)"), "{text}");
    assert!(!text.contains("const a"), "{text}");

    let mut expanded = Vec::new();
    render_item(&item, true, &mut expanded);
    let rows: Vec<String> = expanded.iter().map(line_text).collect();
    assert!(
        rows.iter().any(|row| row.contains("const a = 1;")),
        "{rows:?}"
    );
    assert!(rows.iter().any(|row| row.contains("a + 1")), "{rows:?}");
    assert!(!rows.concat().contains("Ctrl-O"), "{rows:?}");
}
