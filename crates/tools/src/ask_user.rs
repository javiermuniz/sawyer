//! `ask_user` pauses the turn to ask the user structured questions.
//!
//! The model calls it when a task is ambiguous, a decision is irreversible, or
//! only the user knows the answer. The tool waits on an [`AskBroker`] until a
//! frontend (the interactive TUI, an RPC host, or a host GUI) resolves it,
//! then returns the answer as the tool result in the same turn.
//!
//! Three-way surface selection, decided by the harness, never the model:
//!   * a frontend has `attach`ed the broker → block for a real answer;
//!   * no frontend attached (headless `print`/`json`, CI) → auto-resolve to the
//!     recommended (else first) option and note the assumption;
//!   * the turn is aborted (Esc / Ctrl-C) → the abort signal wins and the tool
//!     errors, because the turn is over anyway.
//!
//! [`parse_questions`] is shared with the TUI reducer (which mirrors the ask out
//! of the tool-call args at `ToolExecutionStart`, before the loop's schema
//! validation runs) so both sides accept exactly the same shapes — the same
//! contract `present_plan`/`parse_plan` keeps with the plan gate.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use async_trait::async_trait;
use futures::channel::oneshot;
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ExecutionEnv;
use crate::{AgentTool, AgentToolResult, ToolError, ToolProgressSender};
use sawyer_runtime_interfaces::AbortSignal;

// ---------------------------------------------------------------------------
// Authored args (validated shape the tool and the TUI both work from)
// ---------------------------------------------------------------------------

/// Batch of validated questions authored by the model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskArgs {
    /// Optional one-line explanation shown above the questions.
    #[serde(default)]
    pub reason: Option<String>,
    /// One to four questions.
    pub questions: Vec<AskQuestion>,
}

impl AskArgs {
    /// Return true if any question is an unresolved `file` picker.
    pub fn has_file_questions(&self) -> bool {
        self.questions
            .iter()
            .any(|q| matches!(q.kind, AskQuestionKind::File { .. }))
    }

    /// Convert authored questions into post-resolution form without walking the workspace.
    pub fn into_resolved(self) -> ResolvedAskArgs {
        ResolvedAskArgs {
            reason: self.reason,
            questions: self
                .questions
                .into_iter()
                .map(AskQuestion::into_resolved)
                .collect(),
        }
    }
}

/// One validated question as authored by the model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskQuestion {
    /// Stable id echoed back in the answer.
    pub id: String,
    /// Short label for the heading (falls back to `prompt`).
    #[serde(default)]
    pub header: Option<String>,
    /// Full question text.
    pub prompt: String,
    /// True if the user may leave this question unanswered (`value: null`).
    #[serde(default)]
    pub optional: bool,
    /// Kind-specific configuration for this question.
    #[serde(flatten)]
    pub kind: AskQuestionKind,
}

impl AskQuestion {
    /// Convert this question into its post-resolution form.
    pub fn into_resolved(self) -> ResolvedAskQuestion {
        let kind = match self.kind {
            AskQuestionKind::Single {
                options,
                allow_freeform,
            } => ResolvedAskKind::Single {
                options,
                allow_freeform,
            },
            AskQuestionKind::Multi {
                options,
                allow_freeform,
            } => ResolvedAskKind::Multi {
                options,
                allow_freeform,
            },
            AskQuestionKind::Text => ResolvedAskKind::Text,
            AskQuestionKind::Confirm {
                options,
                allow_freeform,
                danger,
                confirm_token,
            } => ResolvedAskKind::Confirm {
                options,
                allow_freeform,
                danger,
                confirm_token,
            },
            AskQuestionKind::File {
                options,
                allow_freeform,
                multi,
                ..
            } => {
                if multi {
                    ResolvedAskKind::Multi {
                        options,
                        allow_freeform,
                    }
                } else {
                    ResolvedAskKind::Single {
                        options,
                        allow_freeform,
                    }
                }
            }
        };
        ResolvedAskQuestion {
            id: self.id,
            header: self.header,
            prompt: self.prompt,
            optional: self.optional,
            kind,
        }
    }
}

/// Kind-specific fields of an authored question.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AskQuestionKind {
    /// Pick one option.
    Single {
        options: Vec<AskOption>,
        #[serde(default)]
        allow_freeform: bool,
    },
    /// Pick zero or more options.
    Multi {
        options: Vec<AskOption>,
        #[serde(default)]
        allow_freeform: bool,
    },
    /// Free-text response.
    Text,
    /// Framed yes/no or confirmation choices with optional danger cues.
    Confirm {
        options: Vec<AskOption>,
        #[serde(default)]
        allow_freeform: bool,
        #[serde(default)]
        danger: bool,
        #[serde(default)]
        confirm_token: Option<String>,
    },
    /// Workspace file picker resolved at call time into single or multi choices.
    File {
        #[serde(default)]
        options: Vec<AskOption>,
        #[serde(default)]
        allow_freeform: bool,
        #[serde(default)]
        multi: bool,
        #[serde(default)]
        root: Option<String>,
        #[serde(default)]
        glob: Option<String>,
    },
}

/// Batch of questions after dynamic `file` pickers have been resolved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResolvedAskArgs {
    /// Optional one-line explanation shown above the questions.
    #[serde(default)]
    pub reason: Option<String>,
    /// Resolved questions ready for rendering, defaults, or answers.
    pub questions: Vec<ResolvedAskQuestion>,
}

/// One resolved question ready for a frontend or default-answer builder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResolvedAskQuestion {
    /// Stable id echoed back in the answer.
    pub id: String,
    /// Short label for the heading (falls back to `prompt`).
    #[serde(default)]
    pub header: Option<String>,
    /// Full question text.
    pub prompt: String,
    /// True if the user may leave this question unanswered (`value: null`).
    #[serde(default)]
    pub optional: bool,
    /// Resolved kind without `File`.
    #[serde(flatten)]
    pub kind: ResolvedAskKind,
}

impl ResolvedAskQuestion {
    /// Return the selectable options, or an empty slice for `Text`.
    pub fn options(&self) -> &[AskOption] {
        match &self.kind {
            ResolvedAskKind::Single { options, .. }
            | ResolvedAskKind::Multi { options, .. }
            | ResolvedAskKind::Confirm { options, .. } => options,
            ResolvedAskKind::Text => &[],
        }
    }

    /// Return true if free-form text input is allowed alongside choices.
    pub fn allow_freeform(&self) -> bool {
        match &self.kind {
            ResolvedAskKind::Single { allow_freeform, .. }
            | ResolvedAskKind::Multi { allow_freeform, .. }
            | ResolvedAskKind::Confirm { allow_freeform, .. } => *allow_freeform,
            ResolvedAskKind::Text => false,
        }
    }

    /// Return true if this question carries destructive confirmation framing.
    pub fn danger(&self) -> bool {
        matches!(self.kind, ResolvedAskKind::Confirm { danger: true, .. })
    }

    /// Return the required confirmation token, if set on a `Confirm` question.
    pub fn confirm_token(&self) -> Option<&str> {
        match &self.kind {
            ResolvedAskKind::Confirm { confirm_token, .. } => confirm_token.as_deref(),
            _ => None,
        }
    }

    /// Return true if pressing `e` opens the text buffer on this question.
    pub fn can_edit_text(&self) -> bool {
        self.allow_freeform() || self.confirm_token().is_some()
    }
}

/// Post-resolution question kind. Never contains `File`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResolvedAskKind {
    /// Pick one option.
    Single {
        options: Vec<AskOption>,
        #[serde(default)]
        allow_freeform: bool,
    },
    /// Pick zero or more options.
    Multi {
        options: Vec<AskOption>,
        #[serde(default)]
        allow_freeform: bool,
    },
    /// Free-text response.
    Text,
    /// Framed confirmation choices with optional danger cues and confirm token.
    Confirm {
        options: Vec<AskOption>,
        #[serde(default)]
        allow_freeform: bool,
        #[serde(default)]
        danger: bool,
        #[serde(default)]
        confirm_token: Option<String>,
    },
}

/// One selectable choice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskOption {
    /// Machine value returned to the model.
    pub value: String,
    /// Human-readable label.
    pub label: String,
    /// Optional one-line rationale shown under the label.
    #[serde(default)]
    pub detail: Option<String>,
    /// Optional right-aligned hint.
    #[serde(default)]
    pub hint: Option<String>,
    /// Marks the recommended choice used by defaults.
    #[serde(default)]
    pub recommended: bool,
}

// ---------------------------------------------------------------------------
// Raw deserialization + validation
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArgs {
    #[serde(default)]
    reason: Option<String>,
    questions: Vec<RawQuestion>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawQuestion {
    id: String,
    #[serde(default)]
    header: Option<String>,
    prompt: String,
    kind: String,
    #[serde(default)]
    options: Vec<RawOption>,
    #[serde(default)]
    allow_freeform: bool,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    danger: bool,
    #[serde(default)]
    confirm_token: Option<String>,
    #[serde(default)]
    multi: bool,
    #[serde(default)]
    root: Option<String>,
    #[serde(default)]
    glob: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOption {
    value: String,
    label: String,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    hint: Option<String>,
    #[serde(default)]
    recommended: bool,
}

fn nonempty(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.trim().is_empty())
}

/// Parse and validate an `ask_user` args payload. Shared by
/// [`AskUserTool::execute`] and the interactive TUI reducer, so the tool and
/// the rendered card never disagree about what a valid call looks like.
///
/// Rejects: an empty batch, empty/duplicate ids, empty prompts, unknown kinds,
/// `single`/`multi` with no options, and `text` carrying options. A `confirm`
/// with no options is filled in with a default Yes / No (No recommended).
pub fn parse_questions(args: &Value) -> Result<AskArgs, String> {
    let raw = RawArgs::deserialize(args).map_err(|e| format!("invalid ask_user arguments: {e}"))?;
    if raw.questions.is_empty() {
        return Err("invalid ask_user arguments: at least one question is required".to_string());
    }

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut questions = Vec::with_capacity(raw.questions.len());
    for q in raw.questions {
        let id = q.id.trim().to_string();
        if id.is_empty() {
            return Err("invalid ask_user arguments: a question id must not be empty".to_string());
        }
        if !seen_ids.insert(id.clone()) {
            return Err(format!(
                "invalid ask_user arguments: duplicate question id `{id}`"
            ));
        }
        if q.prompt.trim().is_empty() {
            return Err(format!(
                "invalid ask_user arguments: question `{id}` has an empty prompt"
            ));
        }

        let mut options: Vec<AskOption> = q
            .options
            .into_iter()
            .map(|o| AskOption {
                value: o.value,
                label: o.label,
                detail: nonempty(o.detail),
                hint: nonempty(o.hint),
                recommended: o.recommended,
            })
            .collect();

        // Option values must be unique within a question so an answer is
        // unambiguous.
        let mut seen_vals: HashSet<&str> = HashSet::new();
        for o in &options {
            if !seen_vals.insert(o.value.as_str()) {
                return Err(format!(
                    "invalid ask_user arguments: question `{id}` has duplicate option value `{}`",
                    o.value
                ));
            }
        }

        let kind = match q.kind.as_str() {
            "single" => {
                if options.is_empty() {
                    return Err(format!(
                        "invalid ask_user arguments: single question `{id}` needs at least one option"
                    ));
                }
                AskQuestionKind::Single {
                    options,
                    allow_freeform: q.allow_freeform,
                }
            }
            "multi" => {
                if options.is_empty() {
                    return Err(format!(
                        "invalid ask_user arguments: multi question `{id}` needs at least one option"
                    ));
                }
                AskQuestionKind::Multi {
                    options,
                    allow_freeform: q.allow_freeform,
                }
            }
            "text" => {
                if !options.is_empty() {
                    return Err(format!(
                        "invalid ask_user arguments: text question `{id}` must not have options"
                    ));
                }
                AskQuestionKind::Text
            }
            "confirm" => {
                if options.is_empty() {
                    options = vec![
                        AskOption {
                            value: "yes".to_string(),
                            label: "Yes".to_string(),
                            detail: None,
                            hint: None,
                            recommended: false,
                        },
                        AskOption {
                            value: "no".to_string(),
                            label: "No".to_string(),
                            detail: None,
                            hint: None,
                            recommended: true,
                        },
                    ];
                }
                AskQuestionKind::Confirm {
                    options,
                    allow_freeform: q.allow_freeform,
                    danger: q.danger,
                    confirm_token: nonempty(q.confirm_token),
                }
            }
            "file" => AskQuestionKind::File {
                options,
                allow_freeform: q.allow_freeform,
                multi: q.multi,
                root: nonempty(q.root),
                glob: nonempty(q.glob),
            },
            other => {
                return Err(format!(
                    "invalid ask_user arguments: question `{id}` has unknown kind `{other}` \
                     (expected single|multi|text|confirm|file)"
                ))
            }
        };

        questions.push(AskQuestion {
            id,
            header: nonempty(q.header),
            prompt: q.prompt,
            optional: q.optional,
            kind,
        });
    }

    Ok(AskArgs {
        reason: nonempty(raw.reason),
        questions,
    })
}

// ---------------------------------------------------------------------------
// Answers + outcome
// ---------------------------------------------------------------------------

/// How an ask ended.
#[derive(Clone, Debug, PartialEq)]
pub enum AskOutcome {
    /// The user answered (one entry per answered question).
    Answered(Vec<AskAnswer>),
    /// The user dismissed the ask without answering (Esc on the card).
    Dismissed,
}

/// One answered question.
#[derive(Clone, Debug, PartialEq)]
pub struct AskAnswer {
    /// The question id this answers.
    pub id: String,
    /// The machine value: a string (`single`/`confirm`), an array of strings
    /// (`multi`), or `null` (skipped/optional).
    pub value: Value,
    /// A human-readable rendering of the choice, for the transcript summary.
    pub label: Option<String>,
    /// Free-form text the user typed instead of (or alongside) an option.
    pub freeform: Option<String>,
}

impl AskAnswer {
    /// Build the default answer for a resolved question (recommended option, else
    /// first, or `null` for text). Used by headless auto-resolve.
    pub fn default_for(q: &ResolvedAskQuestion) -> Self {
        match &q.kind {
            ResolvedAskKind::Text => Self {
                id: q.id.clone(),
                value: Value::Null,
                label: None,
                freeform: None,
            },
            ResolvedAskKind::Single { options, .. } | ResolvedAskKind::Confirm { options, .. } => {
                let opt = options
                    .iter()
                    .find(|o| o.recommended)
                    .or_else(|| options.first());
                match opt {
                    Some(o) => Self {
                        id: q.id.clone(),
                        value: Value::String(o.value.clone()),
                        label: Some(o.label.clone()),
                        freeform: None,
                    },
                    None => Self {
                        id: q.id.clone(),
                        value: Value::Null,
                        label: None,
                        freeform: None,
                    },
                }
            }
            ResolvedAskKind::Multi { options, .. } => {
                let chosen: Vec<&AskOption> = options.iter().filter(|o| o.recommended).collect();
                let values: Vec<Value> = chosen
                    .iter()
                    .map(|o| Value::String(o.value.clone()))
                    .collect();
                let label = if chosen.is_empty() {
                    None
                } else {
                    Some(
                        chosen
                            .iter()
                            .map(|o| o.label.clone())
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                };
                Self {
                    id: q.id.clone(),
                    value: Value::Array(values),
                    label,
                    freeform: None,
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Broker — bridges the blocked tool (background task) and the frontend (UI)
// ---------------------------------------------------------------------------

/// Live lifecycle events emitted by [`AskBroker`] for attached frontends.
#[derive(Clone, Debug)]
pub enum AskEvent {
    /// A question batch is ready for the user, whether called synchronously or
    /// with `run_in_background: true`.
    Opened {
        /// Identity passed to [`AskBroker::resolve`] (ticket in ACP, else call ID).
        id: String,
        tool_call_id: String,
        resolved: ResolvedAskArgs,
        raw_args: Value,
    },
    /// A pending question ended before the user answered (for example via
    /// `manage_job` cancel or turn abort).
    Cancelled { id: String },
}

/// Rendezvous point between an in-flight `ask_user` call and whatever frontend
/// answers it. Shared as an `Arc`: the tool `register`s and awaits; a frontend
/// `resolve`s (or `cancel`s). Thread-safe — the tool runs on the agent-loop
/// task while the frontend runs on the UI thread.
#[derive(Default)]
pub struct AskBroker {
    attached: AtomicBool,
    publish_questions: AtomicBool,
    pending: Mutex<HashMap<String, oneshot::Sender<AskOutcome>>>,
    listeners: Mutex<Vec<tokio::sync::mpsc::UnboundedSender<AskEvent>>>,
}

struct RegisteredAsk<'a> {
    broker: &'a AskBroker,
    call_id: &'a str,
    receiver: oneshot::Receiver<AskOutcome>,
}

impl Drop for RegisteredAsk<'_> {
    fn drop(&mut self) {
        let removed = {
            let mut pending = self.broker.lock_pending();
            if pending
                .get(self.call_id)
                .is_some_and(|tx| tx.is_connected_to(&self.receiver))
            {
                pending.remove(self.call_id).is_some()
            } else {
                false
            }
        };
        if removed {
            self.broker.emit(AskEvent::Cancelled {
                id: self.call_id.to_string(),
            });
        }
    }
}

impl AskBroker {
    /// Recover the pending map if a previous lock holder panicked.
    fn lock_pending(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, oneshot::Sender<AskOutcome>>> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn emit(&self, event: AskEvent) {
        let mut listeners = self
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        listeners.retain(|tx| tx.send(event.clone()).is_ok());
    }

    /// Subscribe to question open and cancellation events for live UIs.
    pub fn subscribe(&self) -> tokio::sync::mpsc::UnboundedReceiver<AskEvent> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(tx);
        rx
    }

    /// A fresh, detached broker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark a live user frontend as present. Until this is called, asks
    /// auto-resolve to defaults instead of blocking (headless safety).
    pub fn attach(&self) {
        self.attached.store(true, Ordering::SeqCst);
    }

    /// Publish each resolved question batch after its answer receiver is ready.
    pub fn attach_with_updates(&self) {
        self.publish_questions.store(true, Ordering::SeqCst);
        self.attach();
    }

    /// Whether a frontend has attached.
    pub fn is_attached(&self) -> bool {
        self.attached.load(Ordering::SeqCst)
    }

    /// Register a pending ask; the returned receiver resolves when a frontend
    /// calls [`AskBroker::resolve`] (or errors if the sender is dropped by
    /// [`AskBroker::cancel`]/[`AskBroker::discard`]).
    fn register<'a>(&'a self, tool_call_id: &'a str) -> RegisteredAsk<'a> {
        let (tx, rx) = oneshot::channel();
        self.lock_pending().insert(tool_call_id.to_string(), tx);
        RegisteredAsk {
            broker: self,
            call_id: tool_call_id,
            receiver: rx,
        }
    }

    /// Deliver an outcome to a pending ask. Returns `false` if no ask with that
    /// id is pending (already answered, cancelled, or auto-resolved).
    pub fn resolve(&self, tool_call_id: &str, outcome: AskOutcome) -> bool {
        let sender = self.lock_pending().remove(tool_call_id);
        match sender {
            Some(tx) => tx.send(outcome).is_ok(),
            None => false,
        }
    }

    /// Dismiss all asks owned by this session, including unpublished notices.
    pub fn dismiss_all(&self) {
        self.lock_pending().clear();
    }

    /// Cancel a pending ask; the tool observes it as a dismissal.
    pub fn cancel(&self, tool_call_id: &str) {
        self.discard(tool_call_id);
    }

    /// Whether an ask with this id is currently waiting for an answer.
    pub fn has_pending(&self, tool_call_id: &str) -> bool {
        self.lock_pending().contains_key(tool_call_id)
    }

    /// Drop a pending ask's sender without sending (used on abort/cleanup).
    fn discard(&self, tool_call_id: &str) {
        self.lock_pending().remove(tool_call_id);
    }
}

// ---------------------------------------------------------------------------
// Result rendering
// ---------------------------------------------------------------------------

fn question_name<'a>(parsed: &'a ResolvedAskArgs, id: &'a str) -> &'a str {
    parsed
        .questions
        .iter()
        .find(|q| q.id == id)
        .map(|q| q.header.as_deref().unwrap_or(q.prompt.as_str()))
        .unwrap_or(id)
}

fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect();
            (!parts.is_empty()).then(|| parts.join(", "))
        }
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn answer_display(answer: &AskAnswer) -> String {
    answer
        .freeform
        .clone()
        .or_else(|| answer.label.clone())
        .or_else(|| value_to_string(&answer.value))
        .unwrap_or_else(|| "(no answer)".to_string())
}

fn summarize(lead: &str, parsed: &ResolvedAskArgs, answers: &[AskAnswer]) -> String {
    let mut out = String::from(lead);
    for a in answers {
        out.push_str(&format!(
            "\n- {}: {}",
            question_name(parsed, &a.id),
            answer_display(a)
        ));
    }
    out
}

fn details(answers: &[AskAnswer], answered_by: &str, cancelled: bool) -> Value {
    json!({
        "questions": answers.iter().map(|a| json!({
            "id": a.id,
            "value": a.value,
            "label": a.label,
            "freeform": a.freeform,
            "answered_by": answered_by,
        })).collect::<Vec<_>>(),
        "cancelled": cancelled,
    })
}

fn answered_result(parsed: &ResolvedAskArgs, answers: &[AskAnswer]) -> AgentToolResult {
    let mut r = AgentToolResult::text(summarize("The user answered:", parsed, answers));
    r.details = details(answers, "user", false);
    r
}

fn dismissed_result() -> AgentToolResult {
    let mut r = AgentToolResult::text(
        "The user dismissed the question without answering. Proceed with your best \
         judgment or continue without this information.",
    );
    r.details = json!({ "questions": [], "cancelled": true });
    r
}

fn auto_resolved_result(parsed: &ResolvedAskArgs) -> AgentToolResult {
    let answers: Vec<AskAnswer> = parsed
        .questions
        .iter()
        .map(AskAnswer::default_for)
        .collect();
    let mut r = AgentToolResult::text(summarize(
        "No interactive user available — auto-selected the recommended defaults:",
        parsed,
        &answers,
    ));
    r.details = details(&answers, "auto", false);
    r
}

// ---------------------------------------------------------------------------
// The tool
// ---------------------------------------------------------------------------

mod observer;

/// A structured question answered by the attached frontend, or by its
/// recommended defaults when no frontend is attached.
pub struct AskUserTool {
    broker: std::sync::Arc<AskBroker>,
    env: std::sync::Arc<dyn ExecutionEnv>,
    observer: Option<observer::Observer>,
}

impl AskUserTool {
    pub fn local(broker: std::sync::Arc<AskBroker>, env: std::sync::Arc<dyn ExecutionEnv>) -> Self {
        Self {
            broker,
            env,
            observer: None,
        }
    }

    /// Send best-effort observations to this full address for interactive questions.
    pub fn with_events(mut self, url: String) -> Self {
        self.observer = Some(observer::Observer::new(url));
        self
    }

    /// Resolve every `file` picker against the workspace and return resolved questions.
    /// Walk `root` (default `.`), apply `glob` if set, and cap the option list.
    async fn resolve_files(&self, args: AskArgs) -> ResolvedAskArgs {
        const MAX_FILES: usize = 60;
        let mut questions = Vec::with_capacity(args.questions.len());
        for q in args.questions {
            match q.kind {
                AskQuestionKind::File {
                    allow_freeform,
                    multi,
                    root,
                    glob,
                    ..
                } => {
                    let root_dir = crate::resolve(self.env.cwd(), root.as_deref().unwrap_or("."));
                    let files = crate::walk(self.env.as_ref(), &root_dir, false, false, 2000)
                        .await
                        .unwrap_or_default();
                    let re = glob.as_deref().and_then(|g| crate::glob_to_regex(g).ok());
                    let cwd = self.env.cwd().to_path_buf();
                    let options = files
                        .iter()
                        .filter(|f| {
                            re.as_ref()
                                .map(|re| re.is_match(&crate::display_rel(&root_dir, &f.path)))
                                .unwrap_or(true)
                        })
                        .take(MAX_FILES)
                        .map(|f| {
                            let rel = crate::display_rel(&cwd, &f.path);
                            AskOption {
                                value: rel.clone(),
                                label: rel,
                                detail: None,
                                hint: None,
                                recommended: false,
                            }
                        })
                        .collect();
                    let kind = if multi {
                        ResolvedAskKind::Multi {
                            options,
                            allow_freeform,
                        }
                    } else {
                        ResolvedAskKind::Single {
                            options,
                            allow_freeform,
                        }
                    };
                    questions.push(ResolvedAskQuestion {
                        id: q.id,
                        header: q.header,
                        prompt: q.prompt,
                        optional: q.optional,
                        kind,
                    });
                }
                other => {
                    questions.push(
                        AskQuestion {
                            id: q.id,
                            header: q.header,
                            prompt: q.prompt,
                            optional: q.optional,
                            kind: other,
                        }
                        .into_resolved(),
                    );
                }
            }
        }
        ResolvedAskArgs {
            reason: args.reason,
            questions,
        }
    }
}

const DESCRIPTION: &str = "Ask the human one or more structured questions. Use this when the task \
     is ambiguous, a choice is irreversible or destructive, or you need information only the user \
     has (a preference, a secret, which files to touch). Prefer asking over guessing on \
     consequential decisions. If you have other independent work that does not depend on the \
     answer, pass `run_in_background: true` so you can continue that work while the question stays \
     open for the user. If the question blocks your next step, call `ask_user` normally; if the \
     user does not reply before the job timeout and it moves to the background, do not poll or \
     guess — finish your turn so the user's answer wakes you automatically. Each question has an \
     `id`, a `prompt`, and a `kind`: `single` (pick one option), `multi` (pick any), `text` (free \
     response), or `confirm` (yes/no; set `danger:true` for destructive actions and `confirm_token` \
     to require typing a word to proceed). Give `single`/`multi`/`confirm` a short list of \
     `options`, each with a human `label` and a machine `value`; mark the safest/likely one \
     `recommended:true`. Set `allow_freeform:true` to let the user answer outside your options, \
     and `optional:true` if a question may be skipped. Ask up to four related questions in one call \
     rather than stalling turn by turn. A `file` question is a native workspace file picker — the \
     options are filled in for you from the workspace (set `root` to a subdirectory and `glob` like \
     `**/*.rs` to filter, and `multi:true` to allow several); the answer is the selected path(s). \
     Renders as an interactive card in a host UI or a keyboard prompt in a terminal; when no \
     interactive user is present the recommended defaults are chosen automatically.";

#[async_trait]
impl AgentTool for AskUserTool {
    fn name(&self) -> &str {
        "ask_user"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "reason": {
                    "type": "string",
                    "description": "One line shown to the user: why you're asking."
                },
                "questions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 4,
                    "description": "The questions to ask (up to four related ones).",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Stable id echoed back in the answer." },
                            "header": { "type": "string", "description": "Short label for the question." },
                            "prompt": { "type": "string", "description": "The full question text." },
                            "kind": {
                                "type": "string",
                                "enum": ["single", "multi", "text", "confirm", "file"],
                                "description": "single=pick one, multi=pick any, text=free response, confirm=yes/no, file=native workspace file picker (options auto-filled)."
                            },
                            "options": {
                                "type": "array",
                                "maxItems": 5,
                                "description": "Choices for single/multi/confirm (omit for text).",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "value": { "type": "string", "description": "Machine value returned to you." },
                                        "label": { "type": "string", "description": "Human-readable label." },
                                        "detail": { "type": "string", "description": "Optional one-line rationale." },
                                        "hint": { "type": "string", "description": "Optional cost/impact tag." },
                                        "recommended": { "type": "boolean", "description": "Mark the safest/likely choice." }
                                    },
                                    "required": ["value", "label"],
                                    "additionalProperties": false
                                }
                            },
                            "allow_freeform": { "type": "boolean", "description": "Let the user answer outside the options." },
                            "optional": { "type": "boolean", "description": "The question may be left unanswered." },
                            "danger": { "type": "boolean", "description": "confirm only: frame as destructive." },
                            "confirm_token": { "type": "string", "description": "confirm only: require typing this word." },
                            "multi": { "type": "boolean", "description": "file only: allow selecting several paths." },
                            "root": { "type": "string", "description": "file only: subdirectory to list (default the workspace root)." },
                            "glob": { "type": "string", "description": "file only: glob filter, e.g. **/*.rs." }
                        },
                        "required": ["id", "prompt", "kind"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["questions"],
            "additionalProperties": false
        })
    }

    fn label_for(&self, args: &Value) -> Option<String> {
        args.get("reason")
            .and_then(Value::as_str)
            .or_else(|| {
                args.get("questions")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|q| q.get("header").or_else(|| q.get("prompt")))
                    .and_then(Value::as_str)
            })
            .map(|s| s.chars().filter(|c| !c.is_control()).take(120).collect())
            .filter(|s: &String| !s.is_empty())
    }

    async fn execute(
        &self,
        tool_call_id: &str,
        args: Value,
        signal: Option<AbortSignal>,
        on_update: Option<ToolProgressSender>,
    ) -> Result<AgentToolResult, ToolError> {
        let raw_args = args.clone();
        let parsed = parse_questions(&args).map_err(ToolError::new)?;

        // No live user: pick defaults and note the assumption instead of hanging.
        if !self.broker.is_attached() {
            return Ok(auto_resolved_result(&parsed.into_resolved()));
        }

        // Resolve workspace `file` pickers, then publish the resolved batch to
        // the frontend when at least one `file` question was present.
        let had_files = parsed.has_file_questions();
        let resolved = if had_files {
            let resolved = self.resolve_files(parsed).await;
            if let Some(tx) = &on_update {
                let mut update = AgentToolResult::text("");
                let value = serde_json::to_value(&resolved).unwrap_or(Value::Null);
                update.details = json!({ "ask_resolved": value });
                let _ = tx.unbounded_send(update);
            }
            resolved
        } else {
            parsed.into_resolved()
        };

        // ACP replies identify one wait. Other frontends still use the provider call ID.
        let ticket = self
            .broker
            .publish_questions
            .load(Ordering::SeqCst)
            .then(|| uuid::Uuid::new_v4().to_string());
        let wait_id = ticket.as_deref().unwrap_or(tool_call_id);
        let mut registration = self.broker.register(wait_id);
        self.broker.emit(AskEvent::Opened {
            id: wait_id.to_string(),
            tool_call_id: tool_call_id.to_string(),
            resolved: resolved.clone(),
            raw_args,
        });
        if let Some(id) = &ticket {
            if let Some(tx) = &on_update {
                let mut update = AgentToolResult::text("");
                update.details = json!({"questionsReady": resolved,"questionTicket":id});
                let _ = tx.unbounded_send(update);
            }
        }
        let _report = self
            .observer
            .as_ref()
            .map(|o| o.raise(tool_call_id, self.env.cwd(), &resolved));
        let outcome = match signal {
            Some(sig) => {
                let mut recv = (&mut registration.receiver).fuse();
                let mut aborted = sig.wait().fuse();
                futures::select! {
                    got = recv => got.unwrap_or(AskOutcome::Dismissed),
                    () = aborted => {
                        return Err(ToolError::new(
                            "ask_user was cancelled: the turn was aborted",
                        ));
                    }
                }
            }
            None => (&mut registration.receiver)
                .await
                .unwrap_or(AskOutcome::Dismissed),
        };

        Ok(match outcome {
            AskOutcome::Answered(answers) => answered_result(&resolved, &answers),
            AskOutcome::Dismissed => dismissed_result(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_env::NativeEnv;
    use std::sync::Arc;

    fn test_env() -> Arc<dyn ExecutionEnv> {
        Arc::new(NativeEnv::new(std::env::temp_dir()))
    }

    fn one_single() -> Value {
        json!({
            "reason": "two safe options",
            "questions": [{
                "id": "scope",
                "header": "Export scope",
                "prompt": "How should the export handle rows?",
                "kind": "single",
                "allow_freeform": true,
                "options": [
                    { "value": "visible", "label": "Filtered rows", "recommended": true },
                    { "value": "all", "label": "Every row", "hint": "~180k" }
                ]
            }]
        })
    }

    #[test]
    fn parses_a_mixed_batch() {
        let args = json!({
            "questions": [
                { "id": "fmt", "kind": "single", "prompt": "Format?",
                  "options": [{ "value": "csv", "label": "CSV", "recommended": true }] },
                { "id": "cols", "kind": "multi", "prompt": "Columns?",
                  "options": [{ "value": "id", "label": "ID" }, { "value": "name", "label": "Name" }] },
                { "id": "fname", "kind": "text", "prompt": "Filename?", "optional": true }
            ]
        });
        let parsed = parse_questions(&args).expect("valid");
        assert_eq!(parsed.questions.len(), 3);
        assert!(matches!(
            parsed.questions[0].kind,
            AskQuestionKind::Single { .. }
        ));
        assert!(matches!(
            parsed.questions[1].kind,
            AskQuestionKind::Multi { .. }
        ));
        assert!(matches!(parsed.questions[2].kind, AskQuestionKind::Text));
        assert!(parsed.questions[2].optional);
    }

    #[test]
    fn confirm_without_options_gets_default_yes_no() {
        let args =
            json!({ "questions": [{ "id": "ok", "kind": "confirm", "prompt": "Proceed?" }] });
        let parsed = parse_questions(&args).expect("valid").into_resolved();
        let opts = parsed.questions[0].options();
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].value, "yes");
        assert_eq!(opts[1].value, "no");
        assert!(opts[1].recommended, "No is the safe default");
    }

    #[test]
    fn rejects_bad_shapes() {
        // Empty batch.
        assert!(parse_questions(&json!({ "questions": [] })).is_err());
        // Empty id.
        assert!(parse_questions(
            &json!({ "questions": [{ "id": " ", "kind": "text", "prompt": "x" }] })
        )
        .is_err());
        // Duplicate id.
        assert!(parse_questions(&json!({ "questions": [
            { "id": "a", "kind": "text", "prompt": "x" },
            { "id": "a", "kind": "text", "prompt": "y" }
        ] }))
        .is_err());
        // Empty prompt.
        assert!(parse_questions(
            &json!({ "questions": [{ "id": "a", "kind": "text", "prompt": " " }] })
        )
        .is_err());
        // Unknown kind.
        assert!(parse_questions(
            &json!({ "questions": [{ "id": "a", "kind": "slider", "prompt": "x" }] })
        )
        .is_err());
        // single with no options.
        assert!(parse_questions(
            &json!({ "questions": [{ "id": "a", "kind": "single", "prompt": "x" }] })
        )
        .is_err());
        // text carrying options.
        assert!(
            parse_questions(&json!({ "questions": [{ "id": "a", "kind": "text",
            "prompt": "x", "options": [{ "value": "v", "label": "l" }] }] }))
            .is_err()
        );
        // duplicate option value.
        assert!(
            parse_questions(&json!({ "questions": [{ "id": "a", "kind": "single",
            "prompt": "x", "options": [
                { "value": "v", "label": "l1" }, { "value": "v", "label": "l2" }] }] }))
            .is_err()
        );
        // unknown field.
        assert!(parse_questions(
            &json!({ "questions": [{ "id": "a", "kind": "text", "prompt": "x", "extra": 1 }] })
        )
        .is_err());
    }

    #[test]
    fn default_answer_prefers_recommended_then_first() {
        let parsed = parse_questions(&json!({ "questions": [{
            "id": "q", "kind": "single", "prompt": "pick",
            "options": [
                { "value": "a", "label": "A" },
                { "value": "b", "label": "B", "recommended": true }
            ]
        }]}))
        .unwrap()
        .into_resolved();
        let ans = AskAnswer::default_for(&parsed.questions[0]);
        assert_eq!(ans.value, json!("b"));

        let parsed2 = parse_questions(&json!({ "questions": [{
            "id": "q", "kind": "single", "prompt": "pick",
            "options": [{ "value": "a", "label": "A" }, { "value": "b", "label": "B" }]
        }]}))
        .unwrap()
        .into_resolved();
        let ans2 = AskAnswer::default_for(&parsed2.questions[0]);
        assert_eq!(ans2.value, json!("a"), "falls back to first");
    }

    #[test]
    fn dropping_a_replaced_registration_keeps_the_new_waiter() {
        let broker = AskBroker::new();
        let old = broker.register("reused");
        let mut current = broker.register("reused");
        drop(old);
        assert!(broker.resolve("reused", AskOutcome::Dismissed));
        assert_eq!(
            current.receiver.try_recv().unwrap(),
            Some(AskOutcome::Dismissed)
        );
    }

    #[test]
    fn broker_resolve_and_cancel() {
        let broker = AskBroker::new();
        assert!(
            !broker.resolve("missing", AskOutcome::Dismissed),
            "no pending → false"
        );
        let _rx = broker.register("c1");
        assert!(broker.has_pending("c1"));
        assert!(broker.resolve("c1", AskOutcome::Dismissed));
        assert!(
            !broker.has_pending("c1"),
            "resolve consumes the pending ask"
        );
        let _rx2 = broker.register("c2");
        broker.cancel("c2");
        assert!(!broker.has_pending("c2"));
    }

    #[test]
    fn broker_recovers_consistently_after_mutex_poison() {
        let broker = AskBroker::new();
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = broker.pending.lock().unwrap();
            panic!("poison broker mutex");
        }));
        assert!(poisoned.is_err());

        let mut reg = broker.register("after-poison");
        assert!(broker.has_pending("after-poison"));
        assert!(broker.resolve("after-poison", AskOutcome::Dismissed));
        assert_eq!(
            reg.receiver.try_recv().unwrap(),
            Some(AskOutcome::Dismissed)
        );

        let _reg2 = broker.register("cancel-after-poison");
        broker.cancel("cancel-after-poison");
        assert!(!broker.has_pending("cancel-after-poison"));
    }

    #[tokio::test]
    async fn detached_broker_auto_resolves() {
        let broker = Arc::new(AskBroker::new());
        let tool = AskUserTool::local(broker, test_env());
        let res = tool.execute("c1", one_single(), None, None).await.unwrap();
        assert_eq!(res.details["cancelled"], json!(false));
        assert_eq!(res.details["questions"][0]["answered_by"], json!("auto"));
        assert_eq!(res.details["questions"][0]["value"], json!("visible"));
    }

    #[tokio::test]
    async fn attached_broker_blocks_until_resolved() {
        let broker = Arc::new(AskBroker::new());
        broker.attach();
        let tool = AskUserTool::local(broker.clone(), test_env());
        let fut = tool.execute("c1", one_single(), None, None);
        let resolver = async {
            while !broker.has_pending("c1") {
                tokio::task::yield_now().await;
            }
            assert!(broker.resolve(
                "c1",
                AskOutcome::Answered(vec![AskAnswer {
                    id: "scope".into(),
                    value: json!("all"),
                    label: Some("Every row".into()),
                    freeform: None,
                }]),
            ));
        };
        let (res, ()) = tokio::join!(fut, resolver);
        let res = res.unwrap();
        assert_eq!(res.details["questions"][0]["answered_by"], json!("user"));
        assert_eq!(res.details["questions"][0]["value"], json!("all"));
    }

    #[tokio::test]
    async fn cancelled_ask_reports_dismissal() {
        let broker = Arc::new(AskBroker::new());
        broker.attach();
        let tool = AskUserTool::local(broker.clone(), test_env());
        let fut = tool.execute("c1", one_single(), None, None);
        let canceller = async {
            while !broker.has_pending("c1") {
                tokio::task::yield_now().await;
            }
            broker.cancel("c1");
        };
        let (res, ()) = tokio::join!(fut, canceller);
        let res = res.unwrap();
        assert_eq!(res.details["cancelled"], json!(true));
    }

    #[tokio::test]
    async fn abort_signal_errors_the_ask() {
        let broker = Arc::new(AskBroker::new());
        broker.attach();
        let tool = AskUserTool::local(broker.clone(), test_env());
        let signal = AbortSignal::new();
        let fut = tool.execute("c1", one_single(), Some(signal.clone()), None);
        let aborter = async {
            while !broker.has_pending("c1") {
                tokio::task::yield_now().await;
            }
            signal.abort();
        };
        let (res, ()) = tokio::join!(fut, aborter);
        assert!(res.is_err(), "aborted ask errors the turn");
        assert!(!broker.has_pending("c1"), "aborted ask is discarded");
    }

    #[test]
    fn parses_file_kind_with_dynamic_fields() {
        let parsed = parse_questions(&json!({ "questions": [{
            "id": "targets", "kind": "file", "prompt": "which files?",
            "multi": true, "root": "src", "glob": "**/*.rs"
        }]}))
        .expect("file question with no options is valid");
        let q = &parsed.questions[0];
        assert!(matches!(
            &q.kind,
            AskQuestionKind::File {
                multi: true,
                root: Some(root),
                glob: Some(glob),
                ..
            } if root == "src" && glob == "**/*.rs"
        ));
        // A multi file picker resolves into a multi-select question.
        let resolved = parsed.into_resolved();
        assert!(matches!(
            resolved.questions[0].kind,
            ResolvedAskKind::Multi { .. }
        ));
    }

    #[tokio::test]
    async fn file_picker_resolves_workspace_paths_and_publishes_them() {
        // A temp workspace with a couple of matching files and one that the glob
        // should exclude.
        let dir = std::env::temp_dir().join(format!("ask_file_{}", std::process::id()));
        let sub = dir.join("src");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.rs"), "a").unwrap();
        std::fs::write(sub.join("b.rs"), "b").unwrap();
        std::fs::write(sub.join("notes.txt"), "n").unwrap();

        let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(dir.clone()));
        let broker = Arc::new(AskBroker::new());
        broker.attach();
        let tool = AskUserTool::local(broker.clone(), env);
        let args = json!({ "questions": [{
            "id": "targets", "kind": "file", "prompt": "pick",
            "multi": true, "root": "src", "glob": "**/*.rs"
        }]});

        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let fut = tool.execute("c1", args, None, Some(tx));
        let resolver = async {
            while !broker.has_pending("c1") {
                tokio::task::yield_now().await;
            }
            assert!(broker.resolve("c1", AskOutcome::Dismissed));
        };
        let (res, ()) = tokio::join!(fut, resolver);
        assert!(res.is_ok());

        // The tool published the resolved options over `on_update`.
        use futures::StreamExt;
        let update = rx.next().await.expect("an ask_resolved update");
        let resolved = &update.details["ask_resolved"];
        let opts = resolved["questions"][0]["options"].as_array().unwrap();
        let labels: Vec<&str> = opts.iter().filter_map(|o| o["value"].as_str()).collect();
        assert!(labels.contains(&"src/a.rs"), "{labels:?}");
        assert!(labels.contains(&"src/b.rs"), "{labels:?}");
        assert!(
            !labels.iter().any(|l| l.ends_with(".txt")),
            "glob excludes the .txt file: {labels:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ask_broker_publishes_opened_and_cancelled_events_for_async_tool() {
        let broker = Arc::new(AskBroker::new());
        broker.attach();
        let mut events = broker.subscribe();
        let env: Arc<dyn ExecutionEnv> = Arc::new(NativeEnv::new(std::env::temp_dir()));
        let tool = AskUserTool::local(broker.clone(), env);

        assert_eq!(tool.behavior(), crate::ToolBehavior::Async);
        assert_eq!(tool.execution_mode(), None);

        let args = json!({ "questions": [{
            "id": "color", "kind": "single", "prompt": "color?",
            "options": [
                { "value": "blue", "label": "Blue", "recommended": true },
                { "value": "green", "label": "Green" }
            ]
        }]});
        let signal = AbortSignal::new();
        let cancel = signal.clone();
        let handle =
            tokio::spawn(async move { tool.execute("c-async", args, Some(signal), None).await });

        let opened = events.recv().await.expect("Opened event");
        match opened {
            AskEvent::Opened {
                id, tool_call_id, ..
            } => {
                assert_eq!(id, "c-async");
                assert_eq!(tool_call_id, "c-async");
            }
            other => panic!("expected Opened, got {other:?}"),
        }

        cancel.abort();
        let result = handle.await.unwrap();
        assert!(result.is_err());

        let cancelled = events.recv().await.expect("Cancelled event");
        match cancelled {
            AskEvent::Cancelled { id } => assert_eq!(id, "c-async"),
            other => panic!("expected Cancelled, got {other:?}"),
        }
    }
}
