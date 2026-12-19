//! One allocator workload in its own binary. Intent must not serialize history.
#[path = "support/context_fixture.rs"]
mod fixture;
use sawyer_membench::{measure, CountingAlloc};
use sawyer_runtime::{
    checkpoint::Effect,
    context::ContextAnswer,
    repository::{file_codec, Profile},
};
use std::io::Write;
#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;
#[test]
fn model_intent_append_is_message_index_cost_not_history_text() {
    for messages in [16, 160, 1024] {
        let (mut cp, owner, request) = fixture::prepared(&"h".repeat(64 * 1024), messages);
        let before = fixture::envelope(cp.clone(), 1);
        let profile = fixture::profile();
        let snapshot = file_codec::snapshot(&before, &profile).unwrap();
        cp.context_result(&request, ContextAnswer::Unchanged)
            .unwrap();
        assert!(matches!(cp.advance(&owner).unwrap(), Effect::Model { .. }));
        let (cloned, clone_stats) = measure(|| cp.clone());
        drop(cloned);
        let (stored, projection_stats) = measure(|| profile.stored_checkpoint(&cp));
        drop(stored);
        writeln!(
            std::io::stdout().lock(),
            "indices messages={} controls={} events={} inputs={} request={}; {}; {}",
            cp.messages.len(),
            cp.controls.len(),
            cp.events.len(),
            cp.input_turns().len(),
            cp.model_context().len(),
            clone_stats.row("checkpoint clone"),
            projection_stats.row("stored projection")
        )
        .unwrap();
        let count = cp.messages.len();
        let after = fixture::envelope(cp, 2);
        let (frame, stats) = measure(|| {
            file_codec::append(
                &before,
                &after,
                file_codec::Position {
                    revision: 1,
                    snapshot_bytes: snapshot.len(),
                    valid_bytes: snapshot.len(),
                },
                &profile,
            )
            .unwrap()
        });
        writeln!(
            std::io::stdout().lock(),
            "messages={count}, frame_bytes={}, {}",
            frame.len(),
            stats.row("model intent append")
        )
        .unwrap();
        assert!(
            stats.peak_bytes <= 64 * 1024 + 512 * count,
            "intent serialization copied history: {stats:?}"
        );
        assert!(
            frame.len() <= 64 * 1024,
            "intent frame contains history: {}",
            frame.len()
        );
    }
}
