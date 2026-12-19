//! Neutral persistence profile with Sawyer's actual active-data validator.
//! This is not U3's production Sawyer profile or JSONL importer.
#![allow(dead_code)]
use sawyer_runtime::conformance::TestProfile;
pub use sawyer_runtime::repository::{Format, Profile};
use sawyer_runtime::{
    checkpoint::Checkpoint,
    protocol::{Error, Grant},
    repository::{native, Mode, Repository},
};
use serde_json::Value;
use std::{path::Path, sync::Arc};

pub struct ArchiveProfile {
    pub validate_archives: bool,
}
impl Profile for ArchiveProfile {
    fn format(&self) -> Format {
        TestProfile.format()
    }
    fn validate_checkpoint(&self, cp: &Checkpoint, identity: &str) -> Result<(), String> {
        TestProfile.validate_checkpoint(cp, identity)?;
        if self.validate_archives {
            sawyer_agent::runtime_archive::validate_active(cp).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn validate_commit(
        &self,
        before: Option<&Checkpoint>,
        after: &Checkpoint,
        _: &str,
    ) -> Result<(), String> {
        if self.validate_archives {
            sawyer_agent::runtime_archive::validate_commit(before, after)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn metadata(&self, cp: &Checkpoint) -> Result<Value, String> {
        TestProfile.metadata(cp)
    }
    fn validate_metadata(&self, v: &Value, id: &str) -> Result<(), String> {
        TestProfile.validate_metadata(v, id)
    }
    fn list_metadata(&self, v: &Value) -> Result<Value, String> {
        Ok(v.clone())
    }
    fn metadata_changed(&self, _: &Checkpoint, _: &Checkpoint) -> bool {
        false
    }
    fn decode_legacy(&self, _: &[u8], _: &str) -> Result<Value, String> {
        Err("no legacy import in this fixture".into())
    }
    fn legacy_list_metadata(&self, _: &[u8], _: &str) -> Result<Value, String> {
        Err("no legacy import in this fixture".into())
    }
    fn checkpoint_for_import(&self, _: &Value) -> Result<Checkpoint, String> {
        Err("no legacy import in this fixture".into())
    }
    fn validate_import(&self, _: &Value, _: &Checkpoint) -> Result<(), String> {
        Err("no legacy import in this fixture".into())
    }
    fn audit_tool(&self, grant: &Grant) -> String {
        grant.call.name.clone()
    }
}
pub fn open(root: &Path) -> Result<Repository, Error> {
    native::open(
        root,
        Path::new(""),
        "chat",
        Arc::new(ArchiveProfile {
            validate_archives: true,
        }),
    )
}
pub fn create(root: &Path, cp: Checkpoint) -> Repository {
    let repo = open(root).unwrap();
    assert_eq!(repo.mode().unwrap(), Mode::Absent);
    repo.create(cp).unwrap();
    repo
}
