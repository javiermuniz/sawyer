//! One allocator workload: authenticated export holds no file-sized allocation.
use sawyer_membench::{measure, CountingAlloc};
use sawyer_runtime::{
    protocol::Limits,
    repository::{
        envelope::{Body, Envelope, Live, SCHEMA},
        Profile,
    },
};
use sawyer_runtime_session::{
    read_only, runtime_import, runtime_profile::SawyerProfile, session::legacy::LegacyDocument,
};
use serde_json::json;
use std::io::Write;
#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;
#[test]
fn platform_export_prefix_uses_bounded_buffers() {
    let source = format!(
        "{}\n{}\n",
        json!({"type":"session","version":3,"id":"source","cwd":"work","timestamp":"then"}),
        json!({"type":"message","id":"m","parentId":null,"timestamp":"then","message":{"role":"user","timestamp":0,"content":"x".repeat(16*1024*1024)}})
    );
    let doc = LegacyDocument::decode(source.as_bytes(), "source").unwrap();
    let cp = runtime_import::convert(&doc, "scope", Limits::default()).unwrap();
    let p = SawyerProfile::new("scope".into(), Limits::default());
    let image = Envelope {
        changed_secs: 0,
        schema: SCHEMA,
        profile: p.format(),
        identity: "source".into(),
        revision: 1,
        body: Body::Live(Box::new(Live {
            display: p.metadata(&cp).unwrap(),
            checkpoint: cp.into(),
        })),
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("source.session");
    let bytes = image.encode(&p).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let length = bytes.len();
    drop((source, doc, image, bytes));
    let (_, stats) = measure(|| {
        let mut captured = read_only::capture_prefix(&path, "source", &p).unwrap();
        assert_eq!(captured.length(), length as u64);
        assert_eq!(
            std::io::copy(&mut captured, &mut std::io::sink()).unwrap(),
            length as u64
        );
    });
    writeln!(std::io::stdout().lock(), "{}", stats.row("export prefix")).unwrap();
    assert!(
        stats.peak_bytes <= 256 * 1024,
        "export allocated beyond bounded buffers: {stats:?}"
    );
}
