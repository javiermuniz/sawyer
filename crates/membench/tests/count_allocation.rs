//! One test per binary: no competing allocator workload.
use sawyer_membench::{measure, CountingAlloc};
use sawyer_runtime::{
    protocol::{Id, Limits},
    repository::{
        envelope::{Body, Envelope, Live, SCHEMA},
        file_codec, Profile,
    },
};
use sawyer_runtime_session::{
    count_stream, runtime_import, runtime_profile::SawyerProfile, session::legacy::LegacyDocument,
};
use std::io::Write;
#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[test]
fn streamed_count_allocates_for_one_active_string_not_skipped_history() {
    let profile = SawyerProfile::new("scope".into(), Limits::default());
    let doc=LegacyDocument::decode(b"{\"type\":\"session\",\"version\":3,\"id\":\"source\",\"cwd\":\"work\",\"timestamp\":\"created\"}\n","source").unwrap();
    let cp = runtime_import::convert(&doc, "scope", Limits::default()).unwrap();
    let image = |cp: sawyer_runtime::checkpoint::Checkpoint| {
        let display = profile.metadata(&cp).unwrap();
        Envelope {
            schema: SCHEMA,
            profile: profile.format(),
            identity: "source".into(),
            revision: 1,
            changed_secs: 0,
            body: Body::Live(Box::new(Live {
                checkpoint: cp.into(),
                display,
            })),
        }
    };
    const TEXT: usize = 32 * 1024 * 1024;
    let mut active = cp.clone();
    active.messages.push(
        sawyer_runtime_host::codec::encode(
            Id("user".into()),
            &sawyer_runtime_messages::Message::User(sawyer_runtime_messages::UserMessage {
                content: sawyer_runtime_messages::UserContent::Text("a".repeat(TEXT)),
                timestamp: 1,
            }),
        )
        .unwrap(),
    );
    let bytes = file_codec::snapshot(&image(active), &profile).unwrap();
    let (result, stats) =
        measure(|| count_stream::read(bytes.as_slice(), "source", &profile).unwrap());
    assert_eq!(result.count, 1);
    writeln!(
        std::io::stdout().lock(),
        "{}",
        stats.row("32 MiB active text")
    )
    .unwrap();
    // Review206: one line buffer with at most 25% geometric-growth slack,
    // no additional owned String. Header/I/O allowance stays fixed. This
    // replaces the exact-growth peak bound to prevent quadratic copying.
    assert!(stats.peak_bytes <= TEXT + TEXT / 4 + 64 * 1024, "{stats:?}");
    // A copying allocator must not pay quadratic reallocations for one line.
    assert!(stats.total_bytes <= 7 * TEXT + 64 * 1024, "{stats:?}");
    drop(result);
    drop(bytes);
    // A read-only view may observe new data after its initial file extent.
    // Exhausting that old bound must not restore exact-size growth.
    let mut arriving = Vec::with_capacity(TEXT + 3);
    arriving.push(b'"');
    arriving.resize(TEXT + 1, b'x');
    arriving.extend_from_slice(b"\"\n");
    let (_, stats) = measure(|| {
        let mut lines = file_codec::PayloadLines::new(arriving.as_slice(), 1);
        assert_eq!(lines.document().unwrap().len(), TEXT + 2);
    });
    writeln!(
        std::io::stdout().lock(),
        "{}",
        stats.row("32 MiB beyond initial extent")
    )
    .unwrap();
    assert!(stats.peak_bytes <= TEXT + TEXT / 4 + 64 * 1024, "{stats:?}");
    assert!(stats.total_bytes <= 7 * TEXT + 64 * 1024, "{stats:?}");
    drop(arriving);
    let mut skipped = cp;
    // Synthetic skip workload, not a claim of Profile-valid legacy input.
    // Opaque text and Json values are skipped by the same no-copy line walk.
    *skipped
        .host
        .inline_mut(sawyer_runtime_session::runtime_archive::LEGACY)
        .unwrap() = serde_json::json!("\\\"".repeat(TEXT / 2));
    *skipped.host.inline_mut("sawyer.archive.v1:large").unwrap() =
        serde_json::json!("x".repeat(TEXT));
    *skipped.host.inline_mut("unknown.json").unwrap() =
        serde_json::json!({"large": "j".repeat(TEXT)});
    let bytes = file_codec::snapshot(&image(skipped), &profile).unwrap();
    let (result, stats) =
        measure(|| count_stream::read(bytes.as_slice(), "source", &profile).unwrap());
    assert_eq!(result.count, 0);
    writeln!(
        std::io::stdout().lock(),
        "{}",
        stats.row("64 MiB skipped payloads")
    )
    .unwrap();
    assert!(
        stats.peak_bytes < 64 * 1024,
        "skipped text allocated: {stats:?}"
    );
}
