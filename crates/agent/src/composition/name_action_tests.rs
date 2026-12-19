//! Full composition-state comparison over an owned native repository.
use super::*;

struct NameReplay(PrefixDriver);
impl NameReplay {
    fn malformed(&mut self) {
        // A native Profile refuses this before open. The volatile store still
        // exercises the real settle, gate, transaction and metadata validator.
        self.0.clear();
        let mut cp = fixture::natural(fixture::Natural::Interrupted);
        *cp.host
            .inline_mut(sawyer_runtime_session::runtime_import::HEADER)
            .unwrap() = serde_json::Value::Null;
        let (session, report) = block_on(Composition::ephemeral(
            cp,
            Limits::default(),
            Arc::from("local"),
        ))
        .unwrap();
        self.0.session = Some(session);
        self.0.report = Some(report);
    }
    fn metadata_refused(&self) {
        let session = self.0.session.as_ref().unwrap();
        let before = session.0.runtime.snapshot_shared().unwrap();
        assert!(matches!(
            session.write_name("refused"),
            Err(Error::Metadata(
                sawyer_runtime_session::metadata::MetadataError::Invalid(_)
            ))
        ));
        assert!(Arc::ptr_eq(
            &before,
            &session.0.runtime.snapshot_shared().unwrap()
        ));
    }
    fn write(&mut self) {
        let session = self.0.session.as_ref().unwrap();
        let before = session.0.runtime.snapshot_shared().unwrap();
        session.write_name("project").unwrap();
        let after = session.0.runtime.snapshot_shared().unwrap();
        let (header, _) = session.session_metadata().unwrap();
        assert_eq!(header.name.as_deref(), Some("project"));
        let mut expected = (*before).clone();
        for key in [
            sawyer_runtime_session::runtime_import::HEADER,
            sawyer_runtime_session::runtime_archive::TREE,
        ] {
            *expected.host.inline_mut(key).unwrap() = after.host.inline(key).unwrap().clone();
        }
        assert_eq!(
            *after, expected,
            "only the header and active tree may change"
        );
        let old = sawyer_runtime_session::runtime_archive::active_tree(&before).unwrap();
        let new = sawyer_runtime_session::runtime_archive::active_tree(&after).unwrap();
        assert_eq!(new.records.len(), old.records.len() + 1);
        assert_eq!(old.records, new.records[..old.records.len()]);
        assert!(matches!(&new.records.last().unwrap().entry,
            sawyer_runtime_session::session::SessionEntry::SessionInfo { name, .. }
                if name.as_deref() == Some("project")));
    }
    fn fail(&mut self) {
        let session = self.0.session.as_ref().unwrap();
        self.0.fault_fs.arm(native::Fault::ImportCommitAfter);
        assert!(matches!(
            session.write_name("lost reply"),
            Err(Error::Runtime(sawyer_runtime::protocol::Error::Storage(_)))
        ));
        assert!(session.0.runtime.fenced());
    }
    fn refuse(&mut self) {
        let root = self.0.root.as_ref().unwrap().path();
        let path = root.join("folder/.runtime/composition.session");
        let before = std::fs::read(&path).unwrap();
        let session = self.0.session.as_ref().unwrap();
        let result = session.write_name("refused");
        match session.0.gate().unwrap().phase {
            GatePhase::Running(_) => assert!(matches!(
                result,
                Err(Error::Runtime(sawyer_runtime::protocol::Error::Busy))
            )),
            GatePhase::Fenced => assert!(matches!(result, Err(Error::Reopen))),
            other => panic!("unexpected gate {other:?}"),
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}
impl State<NameReplay> for Image {
    fn from_driver(d: &NameReplay) -> Result<Self> {
        Self::from_driver(&d.0)
    }
}
impl Driver for NameReplay {
    type State = Image;
    fn config() -> Config {
        Config {
            state: &["session_composition_name_trace::session_composition_protocol::k"],
            nondet: &["taken"],
        }
    }
    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            Ready => self.0.build(Prefix::ReadyUnknown),
            Malformed => self.malformed(),
            MetadataRefused => self.metadata_refused(),
            Running => self.0.build(Prefix::Unpolled),
            Write => self.write(),
            FailWrite => self.fail(),
            RefuseWrite => self.refuse(),
        })
    }
}

macro_rules! fixed {
    ($name:ident,$trace:literal) => {
        #[quint_test(spec="../../specs/agent-runtime/session_composition_trace.qnt", main="session_composition_name_trace", test=$trace, max_samples=1)]
        #[ignore = "needs the quint CLI; run by ci.yml"]
        fn $name() -> impl Driver {
            NameReplay(PrefixDriver::new())
        }
    };
}
fixed!(quint_session_composition_name_ready, "refine_nameReadyTest");
fixed!(quint_session_composition_name_fence, "refine_nameFenceTest");
fixed!(quint_session_composition_name_busy, "refine_nameBusyTest");

fixed!(
    quint_session_composition_name_metadata_refused,
    "refine_nameMetadataRefusedTest"
);
