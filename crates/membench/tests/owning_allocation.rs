//! One allocator workload: imported owning open retains state, not raw file bytes.
use sawyer_membench::{measure, CountingAlloc};
use sawyer_runtime_session::owned::SessionService;
use serde_json::json;
use std::io::Write;
#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;
#[test]
fn platform_imported_open_is_retained_state_plus_line_and_entry_facts() {
    const LINE: usize = 64 * 1024;
    for lines in [160usize, 512] {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("stamp_source.jsonl");
        let mut source = format!(
            "{}\n",
            json!({"type":"session","version":3,"id":"source","timestamp":"then","cwd":"work"})
        );
        for index in 0..lines {
            source.push_str(&format!("{}\n",json!({"type":"message","id":format!("m{index}"),"parentId":index.checked_sub(1).map(|i|format!("m{i}")),"timestamp":"then","message":{"role":"user","timestamp":0,"content":"x".repeat(LINE)}})));
        }
        let source_len = source.len();
        std::fs::write(&path, source).unwrap();
        let service = SessionService::new(
            root.path().into(),
            "folder".into(),
            "scope".into(),
            Default::default(),
        );
        drop(service.open_explicit_legacy(&path).unwrap());
        let (repo, a) = measure(|| service.open_existing("source", None).unwrap());
        writeln!(
            std::io::stdout().lock(),
            "{}",
            a.row(&format!("{lines} line owning open"))
        )
        .unwrap();
        assert!(
            a.peak_bytes <= a.retained_bytes + lines * 512 + 4 * LINE + 256 * 1024,
            "owning decode exceeds retained state plus facts/line budget: {a:?}"
        );
        assert!(
            a.retained_bytes <= source_len + lines * 2048,
            "unexpected persistent duplicate: {a:?}"
        );
        assert_eq!(
            repo.read_checkpoint().unwrap().unwrap().messages.len(),
            lines
        );
    }
}
