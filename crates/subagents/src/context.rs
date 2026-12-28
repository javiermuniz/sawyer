//! [`build_parent_context`] flattens the parent conversation branch into a text
//! blob prepended to the child prompt when `inherit_context` is set.
//!
//! The blob is plain text rather than a real message fork. It is framed by a
//! `# Parent Conversation Context` header and a `--- # Your Task` separator so
//! the child can distinguish inherited history from its own task.
//!
//! Both user messages ([`UserContent::Text`] and [`UserContent::Blocks`]) and
//! assistant content vectors are extracted defensively without panicking.
//!
//! The output is bounded by [`DEFAULT_PARENT_CONTEXT_TOKENS`]. The newest turns
//! are kept within the budget, older turns are omitted with an explicit note,
//! and the newest surviving turn is always kept whole.

use sawyer_ai::{AssistantContent, InputContent, Message, UserContent};

/// Header that opens the inherited-context blob.
const HEADER: &str = "# Parent Conversation Context";
/// Separator that closes the blob; the child's own task follows it.
const TASK_SEPARATOR: &str = "--- # Your Task";

/// Default token budget for the inherited parent-context blob. The prefix is
/// sent on every child turn, so it stays smaller than compaction's
/// `keep_recent_tokens` (20k). Estimated with `chars / 4`.
pub const DEFAULT_PARENT_CONTEXT_TOKENS: usize = 8_000;

/// Flatten `messages` (the parent's current branch) into a text blob ready to be
/// prepended to a child prompt. Each turn becomes a `[User]:` / `[Assistant]:` /
/// `[Summary]:` line; the blob ends with the `--- # Your Task` separator and a
/// trailing blank line, so `format!("{blob}{prompt}")` yields a clean prompt.
///
/// Empty / whitespace-only turns and tool-result messages are skipped (a child
/// inherits the readable conversation, not raw tool plumbing).
///
/// The history is bounded to [`DEFAULT_PARENT_CONTEXT_TOKENS`]; see
/// [`build_parent_context_within`] for the budgeting behavior.
pub fn build_parent_context(messages: &[Message]) -> String {
    build_parent_context_within(messages, DEFAULT_PARENT_CONTEXT_TOKENS)
}

/// Flattens messages with an explicit token budget. Turns are rendered
/// newest-first up to `max_tokens` (using a `chars / 4` estimate), then emitted
/// in chronological order. If older turns are dropped, a `[Note: …]` line
/// follows the header. The newest surviving turn is always kept whole.
pub fn build_parent_context_within(messages: &[Message], max_tokens: usize) -> String {
    use std::convert::Infallible;
    match context_from_turns(messages.iter().map(Ok::<_, Infallible>), max_tokens) {
        Ok(context) => context,
        Err(never) => match never {},
    }
}

pub(crate) fn context_from_turns<M: std::borrow::Borrow<Message>, E>(
    messages: impl DoubleEndedIterator<Item = Result<M, E>>,
    max_tokens: usize,
) -> Result<String, E> {
    let mut recent = Vec::new();
    let mut accumulated = 0usize;
    let mut dropped = 0;
    for message in messages.rev() {
        let message = message?;
        let Some(block) = render_turn(message.borrow()) else {
            continue;
        };
        let cost = estimate_block_tokens(&block);
        if dropped > 0 || (!recent.is_empty() && accumulated.saturating_add(cost) > max_tokens) {
            dropped += 1;
        } else {
            accumulated = accumulated.saturating_add(cost);
            recent.push(block);
        }
    }

    let mut out = String::from(HEADER);
    out.push_str("\n\n");
    if dropped > 0 {
        out.push_str(&truncation_note(dropped));
        out.push_str("\n\n");
    }
    for block in recent.iter().rev() {
        out.push_str(block);
    }
    out.push_str(TASK_SEPARATOR);
    out.push_str("\n\n");
    Ok(out)
}

/// Render each surviving turn into a framed block (already terminated with a
/// blank line). Empty / whitespace-only turns and tool results are skipped, and
/// a re-entered compaction summary becomes a `[Summary]:` turn.
fn render_turn(message: &Message) -> Option<String> {
    let (role, text) = match message {
        Message::User(u) => ("User", user_text(&u.content)),
        Message::Assistant(a) => ("Assistant", assistant_text(&a.content)),
        Message::ToolResult(_) => return None,
        _ => return None,
    };
    let body = text.trim();
    if body.is_empty() {
        return None;
    }
    if matches!(message, Message::User(_)) {
        if let Some(summary) = as_summary(&text).filter(|summary| !summary.trim().is_empty()) {
            return Some(format!("[Summary]: {}\n\n", summary.trim()));
        }
    }
    Some(format!("[{role}]: {body}\n\n"))
}

/// Estimates a rendered turn's token count using a conservative `chars / 4`.
fn estimate_block_tokens(block: &str) -> usize {
    block.chars().count().div_ceil(4)
}

/// The `[Note: …]` line inserted after the header when older turns are dropped.
fn truncation_note(dropped: usize) -> String {
    let turns = if dropped == 1 { "turn" } else { "turns" };
    format!("[Note: {dropped} earlier {turns} omitted to fit the parent-context budget.]")
}

/// Extract the text of a user message, normalizing both content shapes (a bare
/// string and a block array). Image blocks contribute nothing. Never panics.
fn user_text(content: &UserContent) -> String {
    match content {
        UserContent::Text(s) => s.clone(),
        UserContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|b| match b {
                InputContent::Text(t) => Some(t.text.as_str()),
                InputContent::Image(_) => None,
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// Extracts text parts from an assistant content vector, ignoring thinking and
/// tool-call blocks.
fn assistant_text(content: &[AssistantContent]) -> String {
    content
        .iter()
        .filter_map(|c| match c {
            AssistantContent::Text(t) => Some(t.text.as_str()),
            AssistantContent::Thinking(_) | AssistantContent::ToolCall(_) => None,
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

/// If `text` is a re-entered summary (a compaction/branch summary re-enters the
/// context wrapped in a `<summary>…</summary>` block — see `agent::compaction`),
/// return the inner summary body. Otherwise `None`.
fn as_summary(text: &str) -> Option<&str> {
    let open = text.find("<summary>")? + "<summary>".len();
    let close = text.rfind("</summary>")?;
    (close > open).then(|| &text[open..close])
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawyer_ai::{AssistantMessage, ImageContent, TextContent, UserMessage};

    fn user(text: &str) -> Message {
        Message::User(UserMessage {
            content: UserContent::Text(text.to_string()),
            timestamp: 0,
        })
    }

    /// Builds an assistant message with a single plain-text part.
    fn assistant(text: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![AssistantContent::Text(TextContent {
                text: text.to_string(),
                text_signature: None,
            })],
            ..Default::default()
        })
    }

    #[test]
    fn flattens_user_and_assistant_turns_with_framing() {
        let blob = build_parent_context(&[
            user("where is auth handled?"),
            assistant("auth lives in auth.rs"),
        ]);
        assert!(blob.starts_with("# Parent Conversation Context\n\n"));
        assert!(blob.contains("[User]: where is auth handled?"));
        assert!(blob.contains("[Assistant]: auth lives in auth.rs"));
        assert!(blob.trim_end().ends_with("--- # Your Task"));
    }

    #[test]
    fn assistant_string_content_does_not_panic() {
        // Read the assistant content vector defensively so plain text flattens
        // cleanly.
        let blob = build_parent_context(&[assistant("just a string answer")]);
        assert!(blob.contains("[Assistant]: just a string answer"));
    }

    #[test]
    fn user_block_content_is_normalized() {
        // Mixed text+image blocks: the text is extracted, the image ignored.
        let msg = Message::User(UserMessage {
            content: UserContent::Blocks(vec![
                InputContent::Text(TextContent {
                    text: "look at this".to_string(),
                    text_signature: None,
                }),
                InputContent::Image(ImageContent {
                    data: "AAAA".to_string(),
                    mime_type: "image/png".to_string(),
                }),
            ]),
            timestamp: 0,
        });
        let blob = build_parent_context(&[msg]);
        assert!(blob.contains("[User]: look at this"));
    }

    #[test]
    fn compaction_summary_becomes_a_summary_turn() {
        let summary = user(
            "The conversation history before this point was compacted into the following \
             summary:\n\n<summary>\nthe user wants auth refactored\n</summary>",
        );
        let blob = build_parent_context(&[summary]);
        assert!(blob.contains("[Summary]: the user wants auth refactored"));
        assert!(!blob.contains("[User]: The conversation history"));
    }

    #[test]
    fn empty_turns_and_tool_results_are_skipped() {
        use sawyer_ai::ToolResultMessage;
        let blob = build_parent_context(&[
            user("   "),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "c1".to_string(),
                tool_name: "ls".to_string(),
                content: vec![InputContent::Text(TextContent {
                    text: "file.rs".to_string(),
                    text_signature: None,
                })],
                details: None,
                is_error: false,
                timestamp: 0,
            }),
            assistant("done"),
        ]);
        // Only the assistant turn survives between the header and the separator.
        assert!(!blob.contains("[User]:"));
        assert!(!blob.contains("file.rs"));
        assert!(blob.contains("[Assistant]: done"));
    }

    #[test]
    fn no_messages_yields_just_the_framing() {
        let blob = build_parent_context(&[]);
        assert_eq!(blob, "# Parent Conversation Context\n\n--- # Your Task\n\n");
    }

    #[test]
    fn within_budget_history_is_unchanged() {
        // A small history fits well under the default budget: no note, and the
        // output is byte-identical to a generous explicit budget.
        let messages = [
            user("where is auth handled?"),
            assistant("auth lives in auth.rs"),
        ];
        let blob = build_parent_context(&messages);
        assert!(!blob.contains("[Note:"));
        assert!(blob.contains("[User]: where is auth handled?"));
        assert!(blob.contains("[Assistant]: auth lives in auth.rs"));
        assert_eq!(blob, build_parent_context_within(&messages, 1_000_000));
    }

    #[test]
    fn over_budget_drops_oldest_and_keeps_newest() {
        // Three ~25-token turns (100 chars each). A 40-token budget keeps only the
        // newest turn and drops the two oldest.
        let messages = [
            user(&"a".repeat(100)),
            assistant(&"b".repeat(100)),
            user(&"c".repeat(100)),
        ];
        let blob = build_parent_context_within(&messages, 40);

        assert!(blob.contains("[Note: 2 earlier turns omitted to fit the parent-context budget.]"));
        // Newest turn survives; the two older ones are gone.
        assert!(blob.contains(&"c".repeat(100)));
        assert!(!blob.contains(&"a".repeat(100)));
        assert!(!blob.contains(&"b".repeat(100)));
        // Framing intact.
        assert!(blob.starts_with("# Parent Conversation Context\n\n"));
        assert!(blob.trim_end().ends_with("--- # Your Task"));
    }

    #[test]
    fn kept_turns_stay_in_chronological_order() {
        // Budget large enough for the two newest of three turns.
        let messages = [
            user(&"a".repeat(80)),
            assistant(&"b".repeat(80)),
            user(&"c".repeat(80)),
        ];
        let blob = build_parent_context_within(&messages, 60);
        assert!(blob.contains("[Note: 1 earlier turn omitted to fit the parent-context budget.]"));
        let b_pos = blob.find(&"b".repeat(80)).expect("b kept");
        let c_pos = blob.find(&"c".repeat(80)).expect("c kept");
        assert!(b_pos < c_pos, "older kept turn must precede newer");
        assert!(!blob.contains(&"a".repeat(80)));
    }

    #[test]
    fn single_oversized_turn_is_kept_whole() {
        // One turn far larger than the budget is still emitted in full (no empty
        // context), and there is no drop note because nothing was dropped.
        let messages = [user(&"z".repeat(400))];
        let blob = build_parent_context_within(&messages, 10);
        assert!(blob.contains(&"z".repeat(400)));
        assert!(!blob.contains("[Note:"));
    }
}
