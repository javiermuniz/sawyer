//! U3a two-source import traces through the production Profile and real scope.
#![allow(clippy::unwrap_used)]
use sawyer_runtime::conformance::store::{self, StoreArchive, StoreFixture};
type StoreDriver = store::StoreDriver<fixture::Fixture>;
#[path = "support/sawyer_store_archive.rs"]
mod store_archive;
mod fixture {
    use sawyer_agent::{
        runtime_import, runtime_profile::SawyerProfile, session::legacy::LegacyDocument,
    };
    use sawyer_runtime::{
        checkpoint::Checkpoint,
        protocol::{Content, Limits},
        repository::Profile,
    };
    use serde_json::json;
    use std::collections::BTreeSet;
    pub struct Fixture;
    impl sawyer_runtime::conformance::store::StoreFixture for Fixture {
        const STATE_PATH: &'static [&'static str] = &["sawyer_store_fixed::store_protocol::k"];
        const IMPORT_TRACE_LABEL: &'static str = "SAWYER_IMPORT_TRACE";
        type Profile = SawyerProfile;
        type Archive = super::store_archive::SawyerArchive;
        fn profile() -> SawyerProfile {
            SawyerProfile::new("test:chat".into(), Limits::default())
        }
        fn legacy_bytes(payload: &BTreeSet<u64>) -> Vec<u8> {
            let mut bytes=b"{\"type\":\"session\",\"version\":3,\"id\":\"chat\",\"timestamp\":\"created\",\"cwd\":\"fixture\"}\n".to_vec();
            let mut previous = None;
            for id in payload.iter().filter(|id| **id != 99) {
                let id = id.to_string();
                serde_json::to_writer(&mut bytes,&json!({"type":"message","id":id,"parentId":previous,"timestamp":"created","message":{"role":"user","timestamp":0,"content":[{"type":"text","text":id}]}})).unwrap();
                bytes.push(b'\n');
                previous = Some(id);
            }
            // Fault value 99 denotes actual ignored bytes, never a constant completeness bit.
            if payload.contains(&99) {
                bytes.extend_from_slice(b"{\"type\":\"message\"");
            }
            bytes
        }
        fn checkpoint(payload: &BTreeSet<u64>) -> Checkpoint {
            let bytes = Self::legacy_bytes(payload);
            let doc = LegacyDocument::decode(&bytes, "chat").unwrap();
            let cp = runtime_import::convert(&doc, "test:chat", Limits::default()).unwrap();
            let legacy = Self::profile()
                .decode_legacy_source(&bytes, "chat")
                .unwrap();
            Self::profile()
                .validate_legacy_import(&*legacy, &cp)
                .unwrap();
            cp
        }
        fn payload(cp: &Checkpoint) -> BTreeSet<u64> {
            cp.messages
                .iter()
                .map(|m| {
                    let Content::Text(text) = &m.content[0] else {
                        panic!("fixture text")
                    };
                    text.parse().unwrap()
                })
                .collect()
        }
        fn unequal(cp: &mut Checkpoint) {
            // Damage the selected tree without changing the replay length.
            let tree = cp
                .host
                .inline_mut(sawyer_agent::runtime_archive::TREE)
                .unwrap();
            assert!(tree.as_object_mut().unwrap().remove("legacy").is_some());
        }
    }
}
mod platform_tests {
    use super::StoreDriver;
    use quint_connect::quint_run;

    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initTailLarge",
        step = "preserveGoodStep",
        max_steps = 7,
        max_samples = 1
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_clear_append_recovered() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initTailLarge",
        step = "preserveTornStep",
        max_steps = 5,
        max_samples = 1
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_clear_append_torn() -> impl Driver {
        StoreDriver::default()
    }

    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initImportReady",
        max_samples = 512,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_import_ready() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initSources",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_sources() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initPrefixSource",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_prefix() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initImageLaterSource",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_later_source() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initCorrupt",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_corrupt() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initCorruptLaterSource",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_corrupt_later() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initSourceLeftover",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_leftover() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initUncertainSource",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_uncertain() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initInvalidLegacy",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_invalid() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initUnequalImport",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_unequal() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initAbsent",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_absent() -> impl Driver {
        StoreDriver::default()
    }
    // Conservative pre-existing tombstone: Sawyer cannot delete, but Create
    // must still refuse this canonical image rather than resurrect an id.
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initDeletedDirty",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_deleted_create_refused() -> impl Driver {
        StoreDriver::default()
    }

    // Existing store-model seeds start at append/recovery boundaries so this
    // production Profile corpus does not depend on a long random path to ack.
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initWritten",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_written() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initSynced",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_synced() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initTailLarge",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_tail_large() -> impl Driver {
        StoreDriver::default()
    }
    #[quint_run(
        spec = "../../specs/agent-runtime/sawyer_store.qnt",
        main = "sawyer_store_fixed",
        init = "initPreserved",
        max_samples = 128,
        max_steps = 40
    )]
    #[ignore = "needs the quint CLI; run by ci.yml"]
    fn quint_sawyer_session_store_preserved() -> impl Driver {
        StoreDriver::default()
    }
}

#[test]
fn unequal_fixture_distinguishes_tree_damage_from_missing_messages() {
    use sawyer_runtime::repository::Profile;
    use std::collections::BTreeSet;

    let payload = BTreeSet::from([1, 2]);
    let profile = fixture::Fixture::profile();
    let source = profile
        .decode_legacy_source(&fixture::Fixture::legacy_bytes(&payload), "chat")
        .unwrap();
    let mut tree = fixture::Fixture::checkpoint(&payload);
    let mut replay = tree.clone();
    fixture::Fixture::unequal(&mut tree);
    replay.messages.clear();
    assert_eq!(tree.messages.len(), payload.len());
    for (candidate, expected) in [
        (tree, "import changes the selected tree"),
        (replay, "import changes replay length"),
    ] {
        let error = profile
            .validate_legacy_import(&*source, &candidate)
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn append_fixture_keeps_list_metadata_after_preserve() {
    use sawyer_runtime::{protocol::Durability, repository::Profile};
    use std::collections::BTreeSet;
    let mut before = fixture::Fixture::checkpoint(&BTreeSet::from([1]));
    let edit = store_archive::SawyerArchive::prepare(&before);
    before.edit(edit, Durability::Volatile).unwrap();
    let mut after = fixture::Fixture::checkpoint(&BTreeSet::from([4]));
    store_archive::SawyerArchive::carry(&before, &mut after);
    assert!(
        !fixture::Fixture::profile().metadata_changed(&before, &after),
        "abstract StageAppend fixture changed list metadata"
    );
    let text = match &after.messages[0].content[0] {
        sawyer_runtime::protocol::Content::Text(text) => text.clone(),
        _ => unreachable!(),
    };
    after.messages[0] = sawyer_agent::runtime_adapter::encode(
        after.messages[0].id.clone(),
        &sawyer_ai::Message::User(sawyer_ai::UserMessage {
            content: sawyer_ai::UserContent::Text(text),
            timestamp: 0,
        }),
    )
    .unwrap();
    assert!(
        fixture::Fixture::profile().metadata_changed(&before, &after),
        "positive text-form control must change preview"
    );
}
