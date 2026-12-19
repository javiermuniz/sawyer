#![allow(clippy::unwrap_used)]
use sawyer_runtime::conformance::store;
type StoreDriver = store::StoreDriver<fixture::Fixture>;
#[path = "support/sawyer_store_archive.rs"]
mod store_archive;
mod fixture {
    use sawyer_runtime::conformance::TestProfile;
    use sawyer_runtime::{checkpoint::Checkpoint, protocol::*};
    use std::collections::BTreeSet;
    pub struct Fixture;
    impl sawyer_runtime::conformance::store::StoreFixture for Fixture {
        const STATE_PATH: &'static [&'static str] = &["store_fixed::store_protocol::k"];
        type Profile = TestProfile;
        type Archive = super::store_archive::SawyerArchive;
        fn profile() -> TestProfile {
            TestProfile
        }
        fn checkpoint(payload: &BTreeSet<u64>) -> Checkpoint {
            Checkpoint::new_closed(
                Id("lane".into()),
                "test:chat".into(),
                payload
                    .iter()
                    .map(|id| Message {
                        id: Id(id.to_string()),
                        role: Role::User,
                        content: vec![Content::Text(id.to_string())],
                        metadata: Default::default(),
                    })
                    .collect::<Vec<_>>(),
                Limits::default(),
            )
        }
        fn legacy_bytes(payload: &BTreeSet<u64>) -> Vec<u8> {
            serde_json::to_vec(&Self::checkpoint(payload)).unwrap()
        }
        fn payload(cp: &Checkpoint) -> BTreeSet<u64> {
            cp.messages
                .iter()
                .map(|m| {
                    let Content::Text(text) = &m.content[0] else {
                        panic!("text")
                    };
                    text.parse().unwrap()
                })
                .collect()
        }
        fn unequal(cp: &mut Checkpoint) {
            *cp = Self::checkpoint(&BTreeSet::from([9999]));
        }
    }
}
mod platform_tests {
    use super::StoreDriver;
    use quint_connect::quint_run;
    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initPreserved",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_preserved() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "init",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_init() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initLiveDirty",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_init_live_dirty() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initDeletedDirty",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_init_deleted_dirty() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initCorrupt",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_init_corrupt() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initInvalidLegacy",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_init_invalid_legacy() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initUnequalImport",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_init_unequal_import() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initAbsent",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_init_absent() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initWritten",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_written() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initSynced",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_synced() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initTailLarge",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_large_tail() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initInteriorDamage",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_interior() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initGap",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_gap() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../../shared/agent-runtime/specs/kernel/store_fixed.qnt",
        main = "store_fixed",
        init = "initInvalidFinal",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_store_invalid_final() -> impl Driver {
        StoreDriver::default()
    }
}
