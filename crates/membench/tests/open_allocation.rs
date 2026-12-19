//! One allocator workload per process. Imported validation must borrow source text.
use sawyer_membench::{measure, CountingAlloc};
use sawyer_runtime::{protocol::Limits, repository::Profile};
use sawyer_runtime_session::{
    runtime_import, runtime_profile::SawyerProfile, session::legacy::LegacyDocument,
};
use serde_json::json;
use std::io::Write;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[test]
fn imported_validation_does_not_copy_the_complete_legacy_text() {
    const LINE_TEXT: usize = 4 * 1024 * 1024;
    const LINES: usize = 8;
    let checkpoint = {
        let mut source = format!(
            "{}\n",
            json!({"type":"session","version":3,"id":"source","cwd":"work","timestamp":"created"})
        );
        for index in 0..LINES {
            source.push_str(&format!("{}\n", json!({"type":"message","id":format!("m{index}"),"parentId":null,"timestamp":"then","message":{"role":"user","timestamp":0,"content":"x".repeat(LINE_TEXT)}})));
        }
        let doc = LegacyDocument::decode(source.as_bytes(), "source").unwrap();
        runtime_import::convert(&doc, "scope", Limits::default()).unwrap()
    };
    let profile = SawyerProfile::new("scope".into(), Limits::default());
    let (_, stats) = measure(|| profile.validate_checkpoint(&checkpoint, "source").unwrap());
    writeln!(
        std::io::stdout().lock(),
        "{}",
        stats.row("imported full validation")
    )
    .unwrap();
    // Parsed entries remain owned. Allow one full typed history, two current
    // line-sized temporaries and bounded bookkeeping, but no owned source copy.
    assert!(
        stats.peak_bytes <= (LINES + 2) * LINE_TEXT + 128 * 1024,
        "{stats:?}"
    );
    // The second stage must retain facts, not the typed message history.
    assert!(
        stats.peak_bytes <= 4 * LINE_TEXT + LINES * 512 + 64 * 1024,
        "line-at-a-time validation exceeded its bound: {stats:?}"
    );
    for lines in [64usize, 512] {
        const SMALL_LINE: usize = 64 * 1024;
        let cp = {
            let mut source = format!(
                "{}\n",
                json!({"type":"session","version":3,"id":"source","cwd":"work","timestamp":"created"})
            );
            for index in 0..lines {
                source.push_str(&format!("{}\n", json!({"type":"message","id":format!("m{index}"),"parentId":index.checked_sub(1).map(|i|format!("m{i}")),"timestamp":"then","message":{"role":"user","timestamp":0,"content":"x".repeat(SMALL_LINE)}})));
            }
            let doc = LegacyDocument::decode(source.as_bytes(), "source").unwrap();
            runtime_import::convert(&doc, "scope", Limits::default()).unwrap()
        };
        let (_, stats) = measure(|| profile.validate_checkpoint(&cp, "source").unwrap());
        writeln!(
            std::io::stdout().lock(),
            "{}",
            stats.row(&format!("{lines} source lines"))
        )
        .unwrap();
        assert!(
            stats.peak_bytes <= 4 * SMALL_LINE + lines * 512 + 64 * 1024,
            "{stats:?}"
        );
    }
}
