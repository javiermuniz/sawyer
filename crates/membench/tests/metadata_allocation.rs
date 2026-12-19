//! Allocation bounds for line scans over inline and reopened legacy transcripts.
use sawyer_membench::{measure, CountingAlloc};
use sawyer_runtime::{checkpoint::Checkpoint, host_value::NamespaceRecord};
use sawyer_runtime_session::{
    metadata::{self, MetadataUpdate},
    owned::SessionService,
    runtime_archive, runtime_import,
    runtime_profile::SawyerProfile,
    session::legacy::LegacyDocument,
};
use std::fmt::Write;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

const BODY: usize = 64 * 1024;

#[test]
fn platform_imported_name_validation_drops_each_legacy_body() {
    for entries in [16, 160] {
        let mut source =
            r#"{"type":"session","version":3,"id":"source","timestamp":"then","cwd":"work"}"#
                .to_owned();
        source.push('\n');
        let body = "x".repeat(BODY);
        for i in 0..entries {
            writeln!(source, r#"{{"type":"message","id":"m{i}","timestamp":"then","parentId":null,"message":{{"role":"user","content":"{body}","timestamp":0}}}}"#).unwrap();
        }
        let last = entries - 1;
        writeln!(source, r#"{{"type":"compaction","id":"summary","timestamp":"then","parentId":"m{last}","firstKeptEntryId":"m{last}","tokensBefore":2,"summary":"condensed"}}"#).unwrap();
        let doc = LegacyDocument::decode(source.as_bytes(), "source").unwrap();
        let cp = runtime_import::convert(&doc, "scope", Default::default()).unwrap();
        drop(doc);
        // Allow the current line, short IDs, and checkpoint bookkeeping.
        let budget = 2 * BODY + 256 * entries + 64 * 1024;
        check_scans(cp, entries, "inline", budget);

        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("stamp_source.jsonl");
        std::fs::write(&path, source).unwrap();
        let service = SessionService::new(
            root.path().into(),
            "folder".into(),
            "scope".into(),
            Default::default(),
        );
        drop(service.open_explicit_legacy(&path).unwrap());
        let repo = service.open_existing("source", None).unwrap();
        let cp = repo.runtime().unwrap().snapshot().unwrap();
        assert!(matches!(
            cp.host
                .as_object()
                .unwrap()
                .records()
                .get(runtime_archive::LEGACY),
            Some(NamespaceRecord::Pinned(_))
        ));
        // The pinned reader also buffers encoded and decoded snapshot chunks.
        check_scans(cp, entries, "pinned", budget + 192 * 1024);
    }
}

fn check_scans(mut cp: Checkpoint, entries: usize, storage: &str, budget: usize) {
    let (summary, allocation) = measure(|| runtime_import::imported_summary_leaf(&cp));
    assert_eq!(summary.expect("look up the imported summary"), Some(true));
    println!(
        "{entries} entries, {storage}: {}",
        allocation.row("summary lookup")
    );
    assert!(allocation.peak_bytes <= budget, "{allocation:?}");
    let profile = SawyerProfile::new("scope".into(), Default::default());
    let update = MetadataUpdate::SessionInfo {
        id: "new-name".into(),
        timestamp: "later".into(),
        name: Some("selected".into()),
    };
    let (result, allocation) = measure(|| metadata::apply(&mut cp, update, &profile));
    result.expect("apply the new metadata entry");
    assert_eq!(
        cp.host
            .inline(runtime_import::HEADER)
            .expect("read the updated header")["name"],
        "selected"
    );
    println!(
        "{entries} entries, {storage}: {}",
        allocation.row("apply metadata")
    );
    assert!(allocation.peak_bytes <= budget, "{allocation:?}");
}
