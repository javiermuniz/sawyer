//! Manual RPC compaction runs the summary request outside the admission gate.
//! The result belongs to exactly the checkpoint used to construct its input.
use super::*;
use crate::compaction::{self, CompactionResult, CompactionSettings};
use futures::future::{select, Either};
use sawyer_ai::{AbortSignal, Model};
use sawyer_runtime::context::{ContextView, ViewKind};
use sawyer_runtime_host::compaction::{
    compaction_summary_text, compute_file_lists, estimate_context_tokens,
    extract_file_ops_from_summary, find_message_cut_before, format_file_operations,
    user_text_message, FileOperations,
};

impl Composition {
    pub async fn compact_idle(
        &self,
        model: &Model,
        settings: &CompactionSettings,
        instructions: Option<&str>,
    ) -> Result<Option<CompactionResult>, Error> {
        self.compact_idle_with_signal(model, settings, instructions, None)
            .await
    }

    pub async fn compact_idle_with_signal(
        &self,
        model: &Model,
        settings: &CompactionSettings,
        instructions: Option<&str>,
        signal: Option<AbortSignal>,
    ) -> Result<Option<CompactionResult>, Error> {
        let image = {
            let gate = self.0.gate()?;
            require_ready(&gate)?;
            self.0.runtime.snapshot_shared()?
        };
        let ctx = image.context.as_ref().ok_or(Error::ContextMissing)?;
        let start = ctx.durable.cut;
        if ctx.frontier <= start
            || (ctx.durable.kind == ViewKind::Compacted
                && ctx.durable.stamp == image.messages.len())
        {
            return Ok(None);
        }
        let decode = |m: &Message| crate::runtime_adapter::decode(m).map_err(Error::Compaction);
        let mut visible = ctx
            .pinned
            .iter()
            .chain(ctx.durable.summary.iter())
            .chain(image.messages.iter().skip(start))
            .map(decode)
            .collect::<Result<Vec<_>, _>>()?;
        let tokens_before = estimate_context_tokens(&visible);
        let prefix_len = ctx.pinned.len() + ctx.durable.summary.len();
        let messages = &visible[prefix_len..];
        let prompts = compaction::prompts();
        let mut first = 0;
        let mut prior_index = (!ctx.durable.summary.is_empty()).then_some(ctx.pinned.len());
        if start == 0
            && prior_index.is_none()
            && messages
                .first()
                .and_then(|m| compaction_summary_text(m, &prompts))
                .is_some()
        {
            match sawyer_runtime_session::runtime_import::imported_summary_leaf(&image)
                .map_err(Error::Compaction)?
            {
                Some(true) => return Ok(None),
                Some(false) => {
                    prior_index = Some(prefix_len);
                    first = 1;
                }
                None => {}
            }
        }
        let offset = find_message_cut_before(
            messages,
            settings.keep_recent_tokens,
            first + 1,
            ctx.frontier - start,
        );
        if offset == 0 || !image.context_cut_allowed(start + offset) {
            return Ok(None);
        }
        let first_kept_entry_id = image.messages[start + offset].id.0.clone();
        visible.truncate(prefix_len + offset);
        let previous = prior_index.and_then(|i| compaction_summary_text(&visible[i], &prompts));
        let replaced = &visible[prefix_len + first..];
        let mut file_ops = FileOperations::default();
        if let Some(summary) = previous {
            extract_file_ops_from_summary(summary, &mut file_ops);
        }
        for message in replaced {
            compaction::extract_file_ops_from_message(message, &mut file_ops);
        }
        let (header, _) = decode_metadata(&image)?;
        let request = compaction::generate_summary(compaction::SummaryRequest {
            messages: replaced,
            model,
            reserve_tokens: settings.reserve_tokens,
            previous_summary: previous,
            custom_instructions: instructions,
            signal: signal.clone(),
            headers: None,
            session: crate::SessionIds {
                session_id: Some(header.id),
                parent_session_id: None,
            },
        });
        // A provider can block on input without checking its signal.
        let aborted = || Error::Compaction("summary request aborted".into());
        let generated = match &signal {
            Some(signal) => match select(signal.wait(), std::pin::pin!(request)).await {
                Either::Left(_) => return Err(aborted()),
                Either::Right((result, _)) => result,
            },
            None => request.await,
        }
        .map_err(|e| Error::Compaction(e.to_string()))?;
        let (read, modified) = compute_file_lists(&file_ops);
        let mut summary = generated.text;
        summary.push_str(&format_file_operations(&read, &modified));
        drop(visible);
        let message = user_text_message(
            format!(
                "{}{summary}{}",
                prompts.summary_prefix, prompts.summary_suffix
            ),
            0,
        );
        let record = sawyer_runtime_host::codec::encode(Id(crate::session::short_uuid()), &message)
            .map_err(|e| Error::Compaction(e.to_string()))?;
        let mut gate = self.0.gate()?;
        require_ready(&gate)?;
        if !Arc::ptr_eq(&image, &self.0.runtime.snapshot_shared()?) {
            return Err(Error::Input("session changed while compacting"));
        }
        if signal.as_ref().is_some_and(AbortSignal::aborted) {
            return Err(aborted());
        }
        let commit = self.0.runtime.transaction(|cp| {
            let view = ContextView {
                cut: start + offset,
                summary: vec![record].into(),
                kind: ViewKind::Compacted,
                stamp: cp.messages.len(),
            };
            let context = cp.context.as_mut().ok_or_else(|| {
                sawyer_runtime::protocol::Error::Operation("context not configured".into())
            })?;
            context.view = view.clone();
            context.durable = view;
            Ok(())
        });
        if self.0.runtime.fenced() {
            gate.phase = GatePhase::Fenced;
        }
        commit?;
        Ok(Some(CompactionResult {
            summary,
            first_kept_entry_id,
            tokens_before,
            omission: generated.omission,
        }))
    }
}

#[cfg(test)]
#[path = "compact_tests.rs"]
mod tests;
