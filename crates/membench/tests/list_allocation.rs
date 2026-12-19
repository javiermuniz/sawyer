//! Single-test binary: allocator counters have no parallel test workload.
use sawyer_membench::{measure, CountingAlloc};
use sawyer_runtime::protocol::Limits;
use sawyer_runtime_session::{
    discovery,
    owned::{Initial, SessionService},
    runtime_import::Settings,
    runtime_profile::SawyerProfile,
};
use std::{io::Write, path::Path};
#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[test]
fn platform_canonical_clean_folder_list_keeps_only_typed_rows() {
    let root = tempfile::tempdir().unwrap();
    let folder = Path::new("folder");
    let profile = SawyerProfile::new("scope".into(), Limits::default());
    let service = SessionService::new(
        root.path().into(),
        folder.into(),
        "scope".into(),
        Limits::default(),
    );
    let initial = Initial {
        created_at: "2026-11-19T00:00:00Z".into(),
        cwd: "/creation".into(),
        name: None,
        parent_id: None,
        parent_session_path: None,
        settings: Settings {
            model: None,
            thinking_level: None,
            active_tool_names: None,
        },
    };
    // Measured name storage is below 100 B/row at 10,000 rows. Keep 112
    // B/name plus one 4 KiB transient header allowance for this fixed fixture;
    // unlike a typed-header budget, this cannot hide retained parsed headers.
    const NAME_ALLOWANCE: usize = 112;
    const ONE_HEADER_ALLOWANCE: usize = 4096;
    let mut previous_rows = 0;
    let mut previous_search: Option<Vec<sawyer_membench::AllocStats>> = None;
    for rows in [64, 512] {
        for i in previous_rows..rows {
            drop(
                service
                    .create(&format!("session-{i:04}"), &initial, None)
                    .unwrap(),
            );
        }
        let (list, projected) = measure(|| discovery::list(root.path(), folder, &profile).unwrap());
        assert_eq!(list.rows.len(), rows);
        assert!(list.errors.is_empty());
        // Allow the existing 256 bytes per row above the typed result retained by
        // the caller, not above the old scan that retains every generic header.
        // Legacy body preview reads are outside this clean canonical-folder bound.
        const PROJECTION_OVERHEAD_PER_ROW: usize = 256;
        assert!(
            projected.peak_bytes <= projected.retained_bytes + rows * PROJECTION_OVERHEAD_PER_ROW,
            "list retained raw facts beside rows: typed retained {}, list peak {}",
            projected.retained_bytes,
            projected.peak_bytes
        );
        writeln!(
            std::io::stdout().lock(),
            "{}",
            projected.row("canonical typed list")
        )
        .unwrap();
        drop(list);
        // Search keeps names plus at most one Selection. The fixed allowance is
        // one bounded header/parser buffer, not another per-row representation.
        let mut current_search = Vec::new();
        for (query, exact) in [
            ("missing", true),
            ("session-", false),
            ("session-0001", true),
        ] {
            let (selected, stats) =
                measure(|| discovery::select(root.path(), folder, &profile, query, exact).unwrap());
            assert_eq!(selected.selection.is_some(), query != "missing");
            assert!(selected.errors.is_empty());
            assert!(
                stats.peak_bytes
                    <= stats.retained_bytes + rows * NAME_ALLOWANCE + ONE_HEADER_ALLOWANCE,
                "search held headers: {stats:?}"
            );
            writeln!(std::io::stdout().lock(), "{rows}: {}", stats.row(query)).unwrap();
            current_search.push(stats);
        }
        let (selected, stats) =
            measure(|| discovery::newest(root.path(), folder, &profile).unwrap());
        assert!(selected.selection.is_some());
        assert!(
            stats.peak_bytes <= stats.retained_bytes + rows * NAME_ALLOWANCE + ONE_HEADER_ALLOWANCE
        );
        writeln!(std::io::stdout().lock(), "{rows}: {}", stats.row("newest")).unwrap();
        current_search.push(stats);
        if let Some(before) = &previous_search {
            for (old, new) in before.iter().zip(&current_search) {
                assert!(
                    new.peak_bytes.saturating_sub(new.retained_bytes)
                        <= old.peak_bytes.saturating_sub(old.retained_bytes)
                            + (rows - previous_rows) * NAME_ALLOWANCE,
                    "search working memory grew beyond names: {old:?} -> {new:?}"
                );
            }
        }
        previous_search = Some(current_search);
        previous_rows = rows;
    }

    // Returned diagnostics are intentionally outside the clean-folder bound.
    // Assert the same list overhead above retained output for an all-error
    // folder, and report it separately from the clean-folder measurement.
    for i in 0..previous_rows {
        std::fs::write(
            root.path()
                .join(folder)
                .join(format!(".runtime/session-{i:04}.session")),
            b"bad",
        )
        .unwrap();
    }
    let (failed, errors) = measure(|| discovery::list(root.path(), folder, &profile).unwrap());
    assert_eq!(failed.errors.len(), previous_rows);
    assert!(failed.rows.is_empty());
    assert!(errors.peak_bytes <= errors.retained_bytes + previous_rows * 256);
    writeln!(
        std::io::stdout().lock(),
        "{}",
        errors.row("all-error list (diagnostics retained)")
    )
    .unwrap();
    drop(failed);

    // J129 legacy body reads have their own largest-document cost. Reading a
    // second equally large document must not retain the first decoded tree.
    let legacy_folder = Path::new("legacy");
    std::fs::create_dir(root.path().join(legacy_folder)).unwrap();
    let body = "x".repeat(1024 * 1024);
    let legacy_bytes = |id: &str| {
        format!(
            "{}\n{}\n",
            serde_json::json!({"type":"session","version":3,"id":id,"timestamp":"old","cwd":"/old"}),
            serde_json::json!({"type":"message","id":"m","parentId":null,"timestamp":"old","message":{"role":"user","timestamp":0,"content":body}})
        )
    };
    std::fs::write(
        root.path().join(legacy_folder).join("stamp_a.jsonl"),
        legacy_bytes("a"),
    )
    .unwrap();
    let (one, one_stats) =
        measure(|| discovery::list(root.path(), legacy_folder, &profile).unwrap());
    assert_eq!(one.rows.len(), 1);
    drop(one);
    std::fs::write(
        root.path().join(legacy_folder).join("stamp_b.jsonl"),
        legacy_bytes("b"),
    )
    .unwrap();
    let (two, two_stats) =
        measure(|| discovery::list(root.path(), legacy_folder, &profile).unwrap());
    assert_eq!(two.rows.len(), 2);
    assert!(
        two_stats.peak_bytes <= one_stats.peak_bytes + two_stats.retained_bytes + 256,
        "legacy documents overlap: one {one_stats:?}, two {two_stats:?}"
    );
    writeln!(
        std::io::stdout().lock(),
        "{}\n{}",
        one_stats.row("legacy one document"),
        two_stats.row("legacy two documents")
    )
    .unwrap();
}
