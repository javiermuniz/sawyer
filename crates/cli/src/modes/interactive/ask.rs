//! `ask_user` interaction state for the interactive TUI (`Mode::Ask`).
//!
//! Pure reducer logic — no ratatui rendering (that lives in [`super::view`]) and
//! no IO. Mirrored out of the tool-call args at `ToolExecutionStart`; the shell
//! resolves the shared [`sawyer_tools::AskBroker`] with [`AskState::outcome`]
//! (submit) or a dismissal (Esc) so the blocked `ask_user` tool unblocks and the
//! turn continues.
//!
//! Navigation: ↑/↓ (or j/k) move the option cursor, Space selects (single/
//! confirm) or toggles (multi), Tab/Shift-Tab move between questions in a batch,
//! `e` opens a free-form field (when the question allows it or needs a confirm
//! token), Enter advances to the next question — or submits on the last once
//! every question is answered — and Esc dismisses.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::Deserialize;
use serde_json::{json, Value};

use sawyer_tools::ask_user::{
    AskAnswer, AskArgs, AskOutcome, ResolvedAskArgs, ResolvedAskKind, ResolvedAskQuestion,
};

/// OSC 5522 side-channel prefixes (sawyer → Lattis GUI). Emitted to stdout when
/// `SAWYER_ASK_OSC` is set: the GUI's terminal layer intercepts and strips them
/// (a real terminal ignores an unknown OSC). `ask` carries
/// `{"tool_call_id":…,"args":…}` (the raw tool args); `done` carries the bare
/// tool_call_id so the GUI can dismiss its card when the ask is answered in the
/// terminal (or the turn aborts). The JSON payload never contains a raw ESC
/// byte, so it is safe verbatim between the marker and the ST terminator.
pub const OSC_ASK_PREFIX: &[u8] = b"\x1b]5522;ask;";
pub const OSC_DONE_PREFIX: &[u8] = b"\x1b]5522;done;";
/// String Terminator (`ESC \`).
pub const OSC_ST: &[u8] = b"\x1b\\";

/// Prefix the Lattis GUI puts on a bracketed-paste it sends back to answer an
/// ask (GUI → sawyer). Zero-width so it can't collide with anything a human
/// would type; the remainder is the answer JSON. See [`parse_answer_paste`].
pub const ANSWER_SENTINEL: &str = "\u{200b}lattis-ask:";

/// Encode the `ask` OSC for `tool_call_id` carrying the raw tool `args`.
pub fn osc_ask_bytes(tool_call_id: &str, args: &Value) -> Vec<u8> {
    let payload = json!({ "tool_call_id": tool_call_id, "args": args });
    // A raw U+009C is the C1 ST, which closes the OSC early. JSON holds it
    // only inside a string, where `\u009c` is the same character.
    let json = serde_json::to_string(&payload)
        .unwrap_or_default()
        .replace('\u{9c}', "\\u009c");
    let mut out = Vec::with_capacity(OSC_ASK_PREFIX.len() + json.len() + OSC_ST.len());
    out.extend_from_slice(OSC_ASK_PREFIX);
    out.extend_from_slice(json.as_bytes());
    out.extend_from_slice(OSC_ST);
    out
}

/// Encode the `done` OSC dismissing the GUI card for `tool_call_id`.
pub fn osc_done_bytes(tool_call_id: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(OSC_DONE_PREFIX.len() + tool_call_id.len() + OSC_ST.len());
    out.extend_from_slice(OSC_DONE_PREFIX);
    out.extend_from_slice(tool_call_id.as_bytes());
    out.extend_from_slice(OSC_ST);
    out
}

#[derive(Deserialize)]
struct PasteAnswer {
    tool_call_id: String,
    #[serde(default)]
    dismissed: bool,
    #[serde(default)]
    answers: Vec<PasteAns>,
}

#[derive(Deserialize)]
struct PasteAns {
    id: String,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    freeform: Option<String>,
}

/// Parse a Lattis answer paste into `(tool_call_id, outcome)`. Returns `None`
/// for any paste that isn't a well-formed answer sentinel, so an ordinary paste
/// while the panel is up is left untouched.
pub fn parse_answer_paste(text: &str) -> Option<(String, AskOutcome)> {
    let json = text.strip_prefix(ANSWER_SENTINEL)?;
    let parsed: PasteAnswer = serde_json::from_str(json.trim()).ok()?;
    let outcome = if parsed.dismissed {
        AskOutcome::Dismissed
    } else {
        AskOutcome::Answered(
            parsed
                .answers
                .into_iter()
                .map(|a| AskAnswer {
                    id: a.id,
                    value: a.value,
                    label: a.label,
                    freeform: a.freeform,
                })
                .collect(),
        )
    };
    Some((parsed.tool_call_id, outcome))
}

/// Extract `(header, answer)` pairs from an outcome against its questions.
pub fn outcome_pairs(args: &ResolvedAskArgs, outcome: &AskOutcome) -> Vec<(String, String)> {
    let AskOutcome::Answered(answers) = outcome else {
        return Vec::new();
    };
    answers
        .iter()
        .map(|a| {
            let name = args
                .questions
                .iter()
                .find(|q| q.id == a.id)
                .map(|q| q.header.as_deref().unwrap_or(q.prompt.as_str()))
                .unwrap_or(a.id.as_str())
                .to_string();
            let val = a
                .freeform
                .clone()
                .or_else(|| a.label.clone())
                .or_else(|| a.value.as_str().map(str::to_string))
                .unwrap_or_else(|| "(skipped)".to_string());
            (name, val)
        })
        .collect()
}

/// One-line summary of an outcome against its questions.
#[allow(dead_code)]
pub fn summarize_outcome(args: &ResolvedAskArgs, outcome: &AskOutcome) -> String {
    match outcome {
        AskOutcome::Dismissed => "dismissed".to_string(),
        AskOutcome::Answered(_) => outcome_pairs(args, outcome)
            .into_iter()
            .map(|(name, val)| format!("{name}: {val}"))
            .collect::<Vec<_>>()
            .join(" \u{b7} "),
    }
}

/// What a key press did to the ask panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskKey {
    /// Consumed; stay in the panel.
    Handled,
    /// The user submitted every answer.
    Submit,
    /// The user dismissed the ask without answering.
    Dismiss,
}

/// Per-question interaction state (parallel to `args.questions`).
#[derive(Clone, Debug)]
pub struct AskItem {
    /// Highlighted option (choice kinds).
    pub cursor: usize,
    /// Selected option indices: 0..=1 for single/confirm, any for multi.
    pub chosen: Vec<usize>,
    /// Free-form / text / confirm-token buffer.
    pub text: String,
    /// Whether keystrokes currently flow into `text`.
    pub editing: bool,
}

/// Live state for one in-flight `ask_user` call.
#[derive(Clone, Debug)]
pub struct AskState {
    /// The tool call this answers (the broker key).
    pub tool_call_id: String,
    /// The validated, post-resolution questions (never contains `File`).
    pub args: ResolvedAskArgs,
    /// The raw tool args JSON, forwarded verbatim to the Lattis GUI over the
    /// OSC side-channel so the native card renders the same questions.
    pub source: Value,
    /// Whether the ask is fully populated and safe to mirror to the GUI. A
    /// `file` picker starts `false` (its options are resolved asynchronously)
    /// and flips `true` once the resolved args are swapped in.
    pub ready: bool,
    /// Focused question index.
    pub q: usize,
    /// Interaction state, one per question.
    pub items: Vec<AskItem>,
    /// Keystroke buffer for external ask answers on platforms without bracketed paste.
    pub capture: Option<String>,
}

impl AskState {
    /// Build initial state, pre-selecting each question's recommended (else
    /// first) option. `source` is the raw tool args, kept for the GUI
    /// side-channel. Not `ready` until any `file` questions resolve.
    pub fn from_args(tool_call_id: String, args: AskArgs, source: Value) -> Self {
        let ready = !args.has_file_questions();
        let resolved = args.into_resolved();
        let items = resolved.questions.iter().map(AskItem::init).collect();
        Self {
            tool_call_id,
            args: resolved,
            source,
            ready,
            q: 0,
            items,
            capture: None,
        }
    }

    /// Build state from resolved args (a `file` picker's options filled in):
    /// immediately `ready` for the GUI.
    pub fn from_resolved(tool_call_id: String, args: ResolvedAskArgs, source: Value) -> Self {
        let items = args.questions.iter().map(AskItem::init).collect();
        Self {
            tool_call_id,
            args,
            source,
            ready: true,
            q: 0,
            items,
            capture: None,
        }
    }

    fn cur_question(&self) -> &ResolvedAskQuestion {
        &self.args.questions[self.q]
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> AskKey {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let is_text = matches!(self.cur_question().kind, ResolvedAskKind::Text);
        let is_multi = matches!(self.cur_question().kind, ResolvedAskKind::Multi { .. });

        // Text-entry sub-mode: Text questions are always editing; choice
        // questions enter it via `e`.
        if self.items[self.q].editing {
            match key.code {
                KeyCode::Char('c') if ctrl => return AskKey::Dismiss,
                KeyCode::Char(c) if !ctrl => {
                    self.items[self.q].text.push(c);
                    return AskKey::Handled;
                }
                KeyCode::Backspace => {
                    self.items[self.q].text.pop();
                    return AskKey::Handled;
                }
                KeyCode::Esc => {
                    if is_text {
                        return AskKey::Dismiss;
                    }
                    // Leave free-form editing on a choice question.
                    self.items[self.q].editing = false;
                    return AskKey::Handled;
                }
                KeyCode::Enter => return self.advance_or_submit(),
                _ => return AskKey::Handled,
            }
        }

        match key.code {
            KeyCode::Esc => AskKey::Dismiss,
            KeyCode::Char('c') if ctrl => AskKey::Dismiss,
            // Arrows move the highlight and, for a single-choice question, select
            // it live — the highlighted option *is* the answer, no extra keypress.
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_and_select(-1);
                AskKey::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_and_select(1);
                AskKey::Handled
            }
            // Tab confirms/advances (and is how a multi-select submits, since its
            // Enter toggles). Shift-Tab steps back through a batch.
            KeyCode::Tab => self.advance_or_submit(),
            KeyCode::BackTab => {
                self.goto_question(self.q as isize - 1);
                AskKey::Handled
            }
            KeyCode::Char('e') if self.cur_question().can_edit_text() => {
                self.items[self.q].editing = true;
                AskKey::Handled
            }
            KeyCode::Enter => {
                if is_multi {
                    // A checklist toggles the highlighted item on Enter; Tab submits.
                    self.toggle_cursor();
                    AskKey::Handled
                } else {
                    // Single/confirm/text: the choice is already made, so Enter advances or submits.
                    self.advance_or_submit()
                }
            }
            _ => AskKey::Handled,
        }
    }

    /// Move the option cursor by `delta`; for single-choice questions the moved-to
    /// option becomes the live selection.
    fn move_and_select(&mut self, delta: isize) {
        self.move_cursor(delta);
        if matches!(
            self.cur_question().kind,
            ResolvedAskKind::Single { .. } | ResolvedAskKind::Confirm { .. }
        ) {
            self.select_cursor();
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        let n = self.cur_question().options().len();
        if n == 0 {
            return;
        }
        let item = &mut self.items[self.q];
        item.cursor = (item.cursor as isize + delta).rem_euclid(n as isize) as usize;
    }

    fn select_cursor(&mut self) {
        let cur = self.items[self.q].cursor;
        let item = &mut self.items[self.q];
        item.editing = false;
        item.text.clear();
        item.chosen = vec![cur];
    }

    fn toggle_cursor(&mut self) {
        let cur = self.items[self.q].cursor;
        let item = &mut self.items[self.q];
        if let Some(pos) = item.chosen.iter().position(|&x| x == cur) {
            item.chosen.remove(pos);
        } else {
            item.chosen.push(cur);
        }
    }

    fn goto_question(&mut self, idx: isize) {
        let n = self.args.questions.len() as isize;
        if n == 0 {
            return;
        }
        self.q = idx.rem_euclid(n) as usize;
    }

    /// Advance to the next question, or submit when the batch is complete on the
    /// last one (jumping to the first unanswered question otherwise).
    fn advance_or_submit(&mut self) -> AskKey {
        if self.q + 1 < self.args.questions.len() {
            self.q += 1;
            return AskKey::Handled;
        }
        if self.is_complete() {
            AskKey::Submit
        } else {
            if let Some(idx) = self.first_incomplete() {
                self.q = idx;
            }
            AskKey::Handled
        }
    }

    fn first_incomplete(&self) -> Option<usize> {
        (0..self.args.questions.len()).find(|&i| !self.question_answered(i))
    }

    /// Whether question `i` currently has a valid answer.
    pub fn question_answered(&self, i: usize) -> bool {
        let q = &self.args.questions[i];
        let item = &self.items[i];
        let has_text = !item.text.trim().is_empty();
        match &q.kind {
            ResolvedAskKind::Text => q.optional || has_text,
            ResolvedAskKind::Multi { .. } => q.optional || !item.chosen.is_empty() || has_text,
            ResolvedAskKind::Single { .. } | ResolvedAskKind::Confirm { .. } => {
                if item.chosen.is_empty() && !has_text {
                    return q.optional;
                }
                self.token_ok(i)
            }
        }
    }

    /// A confirm token (when set) is required only for the unsafe path — a
    /// selected option that is *not* marked recommended.
    pub fn token_ok(&self, i: usize) -> bool {
        let q = &self.args.questions[i];
        let item = &self.items[i];
        let Some(token) = q.confirm_token() else {
            return true;
        };
        let options = q.options();
        let needs = item
            .chosen
            .first()
            .map(|&idx| !options[idx].recommended)
            .unwrap_or(false);
        !needs || item.text.trim() == token
    }

    /// Whether every question has a valid answer (submit is allowed).
    pub fn is_complete(&self) -> bool {
        (0..self.args.questions.len()).all(|i| self.question_answered(i))
    }

    /// Build the structured outcome from the current selections.
    pub fn outcome(&self) -> AskOutcome {
        let answers = self
            .args
            .questions
            .iter()
            .enumerate()
            .map(|(i, q)| self.answer_for(i, q))
            .collect();
        AskOutcome::Answered(answers)
    }

    fn answer_for(&self, i: usize, q: &ResolvedAskQuestion) -> AskAnswer {
        let item = &self.items[i];
        let text = item.text.trim();
        match &q.kind {
            ResolvedAskKind::Text => {
                if text.is_empty() {
                    AskAnswer {
                        id: q.id.clone(),
                        value: Value::Null,
                        label: None,
                        freeform: None,
                    }
                } else {
                    AskAnswer {
                        id: q.id.clone(),
                        value: Value::String(text.to_string()),
                        label: None,
                        freeform: Some(text.to_string()),
                    }
                }
            }
            ResolvedAskKind::Single { options, .. } | ResolvedAskKind::Confirm { options, .. } => {
                if item.chosen.is_empty() && !text.is_empty() {
                    AskAnswer {
                        id: q.id.clone(),
                        value: Value::String(text.to_string()),
                        label: Some(text.to_string()),
                        freeform: Some(text.to_string()),
                    }
                } else if let Some(&idx) = item.chosen.first() {
                    let opt = &options[idx];
                    // A confirm token isn't free-form the model should read back.
                    let freeform =
                        (!text.is_empty() && q.confirm_token().is_none()).then(|| text.to_string());
                    AskAnswer {
                        id: q.id.clone(),
                        value: Value::String(opt.value.clone()),
                        label: Some(opt.label.clone()),
                        freeform,
                    }
                } else {
                    AskAnswer {
                        id: q.id.clone(),
                        value: Value::Null,
                        label: None,
                        freeform: None,
                    }
                }
            }
            ResolvedAskKind::Multi { options, .. } => {
                let values: Vec<Value> = item
                    .chosen
                    .iter()
                    .map(|&idx| Value::String(options[idx].value.clone()))
                    .collect();
                let label = if item.chosen.is_empty() {
                    None
                } else {
                    Some(
                        item.chosen
                            .iter()
                            .map(|&idx| options[idx].label.clone())
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                };
                AskAnswer {
                    id: q.id.clone(),
                    value: Value::Array(values),
                    label,
                    freeform: None,
                }
            }
        }
    }

    /// A one-line summary of the chosen answers.
    #[allow(dead_code)]
    pub fn answer_summary(&self) -> String {
        let AskOutcome::Answered(answers) = self.outcome() else {
            return String::new();
        };
        answers
            .iter()
            .map(|a| {
                let name = self
                    .args
                    .questions
                    .iter()
                    .find(|q| q.id == a.id)
                    .map(|q| q.header.as_deref().unwrap_or(q.prompt.as_str()))
                    .unwrap_or(&a.id);
                let val = a
                    .freeform
                    .clone()
                    .or_else(|| a.label.clone())
                    .unwrap_or_else(|| "(skipped)".to_string());
                format!("{name}: {val}")
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

impl AskItem {
    fn init(q: &ResolvedAskQuestion) -> Self {
        match &q.kind {
            ResolvedAskKind::Text => Self {
                cursor: 0,
                chosen: Vec::new(),
                text: String::new(),
                editing: true,
            },
            ResolvedAskKind::Single { options, .. } | ResolvedAskKind::Confirm { options, .. } => {
                let idx = options
                    .iter()
                    .position(|o| o.recommended)
                    .or(if options.is_empty() { None } else { Some(0) });
                Self {
                    cursor: idx.unwrap_or(0),
                    chosen: idx.into_iter().collect(),
                    text: String::new(),
                    editing: false,
                }
            }
            ResolvedAskKind::Multi { options, .. } => {
                let chosen = options
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| o.recommended)
                    .map(|(i, _)| i)
                    .collect();
                Self {
                    cursor: 0,
                    chosen,
                    text: String::new(),
                    editing: false,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// A U+009C in the args is escaped, so it cannot end the OSC early. The
    /// JSON still decodes to the same text.
    #[test]
    fn c1_st_in_args_is_escaped() {
        let bytes = super::osc_ask_bytes("t1", &serde_json::json!({ "q": "a\u{9c}b" }));
        let inner = &bytes[super::OSC_ASK_PREFIX.len()..bytes.len() - super::OSC_ST.len()];
        assert!(!inner.windows(2).any(|w| w == [0xc2, 0x9c]));
        let v: serde_json::Value = serde_json::from_slice(inner).unwrap();
        assert_eq!(v["args"]["q"], "a\u{9c}b");
    }

    use super::*;
    use sawyer_tools::ask_user::parse_questions;

    fn state(args: Value) -> AskState {
        AskState::from_args("c1".to_string(), parse_questions(&args).unwrap(), args)
    }
    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }
    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn single() -> Value {
        serde_json::json!({ "questions": [{
            "id": "scope", "kind": "single", "prompt": "rows?", "allow_freeform": true,
            "options": [
                { "value": "visible", "label": "Filtered", "recommended": true },
                { "value": "all", "label": "Every row" }
            ]
        }]})
    }

    #[test]
    fn preselects_recommended() {
        let s = state(single());
        assert_eq!(s.items[0].chosen, vec![0]);
        assert!(s.is_complete());
        let AskOutcome::Answered(a) = s.outcome() else {
            panic!()
        };
        assert_eq!(a[0].value, serde_json::json!("visible"));
    }

    #[test]
    fn arrow_then_enter_selects_and_submits() {
        let mut s = state(single());
        assert_eq!(s.handle_key(key(KeyCode::Down)), AskKey::Handled);
        assert_eq!(s.handle_key(key(KeyCode::Enter)), AskKey::Submit);
        let AskOutcome::Answered(a) = s.outcome() else {
            panic!()
        };
        assert_eq!(a[0].value, serde_json::json!("all"));
    }

    #[test]
    fn arrows_live_select_and_space_is_a_noop() {
        let mut s = state(single());
        // Down selects "all" live — no space, no enter needed to select.
        s.handle_key(key(KeyCode::Down));
        let AskOutcome::Answered(a) = s.outcome() else {
            panic!()
        };
        assert_eq!(a[0].value, serde_json::json!("all"));
        // Space no longer does anything.
        let before = s.outcome();
        assert_eq!(s.handle_key(key(KeyCode::Char(' '))), AskKey::Handled);
        assert_eq!(s.outcome(), before);
    }

    #[test]
    fn esc_dismisses() {
        let mut s = state(single());
        assert_eq!(s.handle_key(key(KeyCode::Esc)), AskKey::Dismiss);
        assert_eq!(s.handle_key(ctrl('c')), AskKey::Dismiss);
    }

    #[test]
    fn freeform_overrides_options() {
        let mut s = state(single());
        assert_eq!(s.handle_key(key(KeyCode::Char('e'))), AskKey::Handled);
        for c in "top 2k".chars() {
            s.handle_key(key(KeyCode::Char(c)));
        }
        assert_eq!(s.handle_key(key(KeyCode::Enter)), AskKey::Submit);
        let AskOutcome::Answered(a) = s.outcome() else {
            panic!()
        };
        assert_eq!(a[0].freeform.as_deref(), Some("top 2k"));
    }

    #[test]
    fn multi_toggles_and_requires_one_when_not_optional() {
        let mut s = state(serde_json::json!({ "questions": [{
            "id": "cols", "kind": "multi", "prompt": "cols?",
            "options": [
                { "value": "id", "label": "ID" },
                { "value": "name", "label": "Name" }
            ]
        }]}));
        assert!(!s.is_complete(), "nothing chosen yet");
        s.handle_key(key(KeyCode::Enter)); // toggle ID (Enter toggles in a checklist)
        s.handle_key(key(KeyCode::Down));
        s.handle_key(key(KeyCode::Enter)); // toggle Name
        assert!(s.is_complete());
        let AskOutcome::Answered(a) = s.outcome() else {
            panic!()
        };
        assert_eq!(a[0].value, serde_json::json!(["id", "name"]));
    }

    #[test]
    fn confirm_token_gates_the_unsafe_option() {
        let mut s = state(serde_json::json!({ "questions": [{
            "id": "fp", "kind": "confirm", "prompt": "force-push?",
            "danger": true, "confirm_token": "force-push",
            "options": [
                { "value": "no", "label": "No", "recommended": true },
                { "value": "yes", "label": "Yes, force-push" }
            ]
        }]}));
        // Recommended "No" is preselected → complete, no token needed.
        assert!(s.is_complete());
        // Arrow to the unsafe option — it selects live — now incomplete until
        // the token is typed.
        s.handle_key(key(KeyCode::Down));
        assert!(!s.is_complete(), "token required for the unsafe path");
        s.handle_key(key(KeyCode::Char('e')));
        for c in "force-push".chars() {
            s.handle_key(key(KeyCode::Char(c)));
        }
        assert!(s.is_complete(), "token satisfied");
    }

    #[test]
    fn batch_advances_then_submits() {
        let mut s = state(serde_json::json!({ "questions": [
            { "id": "fmt", "kind": "single", "prompt": "format?",
              "options": [{ "value": "csv", "label": "CSV", "recommended": true }] },
            { "id": "name", "kind": "text", "prompt": "filename?", "optional": true }
        ]}));
        assert_eq!(s.q, 0);
        assert_eq!(s.handle_key(key(KeyCode::Enter)), AskKey::Handled);
        assert_eq!(s.q, 1, "advanced to the second question");
        assert_eq!(s.handle_key(key(KeyCode::Enter)), AskKey::Submit);
    }

    #[test]
    fn text_question_records_typed_value() {
        let mut s = state(serde_json::json!({ "questions": [
            { "id": "name", "kind": "text", "prompt": "button label?" }
        ]}));
        assert!(!s.is_complete());
        for c in "Export".chars() {
            s.handle_key(key(KeyCode::Char(c)));
        }
        assert!(s.is_complete());
        assert_eq!(s.handle_key(key(KeyCode::Enter)), AskKey::Submit);
        let AskOutcome::Answered(a) = s.outcome() else {
            panic!()
        };
        assert_eq!(a[0].value, serde_json::json!("Export"));
    }

    #[test]
    fn osc_round_trips_prefixes_and_terminator() {
        let bytes = osc_ask_bytes("c1", &serde_json::json!({ "questions": [] }));
        assert!(bytes.starts_with(OSC_ASK_PREFIX));
        assert!(bytes.ends_with(OSC_ST));
        let done = osc_done_bytes("c1");
        assert!(done.starts_with(OSC_DONE_PREFIX));
        assert!(done.ends_with(OSC_ST));
        // No raw ESC inside the JSON payload region (safe between marker and ST).
        let inner = &bytes[OSC_ASK_PREFIX.len()..bytes.len() - OSC_ST.len()];
        assert!(!inner.contains(&0x1b));
    }

    #[test]
    fn parse_answer_paste_reads_answers_and_dismissal() {
        let text = format!(
            "{ANSWER_SENTINEL}{}",
            r#"{"tool_call_id":"c9","answers":[{"id":"scope","value":"all","label":"Every row"}]}"#
        );
        let (id, outcome) = parse_answer_paste(&text).expect("parses");
        assert_eq!(id, "c9");
        let AskOutcome::Answered(a) = outcome else {
            panic!()
        };
        assert_eq!(a[0].value, serde_json::json!("all"));

        let dis = format!(
            "{ANSWER_SENTINEL}{}",
            r#"{"tool_call_id":"c9","dismissed":true}"#
        );
        assert_eq!(
            parse_answer_paste(&dis).map(|(_, o)| o),
            Some(AskOutcome::Dismissed)
        );

        // An ordinary paste is left alone.
        assert!(parse_answer_paste("just some pasted text").is_none());
    }
}
