//! Repeat the U4 archive fixture with the current schema and Sawyer profile.
#[path = "support/u4.rs"]
mod u4;
use sawyer_membench::{measure, CountingAlloc};
use sawyer_runtime::repository::{envelope::Body, Profile};
use sawyer_runtime_session::{
    owned::SessionService, read_only, runtime_archive as archive, runtime_profile::SawyerProfile,
};
use std::fs;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[test]
#[ignore = "allocates the 10, 63 and 220 MB synthetic U4 fixtures"]
fn platform_snapshot_peak() {
    for n in [0, 5, 20] {
        let root = tempfile::tempdir().unwrap();
        let service = SessionService::new(
            root.path().into(),
            "folder".into(),
            "scope".into(),
            Default::default(),
        );
        let profile = SawyerProfile::new("scope".into(), Default::default());
        let image = u4::image(&service, &profile, n);
        let (_, stored) = measure(|| {
            let mut projected = image.clone();
            if let Body::Live(live) = &mut projected.body {
                if let std::borrow::Cow::Owned(stored) = profile.stored_checkpoint(&live.checkpoint)
                {
                    live.checkpoint = stored.into();
                }
            }
            std::hint::black_box(projected);
        });
        let (bytes, write) = measure(|| image.encode(&profile).unwrap());
        let dir = root.path().join("folder/.runtime");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("id-00000.session");
        fs::write(&path, &bytes).unwrap();
        println!(
            "archives={n} bytes={} capacity={} stored_peak={} encode_peak={}",
            bytes.len(),
            bytes.capacity(),
            stored.peak_bytes,
            write.peak_bytes
        );
        drop(bytes);
        let Body::Live(live) = image.body else {
            unreachable!()
        };
        let cp = (*live.checkpoint).clone();
        let repo = sawyer_runtime::repository::native::acquire_location(
            root.path(),
            std::path::Path::new("create"),
            "id-00000",
        )
        .unwrap()
        .open_for_create(
            std::sync::Arc::new(SawyerProfile::new("scope".into(), Default::default())),
            None,
        )
        .unwrap();
        let (_, create) = measure(|| repo.create(cp).unwrap());
        println!("archives={n} native_create_peak={}", create.peak_bytes);
        assert!(create.peak_bytes < 1024 * 1024);
        drop(repo);
        drop(live);
        let (_, fork) = measure(|| {
            let view = read_only::read_canonical(&path, "id-00000", &profile).unwrap();
            service
                .fork(&view, "fork", "cancel", "lattis:session-fork")
                .unwrap();
        });
        let repo = service.open_existing("id-00000", None).unwrap();
        let runtime = repo.runtime().unwrap();
        let (_, clear) = measure(|| {
            repo.edit_prepared(&runtime, |cp| Ok(archive::prepare(cp, "fixture")?))
                .unwrap()
        });
        println!(
            "archives={n} fork_peak={} clear_peak={}",
            fork.peak_bytes, clear.peak_bytes
        );
    }
}
