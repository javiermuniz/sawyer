//! The durable transcript used when a caller opens or switches an idle session.
use super::*;
use sawyer_runtime::records::Record;

/// One committed version. Reading individual messages never acquires the
/// session gate and does not keep a second decoded transcript in memory.
#[derive(Clone)]
pub struct SessionHistory(pub(crate) Arc<Checkpoint>);

impl SessionHistory {
    fn parts(&self) -> [&[Record<Message>]; 3] {
        let context = self.0.context.as_ref();
        let pinned = context.map_or(&[][..], |ctx| ctx.pinned.records());
        let summary = context.map_or(&[][..], |ctx| ctx.durable.summary.records());
        let cut = context.map_or(0, |ctx| ctx.durable.cut);
        [pinned, summary, &self.0.messages.records()[cut..]]
    }

    /// Full report bodies in admission order, borrowed from this image.
    pub fn pending_child_reports(&self) -> impl Iterator<Item = &str> {
        let reports = sawyer_runtime_session::child_record::pending_reports(&self.0);
        self.0.controls.iter().filter_map(move |control| {
            let is_legacy_child = reports.contains(&control.id);
            let is_pending_job = !control.closed
                && !control.applied
                && sawyer_runtime::protocol::is_job_observation(control);
            if !is_legacy_child && !is_pending_job {
                return None;
            }
            let ControlKind::Observation(message) = &control.kind else {
                return None;
            };
            match message.content.as_slice() {
                [Content::Text(text)] => Some(text.as_str()),
                _ => None,
            }
        })
    }

    /// Number of visible messages, without decoding their bodies.
    pub fn message_count(&self) -> usize {
        self.parts().iter().map(|part| part.len()).sum()
    }

    /// The records of the transcript: pinned history, the most recent
    /// committed summary, then the retained messages.
    fn records(&self) -> impl DoubleEndedIterator<Item = &Record<Message>> + '_ {
        self.parts().into_iter().flatten()
    }

    /// Pinned history, the most recent committed summary, then the retained
    /// messages. A request-only context trim does not change the transcript.
    /// This reads no list of nested calls, so a damaged list in a result
    /// message is no error here.
    pub fn messages(
        &self,
    ) -> impl DoubleEndedIterator<Item = Result<sawyer_ai::Message, String>> + '_ {
        self.records()
            .map(|record| crate::runtime_adapter::decode(record))
    }

    /// The messages of [`SessionHistory::messages`]. Each tool result has
    /// the nested calls of its call, in their order, with their last states.
    /// A call that made no nested call has an empty list. A list that does
    /// not parse is an error.
    pub fn messages_with_nested(
        &self,
    ) -> impl DoubleEndedIterator<Item = Result<(sawyer_ai::Message, Vec<NestedToolCall>), String>> + '_
    {
        self.records().map(|record| {
            let message = crate::runtime_adapter::decode(record)?;
            let nested = match &message {
                sawyer_ai::Message::ToolResult(result) => {
                    NestedToolCall::stored(&result.tool_call_id, record)?
                }
                _ => Vec::new(),
            };
            Ok((message, nested))
        })
    }
}

impl Composition {
    /// Seal the active branch, including accepted user inputs, before clearing
    /// the transcript. The same session keeps its lease and its pending mail.
    pub fn clear_history(&self) -> Result<(), Error> {
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        let prepare = |cp: &Checkpoint| {
            sawyer_runtime_session::runtime_profile::prepare_edit(
                cp,
                HistoryEdit::Clear(HistoryDisposition::Preserve),
                serde_json::Value::Null,
                crate::provenance::SESSION_COMPOSITION,
            )
        };
        let runtime = &self.0.runtime;
        let result = match &self.0.repository {
            Some(repository) => repository.edit_prepared(runtime, prepare),
            None => runtime.transaction(|cp| cp.edit(prepare(cp)?, Durability::Volatile)),
        };
        if let Err(error) = result {
            if runtime.fenced() {
                gate.phase = GatePhase::Fenced;
            }
            return Err(error.into());
        }
        // Only observations stay pending across a preserve-clear. Inputs
        // admitted since open never enter the captured set here.
        gate.held
            .retain(|_, kind| *kind == ControlClass::Observation);
        Ok(())
    }

    /// Answer the last input again. The active branch stays as a kept branch,
    /// the answers after the last input are dropped, and a run starts from a
    /// retry. `settings` describe the retry for display only. The run uses
    /// `configuration`, like a prompt.
    ///
    /// Refused while an input waits, so the retry is the only input of the
    /// run. If the run cannot start after the edit commits, the retry stays
    /// pending, as an accepted prompt does.
    pub fn regenerate(
        &self,
        settings: serde_json::Value,
        configuration: Configuration,
    ) -> Result<PendingStart, Error> {
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        if !gate.held.is_empty() {
            return Err(Error::Held);
        }
        let prepare = |cp: &Checkpoint| {
            sawyer_runtime_session::runtime_profile::prepare_edit(
                cp,
                HistoryEdit::Retract,
                settings.clone(),
                crate::provenance::SESSION_COMPOSITION,
            )
        };
        let runtime = &self.0.runtime;
        let result = match &self.0.repository {
            Some(repository) => repository.edit_prepared(runtime, prepare),
            None => runtime.transaction(|cp| cp.edit(prepare(cp)?, Durability::Volatile)),
        };
        match result {
            Ok(edited) if edited.retry.is_some() => {}
            Ok(_) => {
                return Err(sawyer_runtime::protocol::Error::Operation(
                    "nothing to answer again".into(),
                )
                .into())
            }
            Err(error) => {
                if runtime.fenced() {
                    gate.phase = GatePhase::Fenced;
                }
                return Err(error.into());
            }
        }
        let cp = runtime.snapshot_shared()?;
        self.claim_pending(&mut gate, cp, configuration, Default::default())
    }

    /// Observe the active and kept branches from one committed version.
    pub fn session_tree(&self) -> Result<Vec<sawyer_runtime_session::tree_view::Section>, Error> {
        let image = self.0.runtime.snapshot_shared()?;
        sawyer_runtime_session::tree_view::snapshot(&image)
            .map_err(sawyer_runtime::protocol::Error::from)
            .map_err(Error::from)
    }

    /// Capture one committed version even while the owner is running. Consumers
    /// such as inheriting children never see open stream fragments or queued inputs.
    pub fn committed_history(&self) -> Result<SessionHistory, Error> {
        Ok(SessionHistory(self.0.runtime.snapshot_shared()?))
    }

    /// Capture the transcript outside a run. During a run, RPC queries follow
    /// the message-end events already delivered to that caller.
    pub fn idle_history(&self) -> Result<SessionHistory, Error> {
        let gate = self.0.gate()?;
        require_ready(&gate)?;
        self.committed_history()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::fixture::user;
    use sawyer_runtime::{checkpoint::Effect, context::ContextAnswer};

    #[test]
    fn history_uses_the_durable_cut_and_excludes_request_only_trimming() {
        let answer = sawyer_runtime_host::codec::encode(
            Id("answer".into()),
            &sawyer_ai::Message::Assistant(Default::default()),
        )
        .unwrap();
        let mut cp = Checkpoint::new(
            Id("history".into()),
            "scope".into(),
            vec![(*user("old")).clone(), answer, (*user("keep")).clone()],
            Limits::default(),
        );
        cp.configure_context(vec![(*user("pinned")).clone()], 1)
            .unwrap();
        let token = cp.claim_owner().unwrap();
        let Effect::PrepareContext(request) = cp.advance(&token).unwrap() else {
            panic!("preparation")
        };
        let mut trimmed = cp.clone();
        assert!(trimmed
            .context_result(&request, ContextAnswer::RequestOnly { cut: 1 })
            .unwrap());
        assert!(cp
            .context_result(
                &request,
                ContextAnswer::Compacted {
                    start: 0,
                    cut: 1,
                    summary: vec![(*user("summary")).clone()]
                }
            )
            .unwrap());
        for (image, expected) in [
            (trimmed, ["pinned", "old", "answer", "keep"]),
            (cp, ["pinned", "summary", "answer", "keep"]),
        ] {
            let history = SessionHistory(Arc::new(image));
            assert_eq!(history.message_count(), expected.len());
            let messages = history
                .messages()
                .map(|m| match m.unwrap() {
                    sawyer_ai::Message::User(sawyer_ai::UserMessage {
                        content: sawyer_ai::UserContent::Text(text),
                        ..
                    }) => text,
                    sawyer_ai::Message::Assistant(_) => "answer".to_owned(),
                    _ => panic!("unexpected history role"),
                })
                .collect::<Vec<_>>();
            assert_eq!(messages, expected);
        }
    }
}
