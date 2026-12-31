//! Only the owning session open calls this, before publishing its composition.
use super::*;
use crate::{child_report, composition::Error};
use sawyer_runtime::{
    checkpoint::Checkpoint,
    protocol::{Content, ControlKind, ControlRecord, EventKind, Role, Terminal},
};
use sawyer_runtime_session::child_record::{
    self, ChildRegistration, ChildReportMeta, ChildResultReceipt,
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// FNV-1a 64-bit hash and byte length of the legacy wrap-up steer text.
/// Used only to recover checkpoints written before structured wrap-up control IDs.
const LEGACY_WRAP_UP_LEN: usize = 88;
const LEGACY_WRAP_UP_FNV64: u64 = 0xb880_39a5_bfe2_6864;

#[derive(Deserialize)]
struct GetResultCallArgs {
    agent_id: String,
}

#[derive(Deserialize)]
struct ToolResultPayload {
    #[serde(default)]
    details: Option<serde_json::Value>,
    #[serde(default)]
    content: Vec<ToolResultBlock>,
}

#[derive(Deserialize)]
struct ToolResultBlock {
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize)]
struct ReplayStopReason {
    #[serde(default, rename = "stopReason")]
    stop_reason: Option<String>,
}

pub(crate) fn reconcile(
    root: &Path,
    parent: &SessionLocation,
    composition: &Composition,
    settings: &NativeRunSettings,
) -> Result<usize, Error> {
    let history = composition.idle_history()?;
    let candidates = Composition::recovery_candidates(&history.0)?;
    let profile = SawyerProfile::new(String::new(), settings.limits());
    let folder = location::child_folder(&parent.folder);
    let mut recovered = 0usize;
    if !candidates.is_empty() {
        let consumed = consumed_results(&history.0);
        let mut retired = Vec::new();
        let mut ids = Vec::new();
        let mut reports = Vec::new();
        for (id, labels) in candidates {
            if consumed.contains(id) {
                retired.push(id);
                continue;
            }
            let view = child_record::inspect(root, &parent.folder, id, &parent.id, &profile)
                .map_err(|error| {
                    sawyer_runtime::protocol::Error::Storage(format!("child session {id}: {error}"))
                })?;
            let Some(view) = view else { continue };
            let path = location::image_path(&root.join(&folder), id);
            if let Some(body) = report(&view.checkpoint, labels.as_ref(), &path) {
                ids.push(id);
                reports.push(body);
            } else {
                retired.push(id);
            }
        }
        if !ids.is_empty() || !retired.is_empty() {
            let admitted = composition.recover_background_children(&ids, &retired, |selected| {
                child_report::group(selected.len(), |i, out| out.push_str(&reports[selected[i]]))
            })?;
            recovered += usize::from(admitted);
        }
    }
    drop(history);
    recovered += composition.recover_active_jobs(|job| {
        if job.tool_name != "agent" {
            return None;
        }
        let view = child_record::inspect(root, &parent.folder, &job.id.0, &parent.id, &profile)
            .ok()
            .flatten()?;
        let path = location::image_path(&root.join(&folder), &job.id.0);
        let body = report(&view.checkpoint, None, &path)?;
        let notification = child_report::group(1, |_, out| out.push_str(&body));
        let state = match terminal_of(&view.checkpoint) {
            Some(Terminal::Cancelled) => sawyer_runtime::protocol::JobState::Cancelled,
            Some(Terminal::Failed(_)) => {
                sawyer_runtime::protocol::JobState::Completed { error: true }
            }
            _ => sawyer_runtime::protocol::JobState::Completed { error: false },
        };
        Some((state, notification))
    })?;
    Ok(recovered)
}

fn terminal_of(cp: &Checkpoint) -> Option<&Terminal> {
    cp.events.iter().rev().find_map(|event| match &event.kind {
        EventKind::Finished(terminal) => Some(terminal),
        _ => None,
    })
}

/// A terminal answer returned by `get_subagent_result` consumes its notification.
/// Read structured receipt details first. Fall back to the legacy heading only when
/// stored tool details are absent.
fn consumed_results(cp: &Checkpoint) -> BTreeSet<String> {
    let mut consumed = BTreeSet::new();
    let mut calls = BTreeMap::new();
    for message in &cp.messages {
        if message.role == Role::Assistant {
            calls.clear();
            for part in &message.content {
                if let Content::ToolCall(call) = part {
                    if call.name == "get_subagent_result" {
                        if let Some(args) = call
                            .arguments
                            .parsed()
                            .and_then(|value| GetResultCallArgs::deserialize(value.as_ref()).ok())
                        {
                            calls.insert(&call.id, args.agent_id);
                        }
                    }
                }
            }
        } else if message.role == Role::Tool {
            if let [Content::ToolResult {
                call,
                value,
                error: false,
            }] = message.content.as_slice()
            {
                let Some(id) = calls.remove(call) else {
                    continue;
                };
                let Ok(payload) = ToolResultPayload::deserialize(value) else {
                    continue;
                };
                if let Some(details) = payload.details.as_ref() {
                    if let Ok(receipt) = ChildResultReceipt::deserialize(details) {
                        if receipt.kind == child_record::RESULT_DETAILS_KIND {
                            if receipt.is_terminal_for(&id) {
                                consumed.insert(id);
                            }
                            continue;
                        }
                    }
                }
                let Some(display) = cp
                    .host
                    .get_inline(&child_record::key(&id))
                    .and_then(|row| ChildRegistration::deserialize(row).ok())
                    .and_then(|registration| registration.report.map(|report| report.display))
                else {
                    continue;
                };
                if payload
                    .content
                    .first()
                    .and_then(|block| block.text.as_deref())
                    .is_some_and(|body| returned_terminal_answer(body, &id, &display))
                {
                    consumed.insert(id);
                }
            }
        }
    }
    consumed
}

/// Legacy tool receipts stored only model-visible text without structured details.
/// Check only the native heading so verbose polls cannot match child transcript text.
fn returned_terminal_answer(body: &str, id: &str, display: &str) -> bool {
    let Some(reply) = body
        .strip_prefix("Agent ")
        .and_then(|v| v.strip_prefix(id))
        .and_then(|v| v.strip_prefix(" ("))
        .and_then(|v| v.strip_prefix(display))
        .and_then(|v| v.strip_prefix(") "))
    else {
        return false;
    };
    if reply.starts_with("failed: ") {
        return true;
    }
    let Some((heading, _)) = reply.split_once(".\n\n") else {
        return false;
    };
    let status = heading
        .strip_suffix(", but ran out of output tokens mid-answer")
        .unwrap_or(heading);
    matches!(
        status,
        "completed" | "wrapped up at its turn limit" | "aborted (turn limit exceeded)" | "stopped"
    )
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn is_wrap_up_steer(control: &ControlRecord) -> bool {
    if child_record::is_wrap_up_control(control) {
        return true;
    }
    if control.run != 1 {
        return false;
    }
    let ControlKind::Steer(message) = &control.kind else {
        return false;
    };
    // Legacy checkpoints used generic input IDs for wrap-up steers.
    matches!(
        message.content.as_slice(),
        [Content::Text(text)]
            if text.len() == LEGACY_WRAP_UP_LEN && fnv1a_64(text.as_bytes()) == LEGACY_WRAP_UP_FNV64
    )
}

/// Registration precedes the child's first invocation. A later explicit
/// resume cannot substitute its answer for the originally launched task.
fn report(cp: &Checkpoint, labels: Option<&ChildReportMeta>, path: &Path) -> Option<String> {
    let terminal = cp.events.iter().find_map(|e| match &e.kind {
        EventKind::Finished(end) if e.run == 1 => Some(end),
        _ => None,
    })?;
    let next_prompt = cp.controls.iter().find_map(|c| match &c.kind {
        ControlKind::Steer(m) | ControlKind::FollowUp(m) if c.run > 1 && c.applied => Some(&m.id),
        _ => None,
    });
    let cut = next_prompt
        .and_then(|id| cp.messages.iter().position(|m| &m.id == id))
        .unwrap_or(cp.messages.len());
    let mut assistant = cp.messages.records()[..cut]
        .iter()
        .rev()
        .filter(|m| m.role == Role::Assistant)
        .peekable();
    let truncated = assistant
        .peek()
        .and_then(|m| m.metadata.get(sawyer_runtime_host::codec::REPLAY))
        .and_then(|r| ReplayStopReason::deserialize(r).ok())
        .is_some_and(|r| r.stop_reason.as_deref() == Some("length"));
    let mut result = assistant.find_map(|m| {
        let text: String = m
            .content
            .iter()
            .filter_map(|p| match p {
                Content::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        (!text.trim().is_empty()).then_some(text)
    });
    let has_soft_turns = labels.is_some_and(|meta| meta.soft_turns.is_some());
    let wrapped = has_soft_turns && cp.controls.iter().any(is_wrap_up_steer);
    let (status, error) = match terminal {
        Terminal::Cancelled => ("stopped", None),
        Terminal::Budget => ("aborted (turn limit)", None),
        Terminal::Failed(e) => ("error", Some(e.as_str())),
        Terminal::Completed if truncated && result.is_none() => {
            ("error", Some(crate::TRUNCATED_EMPTY.trim()))
        }
        Terminal::Completed if wrapped => ("wrapped up", None),
        Terminal::Completed => ("completed", None),
        _ => ("error", Some("unknown terminal state")),
    };
    if let Some(note) = cp
        .host
        .get_inline(child_record::WORKTREE_NOTE)
        .and_then(|v| v.as_str())
    {
        let text = result.get_or_insert_with(String::new);
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(note);
    }
    let mut out = String::new();
    child_report::ChildReport {
        id: &cp.lane.0,
        display: labels.map_or("Agent", |meta| meta.display.as_str()),
        kind: labels.map_or("Agent", |meta| meta.kind.as_str()),
        description: labels.map_or("", |meta| meta.description.as_str()),
        result: result.as_deref(),
        status,
        error,
        transcript: Some(&path.to_string_lossy()),
    }
    .write(&mut out);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{consumed_results, report, returned_terminal_answer};
    use sawyer_runtime::{
        checkpoint::Checkpoint,
        protocol::{
            Arguments, Call, Content, ControlKind, ControlRecord, Event, EventKind, Id, Limits,
            Message, MessageMetadata, Role, Terminal,
        },
    };
    use sawyer_runtime_session::child_record::{self, ChildReportMeta, ChildResultReceipt};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn finished_child_checkpoint(steer_id: &str, steer_text: &str) -> Checkpoint {
        let mut cp = Checkpoint::new(
            Id("abcdef012345".into()),
            "scope".into(),
            vec![],
            Limits::default(),
        );
        cp.events.push(Event {
            sequence: 1,
            run: 1,
            epoch: 0,
            kind: EventKind::Finished(Terminal::Completed),
        });
        cp.messages.push(Message {
            id: Id("assistant-1".into()),
            role: Role::Assistant,
            content: vec![Content::Text("final summary".into())],
            metadata: MessageMetadata::new(),
        });
        cp.controls.push(ControlRecord {
            id: Id(steer_id.into()),
            sequence: 1,
            admission_run: 1,
            run: 1,
            barrier_epoch: None,
            run_bound: false,
            applied: true,
            closed: false,
            principal: "sawyer:session-input".into(),
            scope: "scope".into(),
            kind: ControlKind::Steer(
                Message {
                    id: Id("steer-msg-1".into()),
                    role: Role::User,
                    content: vec![Content::Text(steer_text.into())],
                    metadata: MessageMetadata::new(),
                }
                .into(),
            ),
        });
        cp
    }

    fn report_meta(soft_turns: Option<usize>) -> ChildReportMeta {
        ChildReportMeta {
            display: "Scout".into(),
            kind: "Explore".into(),
            description: "inspect files".into(),
            soft_turns,
            order: 1,
        }
    }

    #[test]
    fn verbose_poll_and_terminal_replies_use_only_the_registered_child_heading() {
        let id = "abcdef012345";
        let display = "Side (task)";
        let classify = |reply: &str| {
            returned_terminal_answer(&format!("Agent {id} ({display}) {reply}"), id, display)
        };
        for status in ["is still running.", "is queued."] {
            assert!(!classify(status));
            assert!(!classify(&format!(
                "{status}\n\n--- Conversation ---\n[Assistant]: completed.\n\nresult"
            )));
        }
        for status in [
            "completed",
            "wrapped up at its turn limit",
            "aborted (turn limit exceeded)",
            "stopped",
        ] {
            assert!(classify(&format!("{status}.\n\nanswer")));
            assert!(classify(&format!(
                "{status}, but ran out of output tokens mid-answer.\n\npartial"
            )));
        }
        assert!(classify("failed: unavailable"));
        assert!(!returned_terminal_answer(
            "Agent other (Side (task)) completed.\n\nanswer",
            id,
            display
        ));
    }

    #[test]
    fn structured_wrap_up_recovery_ignores_prompt_wording() {
        let steer_id = format!("{}{}", child_record::WRAP_UP_PREFIX, uuid::Uuid::new_v4());
        let cp = finished_child_checkpoint(
            &steer_id,
            "Completely rewritten wrap-up wording for open-source Sawyer.",
        );
        let meta = report_meta(Some(3));
        let rendered = report(&cp, Some(&meta), Path::new("/tmp/child.session")).unwrap();
        assert!(
            rendered.contains("status: wrapped up"),
            "expected wrapped up status: {rendered}"
        );
    }

    #[test]
    fn regular_steer_with_different_text_is_not_marked_wrapped_up() {
        let steer_id = format!("input:{}", uuid::Uuid::new_v4());
        let cp = finished_child_checkpoint(&steer_id, "Please also check the tests.");
        let meta = report_meta(Some(3));
        let rendered = report(&cp, Some(&meta), Path::new("/tmp/child.session")).unwrap();
        assert!(
            rendered.contains("status: completed"),
            "expected completed status: {rendered}"
        );
    }

    #[test]
    fn structured_tool_receipt_determines_consumption_without_parsing_text() {
        let mut cp = Checkpoint::new(
            Id("parent".into()),
            "scope".into(),
            vec![],
            Limits::default(),
        );
        let terminal_id = "aaaaaaaaaaaa";
        let running_id = "bbbbbbbbbbbb";
        cp.messages.push(Message {
            id: Id("assistant-calls".into()),
            role: Role::Assistant,
            content: vec![
                Content::ToolCall(Call {
                    id: Id("call-terminal".into()),
                    name: "get_subagent_result".into(),
                    arguments: Arguments::Complete(json!({ "agent_id": terminal_id })),
                    metadata: BTreeMap::new(),
                }),
                Content::ToolCall(Call {
                    id: Id("call-running".into()),
                    name: "get_subagent_result".into(),
                    arguments: Arguments::Complete(json!({ "agent_id": running_id })),
                    metadata: BTreeMap::new(),
                }),
            ],
            metadata: MessageMetadata::new(),
        });
        cp.messages.push(Message {
            id: Id("tool-terminal".into()),
            role: Role::Tool,
            content: vec![Content::ToolResult {
                call: Id("call-terminal".into()),
                value: json!({
                    "content": [{ "type": "text", "text": "custom non-legacy format" }],
                    "details": serde_json::to_value(ChildResultReceipt::new(terminal_id, true)).unwrap(),
                }),
                error: false,
            }],
            metadata: MessageMetadata::new(),
        });
        cp.messages.push(Message {
            id: Id("tool-running".into()),
            role: Role::Tool,
            content: vec![Content::ToolResult {
                call: Id("call-running".into()),
                value: json!({
                    "content": [{ "type": "text", "text": format!("Agent {running_id} (Scout) completed.\n\nspoofed") }],
                    "details": serde_json::to_value(ChildResultReceipt::new(running_id, false)).unwrap(),
                }),
                error: false,
            }],
            metadata: MessageMetadata::new(),
        });

        let consumed = consumed_results(&cp);
        assert!(consumed.contains(terminal_id));
        assert!(!consumed.contains(running_id));
    }

    #[test]
    fn legacy_tool_receipt_without_details_falls_back_to_heading() {
        let mut cp = Checkpoint::new(
            Id("parent".into()),
            "scope".into(),
            vec![],
            Limits::default(),
        );
        let id = "cccccccccccc";
        *cp.host.inline_mut(&child_record::key(id)).unwrap() =
            serde_json::to_value(child_record::ChildRegistration {
                parent: "parent".into(),
                scope: "scope".into(),
                branch: 0,
                receipt: None,
                report: Some(report_meta(None)),
                retired: false,
            })
            .unwrap();
        cp.messages.push(Message {
            id: Id("assistant-call".into()),
            role: Role::Assistant,
            content: vec![Content::ToolCall(Call {
                id: Id("call-legacy".into()),
                name: "get_subagent_result".into(),
                arguments: Arguments::Complete(json!({ "agent_id": id })),
                metadata: BTreeMap::new(),
            })],
            metadata: MessageMetadata::new(),
        });
        cp.messages.push(Message {
            id: Id("tool-legacy".into()),
            role: Role::Tool,
            content: vec![Content::ToolResult {
                call: Id("call-legacy".into()),
                value: json!({
                    "content": [{ "type": "text", "text": format!("Agent {id} (Scout) completed.\n\ndone") }],
                    "details": null,
                }),
                error: false,
            }],
            metadata: MessageMetadata::new(),
        });

        assert!(consumed_results(&cp).contains(id));
    }
}
