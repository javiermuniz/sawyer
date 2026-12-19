//! Sawyer fixtures for the shared context reducer and its committed event.
use sawyer_runtime::{
    checkpoint::Checkpoint,
    context::{ContextAnswer, ContextRequest},
    protocol::{Event, EventKind, Id},
};
use sawyer_runtime_host::{
    codec::COMPACTION as INFO,
    compaction::StoredCompaction,
    context::committed_compaction,
    projection::{decode, encode},
};

pub(crate) async fn prepare(
    snapshot: &Checkpoint,
    request: &ContextRequest,
    model: &sawyer_ai::Model,
    settings: &crate::CompactionSettings,
) -> Result<ContextAnswer, String> {
    sawyer_runtime_host::context::prepare(
        snapshot,
        request,
        sawyer_runtime_host::context::Inputs {
            settings: Some(settings),
            model,
            reasoning: None,
            headers: None,
            session_id: None,
            parent_session_id: None,
            signal: None,
            prompts: crate::compaction::prompts(),
            extract_file_ops: crate::compaction::extract_file_ops_from_message,
        },
        |context, options| async move {
            sawyer_ai::complete_simple(model, context, options)
                .await
                .map_err(|e| e.to_string())
        },
        crate::native_configuration::now_ms,
    )
    .await
}

#[path = "runtime_compaction_tests.rs"]
mod compaction_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use sawyer_ai::{
        providers::faux::{
            faux_assistant_message, faux_text, register_faux_provider, RegisterFauxProviderOptions,
        },
        Message, StopReason,
    };
    use sawyer_runtime::{
        checkpoint::Effect,
        protocol::{Id, Limits},
        store::{MemoryStore, Runtime},
    };
    fn user(text: &str) -> Message {
        serde_json::from_value(serde_json::json!({"role":"user","timestamp":0,"content":text}))
            .unwrap()
    }

    #[test]
    fn stored_compaction_metadata_contains_no_message_copy() {
        let provider = register_faux_provider(RegisterFauxProviderOptions::default());
        provider.set_responses(vec![faux_assistant_message(
            vec![faux_text("brief summary")],
            StopReason::Stop,
        )
        .into()]);
        let messages = [
            user(&"old history ".repeat(2000)),
            Message::Assistant(faux_assistant_message(
                vec![faux_text("old answer")],
                StopReason::Stop,
            )),
            user(&"x".repeat(1 << 20)),
            Message::Assistant(faux_assistant_message(
                vec![faux_text("recent answer")],
                StopReason::Stop,
            )),
            user("unread"),
        ];
        let canonical: Vec<_> = messages
            .iter()
            .enumerate()
            .map(|(i, m)| encode(Id(i.to_string()), m).unwrap())
            .collect();
        let mut checkpoint = Checkpoint::new(
            Id("metadata-size".into()),
            "scope".into(),
            canonical,
            Limits::default(),
        );
        checkpoint.configure_context(vec![], 1).unwrap();
        let runtime = Runtime::open(checkpoint, Box::new(MemoryStore)).unwrap();
        let owner = runtime.claim().unwrap();
        let Effect::PrepareContext(request) = owner.advance().unwrap() else {
            panic!("prepare")
        };
        let settings = crate::CompactionSettings {
            threshold_percent: 100,
            enabled: true,
            reserve_tokens: 10_000_000,
            keep_recent_tokens: 1,
        };
        let answer = futures::executor::block_on(prepare(
            &runtime.snapshot().unwrap(),
            &request,
            provider.get_model(),
            &settings,
        ))
        .unwrap();
        provider.unregister();
        let ContextAnswer::Compacted { cut, summary, .. } = answer else {
            panic!("compacted")
        };
        assert_eq!(cut, 2);
        let record = &summary[0].metadata[INFO];
        let bytes = serde_json::to_vec(record).unwrap();
        assert!(
            bytes.len() < 1024,
            "compaction metadata copied a message: {} bytes",
            bytes.len()
        );
        for name in [
            "summary",
            "first_kept",
            "messages_summarized",
            "messages_kept",
        ] {
            assert!(
                record.get(name).is_none(),
                "derived field {name} stored twice"
            );
        }
    }

    #[test]
    fn invalid_preparation_bounds_fail_before_any_provider_call() {
        let provider = register_faux_provider(RegisterFauxProviderOptions::default());
        let mut checkpoint = Checkpoint::new(
            Id("bounds".into()),
            "scope".into(),
            vec![
                encode(Id("old".into()), &user("old history")).unwrap(),
                encode(Id("new".into()), &user("unread input")).unwrap(),
            ],
            Limits::default(),
        );
        checkpoint.configure_context(vec![], 1).unwrap();
        let runtime = Runtime::open(checkpoint, Box::new(MemoryStore)).unwrap();
        let owner = runtime.claim().unwrap();
        let Effect::PrepareContext(request) = owner.advance().unwrap() else {
            panic!("prepare")
        };
        let snapshot = runtime.snapshot().unwrap();
        let settings = crate::CompactionSettings::default();
        for (case, start, frontier, length, overflow) in [
            ("start after frontier", 2, 1, 2, false),
            ("frontier after length", 0, 3, 2, false),
            ("shorter stale length", 0, 1, 1, false),
            ("longer stale length", 0, 1, 3, false),
            ("overflow stale length", 0, 1, 1, true),
        ] {
            let mut invalid = request.clone();
            invalid.start = start;
            invalid.frontier = frontier;
            invalid.length = length;
            invalid.overflow = overflow;
            let result = futures::executor::block_on(prepare(
                &snapshot,
                &invalid,
                provider.get_model(),
                &settings,
            ));
            assert_eq!(
                result,
                Err("invalid context preparation bounds".into()),
                "{case}"
            );
            assert_eq!(provider.call_count(), 0, "{case}");
        }
        provider.unregister();
    }

    #[test]
    fn preparation_is_private_until_commit_and_keeps_the_unread_suffix() {
        let provider = register_faux_provider(RegisterFauxProviderOptions::default());
        provider.set_responses(vec![faux_assistant_message(
            vec![faux_text("short summary")],
            StopReason::Stop,
        )
        .into()]);
        let messages = [
            user(&"old history ".repeat(2000)),
            Message::Assistant(faux_assistant_message(
                vec![faux_text("old answer")],
                StopReason::Stop,
            )),
            user("recent"),
            Message::Assistant(faux_assistant_message(
                vec![faux_text("recent answer")],
                StopReason::Stop,
            )),
            user("unread instruction"),
        ];
        let canonical = messages
            .iter()
            .enumerate()
            .map(|(i, m)| encode(Id(i.to_string()), m).unwrap())
            .collect::<Vec<_>>();
        let mut checkpoint = Checkpoint::new(
            Id("lane".into()),
            "scope".into(),
            canonical.clone(),
            Limits::default(),
        );
        checkpoint.configure_context(vec![], 1).unwrap();
        let runtime = Runtime::open(checkpoint, Box::new(MemoryStore)).unwrap();
        let owner = runtime.claim().unwrap();
        let Effect::PrepareContext(request) = owner.advance().unwrap() else {
            panic!("prepare")
        };
        assert_eq!(request.frontier, 3);
        let settings = crate::CompactionSettings {
            threshold_percent: 100,
            enabled: true,
            reserve_tokens: 10_000_000,
            keep_recent_tokens: 1,
        };
        let answer = futures::executor::block_on(prepare(
            &runtime.snapshot().unwrap(),
            &request,
            provider.get_model(),
            &settings,
        ))
        .unwrap();
        let ContextAnswer::Compacted { cut, .. } = &answer else {
            panic!("compacted")
        };
        assert_eq!(*cut, 2);
        assert!(runtime
            .snapshot()
            .unwrap()
            .events
            .iter()
            .all(|e| committed_compaction(
                e,
                &runtime.snapshot().unwrap(),
                &crate::compaction::prompts()
            )
            .unwrap()
            .is_none()));
        runtime
            .transaction(|s| s.context_result(&request, answer))
            .unwrap();
        let snapshot = runtime.snapshot().unwrap();
        let infos = snapshot
            .events
            .iter()
            .filter_map(|e| {
                committed_compaction(
                    e,
                    &runtime.snapshot().unwrap(),
                    &crate::compaction::prompts(),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].first_kept, messages[2]);
        assert_eq!(snapshot.messages, canonical);
        assert!(matches!(owner.advance().unwrap(), Effect::Model { .. }));
        let snapshot = runtime.snapshot().unwrap();
        assert_eq!(&snapshot.model_context()[1..], &canonical[2..]);
        provider.unregister();
    }

    #[test]
    fn protected_frontier_prevents_summary_of_an_unread_prompt() {
        let provider = register_faux_provider(RegisterFauxProviderOptions::default());
        let canonical = vec![encode(Id("user".into()), &user(&"unread ".repeat(2000))).unwrap()];
        let mut checkpoint = Checkpoint::new(
            Id("lane".into()),
            "scope".into(),
            canonical,
            Limits::default(),
        );
        checkpoint.configure_context(vec![], 1).unwrap();
        let runtime = Runtime::open(checkpoint, Box::new(MemoryStore)).unwrap();
        let owner = runtime.claim().unwrap();
        let Effect::PrepareContext(request) = owner.advance().unwrap() else {
            panic!("prepare")
        };
        let settings = crate::CompactionSettings {
            threshold_percent: 100,
            enabled: true,
            reserve_tokens: 10_000_000,
            keep_recent_tokens: 1,
        };
        let answer = futures::executor::block_on(prepare(
            &runtime.snapshot().unwrap(),
            &request,
            provider.get_model(),
            &settings,
        ))
        .unwrap();
        assert_eq!(answer, ContextAnswer::Unchanged);
        assert_eq!(provider.call_count(), 0);
        provider.unregister();
    }
}
