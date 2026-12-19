//! Read-only presentation of a Sawyer session tree.
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
#[cfg(test)]
use sawyer_agent::SessionEntry;
use sawyer_runtime_session::tree_view::Section;

use super::theme;

#[cfg(test)]
pub fn tree_graph_lines(entries: &[SessionEntry], leaf_id: Option<&str>) -> Vec<Line<'static>> {
    section_lines(&[sawyer_runtime_session::tree_view::legacy(entries, leaf_id)])
}

fn role_tag_style(tag: &str) -> Style {
    match tag {
        "user" => Style::default().fg(theme::USER_PROMPT),
        "asst" | "assistant" => Style::default().fg(theme::SUCCESS),
        "tool" | "toolResult" | "tool_result" => Style::default().fg(theme::TOOL_LABEL),
        "thinking" => Style::default().fg(theme::VIOLET),
        "compaction" | "compact" | "summary" => Style::default().fg(theme::WARNING),
        _ => Style::default().fg(theme::MUTED),
    }
}

pub(super) fn section_lines(sections: &[Section]) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let has_archive = sections.iter().any(|section| section.kept);
    let muted = Style::default().fg(theme::MUTED);
    let connector_style = Style::default().fg(theme::DARK_GRAY);
    for section in sections {
        if has_archive {
            out.push(Line::styled(
                if section.kept {
                    "kept (view only)"
                } else {
                    "active"
                },
                if section.kept {
                    connector_style
                } else {
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD)
                },
            ));
        }
        let mut children = vec![Vec::new(); section.rows.len()];
        let mut roots = Vec::new();
        for (i, row) in section.rows.iter().enumerate() {
            if let Some(parent) = row.parent {
                children[parent].push(i);
            } else {
                roots.push(i);
            }
        }
        let mut stack: Vec<_> = roots
            .into_iter()
            .rev()
            .map(|idx| (idx, String::new(), ""))
            .collect();
        while let Some((idx, mut prefix, connector)) = stack.pop() {
            let row = &section.rows[idx];
            let head = if row.head {
                Span::styled(
                    "● head ",
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::raw("  ")
            };
            out.push(Line::from(vec![
                Span::styled(format!("{prefix}{connector}"), connector_style),
                head,
                Span::styled(format!("{}  ", row.tag), role_tag_style(row.tag)),
                Span::styled(
                    row.preview.clone(),
                    if row.message {
                        Style::default().fg(theme::TEXT)
                    } else {
                        muted
                    },
                ),
            ]));
            prefix.push_str(match connector {
                "├─ " => "│  ",
                "└─ " => "   ",
                _ => "",
            });
            let kids = &children[idx];
            if let [only] = kids.as_slice() {
                stack.push((*only, prefix, ""));
            } else {
                for (i, child) in kids.iter().enumerate().rev() {
                    stack.push((
                        *child,
                        prefix.clone(),
                        if i + 1 == kids.len() {
                            "└─ "
                        } else {
                            "├─ "
                        },
                    ));
                }
            }
        }
        for text in &section.queued {
            out.push(Line::styled(format!("  queued  {text}"), muted));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawyer_ai::{AssistantMessage, Message, StopReason, UserContent, UserMessage};

    /// A `Message` entry with the given id/parent and user text.
    fn user_entry(id: &str, parent: Option<&str>, text: &str) -> SessionEntry {
        SessionEntry::Message {
            id: id.to_string(),
            parent_id: parent.map(str::to_string),
            timestamp: "2026-01-01T00:00:00.000Z".to_string(),
            message: Box::new(Message::User(UserMessage {
                content: UserContent::Text(text.to_string()),
                timestamp: 0,
            })),
        }
    }

    /// An assistant `Message` entry (empty content is fine for structure tests).
    fn asst_entry(id: &str, parent: Option<&str>) -> SessionEntry {
        SessionEntry::Message {
            id: id.to_string(),
            parent_id: parent.map(str::to_string),
            timestamp: "2026-01-01T00:00:00.000Z".to_string(),
            message: Box::new(Message::Assistant(AssistantMessage {
                stop_reason: StopReason::Stop,
                ..Default::default()
            })),
        }
    }

    /// Concatenate a line's span text (drop styling) for content assertions.
    fn line_text(line: &Line<'static>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn a_sealed_prompt_has_a_muted_queued_line_after_its_kept_branch() {
        let mut kept =
            sawyer_runtime_session::tree_view::legacy(&[user_entry("old", None, "sent")], None);
        kept.kept = true;
        kept.queued.push("unsent".into());
        let active = sawyer_runtime_session::tree_view::legacy(
            &[user_entry("new", None, "current")],
            Some("new"),
        );
        let lines = section_lines(&[kept, active]);
        assert_eq!(
            lines.iter().map(line_text).collect::<Vec<_>>(),
            [
                "kept (view only)",
                "  user  sent",
                "  queued  unsent",
                "active",
                "● head user  current"
            ]
        );
        assert_eq!(lines[2].style.fg, Some(theme::MUTED));
    }

    #[test]
    fn tree_graph_lines_marks_head_and_branches() {
        // e1 ─ e2 ─┬─ e3 (branch A)
        //          └─ e4 (branch B, head)
        let entries = vec![
            user_entry("e1", None, "hello"),
            asst_entry("e2", Some("e1")),
            user_entry("e3", Some("e2"), "branch A"),
            user_entry("e4", Some("e2"), "branch B"),
        ];
        let lines = tree_graph_lines(&entries, Some("e4"));
        let texts: Vec<String> = lines.iter().map(line_text).collect();

        assert_eq!(texts.len(), 4, "one line per entry");

        // Exactly the head line carries the ● glyph, and it is branch B's line.
        let head_lines: Vec<&String> = texts.iter().filter(|t| t.contains('●')).collect();
        assert_eq!(head_lines.len(), 1, "only the head is marked");
        assert!(
            head_lines[0].contains("branch B"),
            "the head glyph lands on the leaf node: {:?}",
            head_lines[0]
        );

        // e2's two children draw as a branch point: one ├, one └.
        assert!(
            texts.iter().any(|t| t.contains('├')),
            "first child uses ├: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains('└')),
            "last child uses └: {texts:?}"
        );

        // Message previews (labels) are present.
        assert!(texts.iter().any(|t| t.contains("hello")));
        assert!(texts.iter().any(|t| t.contains("branch A")));
    }

    #[test]
    fn tree_graph_lines_branch_continuation_keeps_gutter() {
        // The typical real fork — every branch runs at least one node past the
        // fork point, so a lone continuation child must keep its parent's gutter:
        // e1 ─ e2 ─┬─ e3 ─ e5 (branch A continues; head)
        //          └─ e4      (branch B, a leaf)
        let entries = vec![
            user_entry("e1", None, "hello"),
            asst_entry("e2", Some("e1")),
            user_entry("e3", Some("e2"), "branch A"),
            user_entry("e4", Some("e2"), "branch B"),
            asst_entry("e5", Some("e3")),
        ];
        let lines = tree_graph_lines(&entries, Some("e5"));
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert_eq!(texts.len(), 5, "one line per entry");

        // e5 is a lone continuation under branch A: its line must carry the `│`
        // gutter inherited from e3's fork, not render flush-left as a trunk node.
        let e5_line = texts
            .iter()
            .find(|t| t.contains('●'))
            .expect("head line present");
        assert!(
            e5_line.starts_with('│'),
            "continuation under a fork keeps the gutter: {e5_line:?}"
        );

        // The head glyph sits on the continuation node, and both fork connectors
        // are still drawn for e3/e4.
        assert!(
            texts.iter().filter(|t| t.contains('●')).count() == 1,
            "only the head is marked: {texts:?}"
        );
        assert!(texts.iter().any(|t| t.contains('├')), "fork ├: {texts:?}");
        assert!(texts.iter().any(|t| t.contains('└')), "fork └: {texts:?}");
    }

    #[test]
    fn tree_graph_lines_linear_marks_deepest() {
        let entries = vec![
            user_entry("a", None, "first"),
            asst_entry("b", Some("a")),
            user_entry("c", Some("b"), "deepest"),
        ];
        let lines = tree_graph_lines(&entries, Some("c"));
        let texts: Vec<String> = lines.iter().map(line_text).collect();

        assert_eq!(texts.len(), 3);
        // A single chain has no branch connectors.
        assert!(
            texts.iter().all(|t| !t.contains('├') && !t.contains('└')),
            "linear chain draws no branch connectors: {texts:?}"
        );
        // The head glyph lands on the deepest node.
        let head_lines: Vec<&String> = texts.iter().filter(|t| t.contains('●')).collect();
        assert_eq!(head_lines.len(), 1);
        assert!(head_lines[0].contains("deepest"));
    }

    #[test]
    fn tree_graph_lines_empty_is_empty() {
        assert!(tree_graph_lines(&[], None).is_empty());
    }

    #[test]
    fn tree_styles_connectors_dark_gray_and_colors_role_tags() {
        let entries = vec![
            user_entry("e1", None, "hello"),
            asst_entry("e2", Some("e1")),
            user_entry("e3", Some("e2"), "branch A"),
            user_entry("e4", Some("e2"), "branch B"),
        ];
        let lines = tree_graph_lines(&entries, Some("e4"));
        assert_eq!(lines[0].spans[0].style.fg, Some(theme::DARK_GRAY));
        assert_eq!(lines[0].spans[2].style.fg, Some(theme::USER_PROMPT));
        assert_eq!(lines[1].spans[2].style.fg, Some(theme::SUCCESS));
    }
}
