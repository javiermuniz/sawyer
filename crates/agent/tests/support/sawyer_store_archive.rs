//! Actual Sawyer archive hook for the shared storage trace corpus.
use super::fixture::Fixture;
use sawyer_agent::runtime_archive as archive;
use sawyer_runtime::conformance::store::{StoreArchive, StoreFixture};
use sawyer_runtime::{
    checkpoint::Checkpoint,
    edits::AdmittedEdit,
    protocol::{Durability, Message},
};
use std::collections::BTreeSet;
pub struct SawyerArchive;
impl StoreArchive<Fixture> for SawyerArchive {
    fn archived_messages(cp: &Checkpoint) -> Vec<Message> {
        archive::index(cp)
            .unwrap()
            .branches
            .into_iter()
            .flat_map(|b| {
                archive::Branch::decode(&cp.host.read_text(&b.namespace).unwrap().unwrap())
                    .unwrap()
                    .messages
                    .to_vec()
            })
            .collect()
    }
    fn prepare(cp: &Checkpoint) -> AdmittedEdit {
        archive::prepare(cp, "operator").unwrap()
    }
    fn seed(cp: &mut Checkpoint, inactive: &BTreeSet<u64>) {
        let mut source = Fixture::checkpoint(inactive);
        source
            .edit(Self::prepare(&source), Durability::RestartSafe)
            .unwrap();
        Self::carry(&source, cp);
    }
    fn carry(before: &Checkpoint, after: &mut Checkpoint) {
        after.host = before.host.clone();
        after.epoch = before.epoch;
    }

    fn record(empty: bool) {
        eprintln!(
            "SAWYER_STORE_TRACE {}",
            serde_json::json!({"test":std::thread::current().name(),"preserve":u8::from(!empty),"empty":u8::from(empty)})
        );
    }
}
