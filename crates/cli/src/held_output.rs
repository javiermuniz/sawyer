//! Print and JSON presentation of the choice required by a resumed prompt.
//! The formatter borrows the listing from the owning session checkpoint.
use sawyer_agent::composition::{HeldEntry, HeldMessage, HeldRefusal};
use serde::{Serialize, Serializer};
use std::{
    fmt,
    io::{self, Write},
};

struct RefusalMessage<'a>(&'a HeldRefusal);

impl fmt::Display for RefusalMessage<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            HeldRefusal::CannotSend => f.write_str("this session has held inputs that this mode cannot send. Use --drop-held to remove them."),
            HeldRefusal::CannotDrop { all_prompts } => {
                f.write_str("held inputs cannot be dropped while a tool result is unknown.")?;
                if *all_prompts {
                    f.write_str(" Use --send-held to continue with the held prompts.")?;
                }
                Ok(())
            }
            HeldRefusal::List(list) => {
                f.write_str("this session has held inputs. Use --send-held to send them before the new prompt, or --drop-held to remove them.")?;
                write!(f, "\n{}", HeldRows(list))?;
                Ok(())
            }
        }
    }
}

pub(crate) struct HeldRows<'a>(pub &'a sawyer_agent::composition::HeldListing);

impl fmt::Display for HeldRows<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, item) in self.0.entries().enumerate() {
            if index != 0 {
                writeln!(f)?;
            }
            write!(f, "[{}] ", index + 1)?;
            match item {
                HeldEntry::Prompt(msg) => message(f, "prompt", msg)?,
                HeldEntry::FollowUp(msg) => message(f, "follow-up", msg)?,
                HeldEntry::Mail(msg) => message(f, "mail", msg)?,
                HeldEntry::Retry(settings) => write!(f, "retry\n{settings}")?,
            }
        }
        Ok(())
    }
}

fn message(f: &mut fmt::Formatter<'_>, label: &str, msg: HeldMessage<'_>) -> fmt::Result {
    f.write_str(label)?;
    for text in msg.text_blocks() {
        write!(f, "\n{text}")?;
    }
    let count = msg.image_types().count();
    if count != 0 {
        let label = if count == 1 { "image" } else { "images" };
        write!(f, "\n[{count} {label}: ")?;
        for (index, mime) in msg.image_types().enumerate() {
            if index != 0 {
                f.write_str(", ")?;
            }
            f.write_str(mime)?;
        }
        f.write_str("]")?;
    }
    for kind in msg.unsupported_kinds() {
        write!(f, "\n[unsupported content: {kind}]")?;
    }
    Ok(())
}

impl Serialize for RefusalMessage<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// The same wire event as AgentEvent::RunError, with borrowed display data.
#[derive(Serialize)]
#[serde(tag = "type", rename = "run_error")]
struct RunError<E> {
    error: E,
}

/// Render controls visibly so that a terminal can display a held input in full.
/// Backslashes in the original text pass through, so a literal escape spelling
/// can look like a displayed control. JSON carries the original string.
pub(crate) struct TerminalText<T>(pub T);

impl<T: fmt::Display> fmt::Display for TerminalText<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct Escaped<'a, 'b>(&'a mut fmt::Formatter<'b>);

        impl fmt::Write for Escaped<'_, '_> {
            fn write_str(&mut self, text: &str) -> fmt::Result {
                let mut start = 0;
                for (pos, ch) in text.char_indices() {
                    if ch.is_control() && !matches!(ch, '\n' | '\t') {
                        self.0.write_str(&text[start..pos])?;
                        write!(self.0, "\\u{{{:x}}}", u32::from(ch))?;
                        start = pos + ch.len_utf8();
                    }
                }
                self.0.write_str(&text[start..])
            }
        }
        fmt::write(&mut Escaped(f), format_args!("{}", self.0))
    }
}

pub(super) fn write_print(out: &mut impl Write, refusal: &HeldRefusal) -> io::Result<()> {
    writeln!(out, "sawyer: {}", TerminalText(RefusalMessage(refusal)))
}

pub(super) fn write_json(out: &mut impl Write, refusal: &HeldRefusal) -> io::Result<()> {
    write_error(out, RefusalMessage(refusal))
}

pub(super) fn write_error(out: &mut impl Write, message: impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *out, &RunError { error: message })?;
    out.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use sawyer_agent::{
        composition::{Composition, HeldAction},
        AgentEvent,
    };
    use std::sync::Arc;

    fn held_session() -> Composition {
        // A saved checkpoint captured from a real run, Retract and admissions.
        let cp = serde_json::from_str(include_str!("../tests/fixtures/held_inputs.json")).unwrap();
        let (session, _) = block_on(Composition::ephemeral(
            cp,
            Default::default(),
            Arc::from("local"),
        ))
        .unwrap();
        session
    }

    fn listing() -> HeldRefusal {
        held_session()
            .preflight_held(HeldAction::Refuse)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn held_retry_and_mail_refuse_send_and_drop_together_without_starting() {
        let session = held_session();
        assert!(matches!(
            session.preflight_held(HeldAction::Send).unwrap(),
            Some(HeldRefusal::CannotSend)
        ));
        assert_eq!(session.held_listing().unwrap().count(), 4);
        session.drop_held().unwrap();
        assert_eq!(session.held_listing().unwrap().count(), 0);
        assert!(!session.pending_run_eligible().unwrap());
    }

    fn check(refusal: HeldRefusal, expected: &str) {
        let mut print = Vec::new();
        write_print(&mut print, &refusal).unwrap();
        assert_eq!(
            String::from_utf8(print).unwrap(),
            format!("sawyer: {expected}\n")
        );
        let mut actual = Vec::new();
        write_json(&mut actual, &refusal).unwrap();
        let mut expected_json = serde_json::to_vec(&AgentEvent::RunError {
            error: expected.to_owned(),
        })
        .unwrap();
        expected_json.push(b'\n');
        assert_eq!(actual, expected_json);
    }

    #[test]
    fn prints_each_captured_body_in_order_and_matches_the_existing_json_event() {
        check(listing(), concat!(
            "this session has held inputs. Use --send-held to send them before the new prompt, or --drop-held to remove them.",
            "\n[1] retry\n{\"max\":3,\"model\":\"α\"}",
            "\n[2] prompt\nline one\nline two\nquote \" and \\ 🦀\n[2 images: image/png, image/jpeg]",
            "\n[3] follow-up\nfollow\n[4] mail\nmail-body"));
    }

    #[test]
    fn terminal_controls_are_visible_and_json_preserves_the_held_text() {
        let mut value: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/held_inputs.json")).unwrap();
        let controls = value["controls"].as_array_mut().unwrap();
        let message = &mut controls.iter_mut().find(|c| c["id"] == "steer").unwrap()["kind"]
            ["Steer"]["content"];
        let text = "first\u{1b}[2J\r\u{0}\u{7f}\u{9b}\n\tα";
        message[0]["Text"] = text.into();
        message[1]["Image"]["mime"] = "image/test\u{7}".into();
        let (session, _) = block_on(Composition::ephemeral(
            serde_json::from_value(value).unwrap(),
            Default::default(),
            Arc::from("local"),
        ))
        .unwrap();
        let refusal = session.preflight_held(HeldAction::Refuse).unwrap().unwrap();
        let mut print = Vec::new();
        write_print(&mut print, &refusal).unwrap();
        let print = String::from_utf8(print).unwrap();
        assert!(print.contains("first\\u{1b}[2J\\u{d}\\u{0}\\u{7f}\\u{9b}\n\tα"));
        assert!(print.contains("image/test\\u{7}"));
        assert!(print
            .chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\t')));
        let mut json = Vec::new();
        write_json(&mut json, &refusal).unwrap();
        let event: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert!(event["error"].as_str().unwrap().contains(text));
    }

    #[test]
    fn foreign_input_lists_each_unsupported_kind_in_stored_order() {
        let mut value: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/held_inputs.json")).unwrap();
        let steer = value["controls"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|c| c["id"] == "steer")
            .unwrap();
        steer["kind"]["Steer"]["content"].as_array_mut().unwrap().extend([
            serde_json::json!({"ToolResult":{"call":"probe","value":"private result","error":false}}),
            serde_json::json!({"Extension":{"namespace":"runtime.thinking.v1","value":{"thinking":"private content"}}}),
            serde_json::json!({"ToolCall":{"id":"probe","name":"tool","arguments":{"Complete":{"arg":"private argument"}},"metadata":{"thought_signature":null}}}),
        ]);
        let (session, _) = block_on(Composition::ephemeral(
            serde_json::from_value(value).unwrap(),
            Default::default(),
            Arc::from("local"),
        ))
        .unwrap();
        let refusal = session.preflight_held(HeldAction::Refuse).unwrap().unwrap();
        check(refusal, concat!(
            "this session has held inputs. Use --send-held to send them before the new prompt, or --drop-held to remove them.",
            "\n[1] retry\n{\"max\":3,\"model\":\"α\"}",
            "\n[2] prompt\nline one\nline two\nquote \" and \\ 🦀\n[2 images: image/png, image/jpeg]",
            "\n[unsupported content: tool result]\n[unsupported content: extension]\n[unsupported content: tool call]",
            "\n[3] follow-up\nfollow\n[4] mail\nmail-body"));
    }

    #[test]
    fn action_refusals_name_only_available_choices() {
        check(HeldRefusal::CannotSend, "this session has held inputs that this mode cannot send. Use --drop-held to remove them.");
        check(HeldRefusal::CannotDrop { all_prompts: true }, "held inputs cannot be dropped while a tool result is unknown. Use --send-held to continue with the held prompts.");
        check(
            HeldRefusal::CannotDrop { all_prompts: false },
            "held inputs cannot be dropped while a tool result is unknown.",
        );
    }
}
