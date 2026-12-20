//! Context compaction and branch summaries.
//!
//! This module handles token estimation, compaction decisions, cut-point
//! selection, and LLM summary generation.
//!
//! Summary entries (`compaction`, `branch_summary`, and `custom_message`)
//! convert to plain `user` messages with prefix and suffix wrappers during
//! branch replay. See [`crate::session::build_session_context`].
//!
//! Rules:
//! - Cut-point selection prefers a `user`-message turn boundary. When one turn
//!   exceeds the recent budget, the cut falls back to an assistant message
//!   inside that turn, and the summary covers the turn prefix in the same
//!   request. A cut never splits a tool call from its result.
//! - The summary input fits within the model window. When history exceeds the
//!   window, long items are truncated first and middle messages are omitted
//!   next. Both counts are reported in [`InputOmission`].
//! - A failed, empty, or truncated summary returns an error. The caller keeps
//!   its original messages and persists nothing.
//! - During a run, the shared controller requests compaction at turn
//!   boundaries. Session composition also supports explicit compaction.

use serde_json::Value;

use sawyer_ai::{complete_simple, AbortSignal, AssistantContent, Message, Model, ThinkingLevel};

#[cfg(any(test, feature = "legacy-test-support"))]
use crate::session::{build_session_context, Session, SessionEntry, SessionError};
#[cfg(test)]
use sawyer_ai::{InputContent, StopReason, Usage};
#[cfg(test)]
pub(crate) use sawyer_runtime_host::compaction::user_text_message;
use sawyer_runtime_host::compaction::FileOperations;
pub use sawyer_runtime_host::compaction::{
    calculate_context_tokens, compaction_trigger_tokens, estimate_context_tokens, estimate_tokens,
    serialize_conversation, should_compact, CompactionDetails, CompactionInfo, CompactionSettings,
    GeneratedSummary, InputOmission, DEFAULT_THRESHOLD_PERCENT,
};
#[cfg(any(test, feature = "legacy-test-support"))]
use sawyer_runtime_host::compaction::{
    compute_file_lists, find_message_cut, format_file_operations,
};

/// Collect file operations from `read`, `write`, and `edit` tool calls that
/// carry a string `path` argument.
pub(crate) fn extract_file_ops_from_message(message: &Message, ops: &mut FileOperations) {
    let Message::Assistant(assistant) = message else {
        return;
    };
    for block in &assistant.content {
        let AssistantContent::ToolCall(tool_call) = block else {
            continue;
        };
        let Some(path) = tool_call.arguments.get("path").and_then(Value::as_str) else {
            continue;
        };
        match tool_call.name.as_str() {
            "read" => {
                ops.read.insert(path.to_string());
            }
            "write" => {
                ops.written.insert(path.to_string());
            }
            "edit" => {
                ops.edited.insert(path.to_string());
            }
            _ => {}
        }
    }
}

pub use sawyer_runtime_session::replay::{
    BRANCH_SUMMARY_PREFIX, BRANCH_SUMMARY_SUFFIX, COMPACTION_SUMMARY_PREFIX,
    COMPACTION_SUMMARY_SUFFIX,
};
/// Marker placed in the summary input where messages were omitted, from
/// `crates/agent/prompts/compaction/omitted.md`. `{count}` is the message count.
const OMITTED_MARKER: &str = include_str!("../prompts/compaction/omitted.md");

/// Outcome of a compaction: the summary plus where retained history resumes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactionResult {
    pub summary: String,
    pub first_kept_entry_id: String,
    pub tokens_before: usize,
    /// What the summary input left out.
    pub omission: InputOmission,
}

/// A compaction failure during summary generation.
#[derive(Debug, thiserror::Error)]
pub enum CompactionError {
    #[error("summary generation failed: {0}")]
    Summary(String),
}

/// A failure while compacting a legacy JSONL session.
#[cfg(any(test, feature = "legacy-test-support"))]
#[derive(Debug, thiserror::Error)]
pub enum LegacyCompactionError {
    #[error("session error: {0}")]
    Session(#[from] SessionError),
    #[error(transparent)]
    Compaction(#[from] CompactionError),
}

#[cfg(any(test, feature = "legacy-test-support"))]
pub(crate) use sawyer_runtime_session::replay::entry_to_message;

/// Prepared compaction: what to summarize and where retained history resumes.
#[cfg(any(test, feature = "legacy-test-support"))]
struct Preparation {
    first_kept_entry_id: String,
    messages_to_summarize: Vec<Message>,
    tokens_before: usize,
    previous_summary: Option<String>,
    file_ops: FileOperations,
}

/// Select the cut point and gather the history to summarize, or `None` when
/// compaction does not apply (empty branch, already compacted at the leaf, or
/// nothing old enough to summarize).
#[cfg(any(test, feature = "legacy-test-support"))]
fn prepare(path: &[SessionEntry], settings: &CompactionSettings) -> Option<Preparation> {
    if path.is_empty() || matches!(path.last(), Some(SessionEntry::Compaction { .. })) {
        return None;
    }

    // Boundary: start after the previous compaction's retained history, if any.
    let prev_compaction = path
        .iter()
        .enumerate()
        .rev()
        .find_map(|(idx, entry)| match entry {
            SessionEntry::Compaction {
                summary,
                first_kept_entry_id,
                details,
                from_hook,
                ..
            } => Some((idx, summary, first_kept_entry_id, details, *from_hook)),
            _ => None,
        });
    let (boundary_start, previous_summary) = match prev_compaction {
        Some((idx, summary, first_kept, _, _)) => {
            // A forward reference cannot skip messages appended after the summary.
            let start = path[..idx]
                .iter()
                .position(|e| e.id() == first_kept)
                .unwrap_or(idx + 1);
            (start, Some(summary.clone()))
        }
        None => (0, None),
    };

    let tokens_before = estimate_context_tokens(&build_session_context(path).messages);
    let first_kept_index = find_cut_index(path, boundary_start, settings.keep_recent_tokens)?;

    // Summarize [boundary_start, first_kept_index); keep the rest.
    let messages_to_summarize: Vec<Message> = path[boundary_start..first_kept_index]
        .iter()
        .filter_map(|e| entry_to_message(e, 0))
        .collect();
    if messages_to_summarize.is_empty() {
        return None;
    }

    // Carry forward the previous compaction's file lists when it was not
    // produced by a hook.
    let mut file_ops = FileOperations::default();
    if let Some((_, _, _, details, from_hook)) = prev_compaction {
        if from_hook != Some(true) {
            if let Some(details) = details
                .as_ref()
                .and_then(|d| serde_json::from_value::<CompactionDetails>(d.clone()).ok())
            {
                file_ops.read.extend(details.read_files);
                file_ops.edited.extend(details.modified_files);
            }
        }
    }
    for message in &messages_to_summarize {
        extract_file_ops_from_message(message, &mut file_ops);
    }

    Some(Preparation {
        first_kept_entry_id: path[first_kept_index].id().to_string(),
        messages_to_summarize,
        tokens_before,
        previous_summary,
        file_ops,
    })
}

/// Find the index of the first retained entry in `path[boundary_start..]`, with
/// the same rules as [`find_message_cut`] over the entries that contribute a
/// message. `None` when nothing before the cut can be summarized.
#[cfg(any(test, feature = "legacy-test-support"))]
fn find_cut_index(
    path: &[SessionEntry],
    boundary_start: usize,
    keep_recent_tokens: usize,
) -> Option<usize> {
    let (indices, messages): (Vec<usize>, Vec<Message>) = path
        .iter()
        .enumerate()
        .skip(boundary_start)
        .filter_map(|(i, e)| entry_to_message(e, 0).map(|m| (i, m)))
        .unzip();
    let cut = find_message_cut(&messages, keep_recent_tokens, 1);
    (cut > 0).then(|| indices[cut])
}

/// The session entry that starts the history an in-loop compaction kept: the
/// entry of `info.first_kept`, found by counting `info.messages_kept` back from
/// the leaf over the entries that make up the context of `path`. `None` when the
/// entries do not match the loop's messages. The caller must then not persist
/// the compaction, because a wrong entry would drop or repeat history on
/// replay.
#[cfg(any(test, feature = "legacy-test-support"))]
pub fn first_kept_entry_id(path: &[SessionEntry], info: &CompactionInfo) -> Option<String> {
    if info.messages_kept == 0 || info.messages_summarized == 0 {
        return None;
    }
    if matches!(path.last(), Some(SessionEntry::Compaction { .. })) {
        return None;
    }
    // The entries in context order, as `build_session_context` replays them.
    let last_compaction = path
        .iter()
        .enumerate()
        .rev()
        .find_map(|(idx, entry)| match entry {
            SessionEntry::Compaction {
                first_kept_entry_id,
                ..
            } => Some((idx, first_kept_entry_id.as_str())),
            _ => None,
        });
    let mut in_context: Vec<&SessionEntry> = Vec::new();
    match last_compaction {
        Some((idx, first_kept_entry_id)) => {
            if let Some(start) = path[..idx]
                .iter()
                .position(|e| e.id() == first_kept_entry_id)
            {
                in_context.extend(&path[start..idx]);
            }
            in_context.extend(&path[idx + 1..]);
        }
        None => in_context.extend(path),
    }
    in_context.retain(|e| entry_to_message(e, 0).is_some());
    let replayed = in_context.len() + usize::from(last_compaction.is_some());
    if replayed != info.messages_summarized + info.messages_kept {
        return None;
    }
    let index = in_context.len().checked_sub(info.messages_kept)?;
    let entry = in_context[index];
    match entry {
        SessionEntry::Message { message, .. } if message.as_ref() != &info.first_kept => None,
        _ => Some(entry.id().to_string()),
    }
}

pub const SUMMARIZATION_SYSTEM_PROMPT: &str = include_str!("../prompts/compaction/system.md");

/// Instruction that asks for a fresh checkpoint summary, from
/// `crates/agent/prompts/compaction/summarize.md`.
const SUMMARIZATION_PROMPT: &str = include_str!("../prompts/compaction/summarize.md");

/// Instruction that folds new messages into an existing summary, from
/// `crates/agent/prompts/compaction/update.md`.
const UPDATE_SUMMARIZATION_PROMPT: &str = include_str!("../prompts/compaction/update.md");

/// Compact a session's active branch by summarizing old history and appending
/// a compaction entry. Returns `None` when nothing can be compacted.
///
/// The summary includes `<read-files>` and `<modified-files>` sections for the
/// compacted range. Those lists are also stored on the entry's `details` so
/// later compactions carry them forward.
#[cfg(any(test, feature = "legacy-test-support"))]
pub async fn compact_session(
    session: &mut Session,
    model: &Model,
    settings: &CompactionSettings,
    custom_instructions: Option<&str>,
    signal: Option<AbortSignal>,
) -> Result<Option<CompactionResult>, LegacyCompactionError> {
    let path = session.branch(None)?;
    let Some(prep) = prepare(&path, settings) else {
        return Ok(None);
    };

    let generated = generate_summary(SummaryRequest {
        messages: &prep.messages_to_summarize,
        model,
        reserve_tokens: settings.reserve_tokens,
        previous_summary: prep.previous_summary.as_deref(),
        custom_instructions,
        signal,
        headers: None,
        session: crate::config::SessionIds {
            session_id: Some(session.metadata().id.clone()),
            parent_session_id: None,
        },
    })
    .await?;
    let mut summary = generated.text;

    let (read_files, modified_files) = compute_file_lists(&prep.file_ops);
    summary.push_str(&format_file_operations(&read_files, &modified_files));
    let details = serde_json::to_value(CompactionDetails {
        read_files,
        modified_files,
    })
    .ok();

    session
        .append_compaction_with_details(
            summary.clone(),
            prep.first_kept_entry_id.clone(),
            prep.tokens_before as i64,
            details,
        )
        .await?;

    Ok(Some(CompactionResult {
        summary,
        first_kept_entry_id: prep.first_kept_entry_id,
        tokens_before: prep.tokens_before,
        omission: generated.omission,
    }))
}

/// Use low effort only when the model supports it within the summary budget.
pub(crate) fn summary_reasoning(model: &Model, reserve_tokens: usize) -> Option<ThinkingLevel> {
    if !model.reasoning
        || model
            .compat
            .as_ref()
            .and_then(|c| c.supports_reasoning_effort)
            == Some(false)
        || model
            .thinking_level_map
            .as_ref()
            .and_then(|m| m.get(&sawyer_ai::ModelThinkingLevel::Low))
            == Some(&None)
    {
        return None;
    }
    // Anthropic adds 1,024 output tokens to its minimum low thinking budget of 2,048.
    if model.api == sawyer_ai::api::ANTHROPIC_MESSAGES
        && sawyer_runtime_host::compaction::summary_output_budget(model, reserve_tokens) < 3072
    {
        return None;
    }
    Some(ThinkingLevel::Low)
}

pub(crate) fn prompts() -> sawyer_runtime_host::compaction::CompactionPrompts<'static> {
    sawyer_runtime_host::compaction::CompactionPrompts {
        system: SUMMARIZATION_SYSTEM_PROMPT,
        summarize: SUMMARIZATION_PROMPT,
        update: UPDATE_SUMMARIZATION_PROMPT,
        retry: include_str!("../prompts/compaction/retry.md"),
        omitted: OMITTED_MARKER,
        summary_prefix: COMPACTION_SUMMARY_PREFIX,
        summary_suffix: COMPACTION_SUMMARY_SUFFIX,
    }
}
/// Inputs for one compaction summary generation call.
pub struct SummaryRequest<'a> {
    pub messages: &'a [Message],
    pub model: &'a Model,
    pub reserve_tokens: usize,
    pub previous_summary: Option<&'a str>,
    pub custom_instructions: Option<&'a str>,
    pub signal: Option<AbortSignal>,
    pub headers: Option<std::collections::BTreeMap<String, String>>,
    pub session: crate::config::SessionIds,
}

pub async fn generate_summary(
    request: SummaryRequest<'_>,
) -> Result<GeneratedSummary, CompactionError> {
    let model = request.model;
    sawyer_runtime_host::compaction::generate_summary(
        sawyer_runtime_host::compaction::SummaryRequest {
            messages: request.messages,
            model,
            reserve_tokens: request.reserve_tokens,
            previous_summary: request.previous_summary,
            custom_instructions: request.custom_instructions,
            thinking_level: summary_reasoning(model, request.reserve_tokens),
            signal: request.signal,
            headers: request.headers,
            session_id: request.session.session_id,
            parent_session_id: request.session.parent_session_id,
            prompts: prompts(),
        },
        |context, options| async move {
            complete_simple(model, context, options)
                .await
                .map_err(|e| e.to_string())
        },
    )
    .await
    .map_err(|error| CompactionError::Summary(error.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawyer_ai::{AssistantMessage, TextContent};

    #[test]
    fn summary_effort_respects_model_support_and_budget() {
        let provider = sawyer_ai::providers::faux::register_faux_provider(Default::default());
        let mut model = provider.get_model().clone();
        assert_eq!(summary_reasoning(&model, 4000), None);
        model.reasoning = true;
        assert_eq!(summary_reasoning(&model, 4000), Some(ThinkingLevel::Low));
        model.thinking_level_map = Some([(sawyer_ai::ModelThinkingLevel::Low, None)].into());
        assert_eq!(summary_reasoning(&model, 4000), None);
        model.thinking_level_map = None;
        model.api = sawyer_ai::api::ANTHROPIC_MESSAGES.into();
        assert_eq!(summary_reasoning(&model, 3839), None);
        assert_eq!(summary_reasoning(&model, 3840), Some(ThinkingLevel::Low));
        model.max_tokens = 2000;
        assert_eq!(summary_reasoning(&model, 4000), None);
        provider.unregister();
    }

    fn assistant_with_usage(text: &str, total_tokens: u64) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![AssistantContent::Text(TextContent {
                text: text.to_string(),
                text_signature: None,
            })],
            usage: Usage {
                total_tokens,
                ..Default::default()
            },
            stop_reason: StopReason::Stop,
            ..Default::default()
        })
    }

    fn assistant_tool_call(name: &str, path: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![AssistantContent::ToolCall(sawyer_ai::ToolCall {
                id: "tc".to_string(),
                name: name.to_string(),
                arguments: serde_json::json!({ "path": path }),
                thought_signature: None,
            })],
            stop_reason: StopReason::ToolUse,
            ..Default::default()
        })
    }

    #[test]
    fn file_ops_split_read_only_from_modified() {
        let messages = vec![
            assistant_tool_call("read", "/only_read.rs"),
            assistant_tool_call("read", "/both.rs"),
            assistant_tool_call("edit", "/both.rs"),
            assistant_tool_call("write", "/written.rs"),
        ];
        let mut ops = FileOperations::default();
        for message in &messages {
            extract_file_ops_from_message(message, &mut ops);
        }
        let (read_files, modified_files) = compute_file_lists(&ops);
        // `/both.rs` was edited, so it is modified (not read-only).
        assert_eq!(read_files, vec!["/only_read.rs".to_string()]);
        assert_eq!(
            modified_files,
            vec!["/both.rs".to_string(), "/written.rs".to_string()]
        );

        let formatted = format_file_operations(&read_files, &modified_files);
        assert!(formatted.contains("<read-files>\n/only_read.rs\n</read-files>"));
        assert!(formatted.contains("<modified-files>\n/both.rs\n/written.rs\n</modified-files>"));
    }

    fn user(text: &str) -> Message {
        user_text_message(text.to_string(), 0)
    }

    fn tool_call(id: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![AssistantContent::ToolCall(sawyer_ai::ToolCall {
                id: id.to_string(),
                name: "echo".to_string(),
                arguments: serde_json::json!({}),
                thought_signature: None,
            })],
            stop_reason: StopReason::ToolUse,
            ..Default::default()
        })
    }

    fn tool_result(id: &str, text: &str) -> Message {
        Message::ToolResult(sawyer_ai::ToolResultMessage {
            tool_call_id: id.to_string(),
            tool_name: "echo".to_string(),
            content: vec![InputContent::Text(TextContent {
                text: text.to_string(),
                text_signature: None,
            })],
            details: None,
            is_error: false,
            timestamp: 0,
        })
    }

    fn msg_entry(id: &str, message: Message) -> SessionEntry {
        SessionEntry::Message {
            id: id.to_string(),
            parent_id: None,
            timestamp: "t".to_string(),
            message: Box::new(message),
        }
    }

    fn compaction_entry(id: &str, first_kept: &str) -> SessionEntry {
        SessionEntry::Compaction {
            id: id.to_string(),
            parent_id: None,
            timestamp: "t".to_string(),
            summary: "S".to_string(),
            first_kept_entry_id: first_kept.to_string(),
            tokens_before: 1,
            details: None,
            from_hook: None,
        }
    }

    #[test]
    fn prepare_without_a_safe_cut_returns_none_instead_of_panicking() {
        // After the previous compaction only one tool unit remains: no turn
        // boundary and no earlier unit to summarize.
        let path = vec![
            msg_entry("e1", user("old")),
            msg_entry("e2", tool_call("a")),
            compaction_entry("c1", "e2"),
            msg_entry("e3", tool_result("a", "out")),
        ];
        assert!(prepare(&path, &CompactionSettings::default()).is_none());
    }

    #[test]
    fn prepare_keeps_the_tool_call_with_its_result() {
        let path = vec![
            msg_entry("e1", user(&"old ".repeat(100))),
            msg_entry("e2", tool_call("a")),
            msg_entry("e3", user("steer")),
            msg_entry("e4", tool_result("a", "out")),
        ];
        let settings = CompactionSettings {
            keep_recent_tokens: 1,
            ..Default::default()
        };
        let prep = prepare(&path, &settings).expect("a safe cut exists");
        assert_eq!(prep.first_kept_entry_id, "e2");
        assert_eq!(prep.messages_to_summarize.len(), 1);
    }

    fn info(summarized: usize, kept: usize, first_kept: Message) -> CompactionInfo {
        CompactionInfo {
            summary: "S".to_string(),
            tokens_before: 10,
            tokens_after: 5,
            messages_summarized: summarized,
            messages_kept: kept,
            first_kept,
            omission: InputOmission::default(),
            read_files: Vec::new(),
            modified_files: Vec::new(),
        }
    }

    #[test]
    fn first_kept_entry_matches_the_loop_cut() {
        let path = vec![
            msg_entry("e1", user("old")),
            msg_entry("e2", tool_call("a")),
            msg_entry("e3", tool_result("a", "out")),
            msg_entry("e4", user("new")),
        ];
        // The loop cut inside the turn, at the tool call.
        assert_eq!(
            first_kept_entry_id(&path, &info(1, 3, tool_call("a"))).as_deref(),
            Some("e2")
        );
        // A message that differs from the entry: do not persist.
        assert!(first_kept_entry_id(&path, &info(1, 3, user("other"))).is_none());
        // A count that does not add up to the replayed context: do not persist.
        assert!(first_kept_entry_id(&path, &info(2, 3, tool_call("a"))).is_none());
    }

    #[test]
    fn forward_retained_reference_replays_without_a_reversed_slice_panic() {
        let path = vec![
            compaction_entry("summary", "later"),
            msg_entry("later", user("later")),
        ];
        assert_eq!(
            build_session_context(&path).messages,
            vec![
                user(&format!(
                    "{COMPACTION_SUMMARY_PREFIX}S{COMPACTION_SUMMARY_SUFFIX}"
                )),
                user("later"),
            ]
        );
    }

    #[test]
    fn forward_retained_reference_selects_first_kept_without_a_reversed_slice_panic() {
        let path = vec![
            compaction_entry("summary", "later"),
            msg_entry("later", user("later")),
        ];
        assert_eq!(
            first_kept_entry_id(&path, &info(1, 1, user("later"))).as_deref(),
            Some("later")
        );
    }

    #[test]
    fn forward_retained_reference_preparation_does_not_drop_earlier_messages() {
        let path = vec![
            compaction_entry("summary", "m2"),
            msg_entry("m1", user("first")),
            msg_entry("m2", user("second")),
            msg_entry("m3", user("third")),
        ];
        let prep = prepare(
            &path,
            &CompactionSettings {
                keep_recent_tokens: 1,
                ..Default::default()
            },
        )
        .expect("two old messages can be summarized");
        assert_eq!(
            prep.messages_to_summarize,
            vec![user("first"), user("second")]
        );
        assert_eq!(prep.first_kept_entry_id, "m3");
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(128))]
        #[test]
        fn prop_retained_reference_preserves_replayed_messages(
            before in 1usize..6,
            after in 3usize..8,
            reference_kind in 0usize..4,
            pick in 0usize..8,
        ) {
            // Independent ordinal oracle: only an earlier message can name a
            // retained prefix; every message after the summary always survives.
            let retained = (reference_kind == 0).then_some(pick % before);
            let reference = match reference_kind {
                0 => format!("m{}", pick % before),
                1 => "summary".into(),
                2 => format!("m{}", before + pick % after),
                _ => "absent".into(),
            };
            let mut path = Vec::new();
            let mut expected = Vec::new();
            let mut ids = Vec::new();
            for i in 0..before + after {
                if i == before {
                    path.push(compaction_entry("summary", &reference));
                }
                let id = format!("m{i}");
                let message = user(&format!("message {i}"));
                if i >= before || retained.is_some_and(|start| i >= start) {
                    expected.push(message.clone());
                    ids.push(id.clone());
                }
                path.push(msg_entry(&id, message));
            }
            let mut replay = vec![user(&format!(
                "{COMPACTION_SUMMARY_PREFIX}S{COMPACTION_SUMMARY_SUFFIX}"
            ))];
            replay.extend(expected.clone());
            proptest::prop_assert_eq!(build_session_context(&path).messages, replay);
            for cut in 0..expected.len() {
                proptest::prop_assert_eq!(
                    first_kept_entry_id(&path, &info(1 + cut, expected.len() - cut, expected[cut].clone())),
                    Some(ids[cut].clone())
                );
            }
            let prep = prepare(&path, &CompactionSettings {
                keep_recent_tokens: 1,
                ..Default::default()
            }).expect("at least two messages can be summarized");
            let cut = ids.iter().position(|id| id == &prep.first_kept_entry_id).unwrap();
            let mut reconstructed = prep.messages_to_summarize;
            reconstructed.extend_from_slice(&expected[cut..]);
            proptest::prop_assert_eq!(reconstructed, expected);
        }
    }

    #[test]
    fn first_kept_entry_counts_the_replayed_context_after_a_compaction() {
        // Replayed context: [summary, e2, e3, e4]; the loop kept [e3, e4].
        let path = vec![
            msg_entry("e1", user("old")),
            msg_entry("e2", user("kept before")),
            compaction_entry("c1", "e2"),
            msg_entry("e3", user("after")),
            msg_entry("e4", assistant_with_usage("reply", 0)),
        ];
        assert_eq!(
            first_kept_entry_id(&path, &info(2, 2, user("after"))).as_deref(),
            Some("e3")
        );
        // The branch already ends in a compaction.
        let mut ended = path.clone();
        ended.push(compaction_entry("c2", "e3"));
        assert!(first_kept_entry_id(&ended, &info(2, 2, user("after"))).is_none());
    }
}
