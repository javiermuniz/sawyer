//! Replay `specs/agent-runtime/self_update.qnt` traces against the real
//! `.sawyer-install.lock`, `.sawyer-install.json`, and binary swap logic.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use quint_connect::{quint_run, Config, Driver, Result, State, Step};
use serde::Deserialize;
use tempfile::TempDir;

use super::receipt::{
    file_identity, load_or_adopt, receipt_path, save_receipt, CurrentInstall, FileIdentity,
    InstallLock, Receipt, ReceiptRecord, LOCK_NAME,
};

#[derive(Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateView {
    live_version: i64,
    receipt_mode: String,
    receipt_primary: i64,
    receipt_secondary: i64,
    locked: bool,
    phase: String,
    staged_version: i64,
    was_managed: bool,
    tampered: bool,
    last_ended: String,
}

fn tag_for(version: i64) -> String {
    format!("v0.3.{version}")
}

fn version_from_tag(tag: &str) -> i64 {
    tag.strip_prefix("v0.3.")
        .and_then(|s| s.parse::<i64>().ok())
        .expect("fixture tag format")
}

fn payload_for(version: i64) -> Vec<u8> {
    format!("sawyer 0.3.{version}\n").into_bytes()
}

fn version_from_live_bytes(bytes: &[u8]) -> i64 {
    let text = std::str::from_utf8(bytes).expect("utf8 fixture binary");
    text.trim()
        .strip_prefix("sawyer 0.3.")
        .and_then(|s| s.parse::<i64>().ok())
        .expect("fixture binary payload")
}

struct UpdateDriver {
    dir: TempDir,
    dest: PathBuf,
    receipt: PathBuf,
    lock: Option<InstallLock>,
    phase: String,
    staged_version: i64,
    staged_path: Option<PathBuf>,
    staged_id: Option<FileIdentity>,
    current: Option<CurrentInstall>,
    pending_stamp: Option<FileIdentity>,
    was_managed: bool,
    tampered: bool,
    last_ended: String,
    last_live_version: i64,
}

impl Default for UpdateDriver {
    fn default() -> Self {
        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("sawyer");
        let receipt = receipt_path(&dest);
        fs::write(&dest, payload_for(1)).unwrap();
        Self {
            dir,
            dest,
            receipt,
            lock: None,
            phase: "idle".into(),
            staged_version: 0,
            staged_path: None,
            staged_id: None,
            current: None,
            pending_stamp: None,
            was_managed: false,
            tampered: false,
            last_ended: "none".into(),
            last_live_version: 1,
        }
    }
}

impl UpdateDriver {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn begin_update(&mut self) {
        let lock = InstallLock::acquire(self.dir.path()).unwrap();
        let current_ver = format!("0.3.{}", self.last_live_version);
        let current = load_or_adopt(&self.dest, &self.receipt, &current_ver).unwrap();
        let next = self.last_live_version + 1;
        let staged = lock.stage_dir().join("sawyer");
        fs::write(&staged, payload_for(next)).unwrap();
        let staged_id = file_identity(&staged).unwrap();
        self.was_managed = matches!(current, CurrentInstall::Managed { .. });
        self.current = Some(current);
        self.staged_version = next;
        self.staged_path = Some(staged);
        self.staged_id = Some(staged_id);
        self.lock = Some(lock);
        self.phase = "staged".into();
    }

    fn precommit_receipt(&mut self) {
        let lock = self.lock.as_ref().unwrap();
        let current = self.current.as_ref().unwrap();
        let staged_id = self.staged_id.clone().unwrap();
        let old_record = current.old_record();
        let new_record = ReceiptRecord {
            identity: staged_id,
            tag: tag_for(self.staged_version),
            previous: Some(current.tag().to_owned()),
        };
        let pending = save_receipt(
            lock.stage_dir(),
            &self.receipt,
            &self.dest,
            &[old_record, new_record],
            current.stamp(),
        )
        .unwrap();
        self.pending_stamp = Some(pending);
        self.phase = "precommitted".into();
    }

    fn swap_binary(&mut self) {
        let staged = self.staged_path.take().unwrap();
        fs::rename(&staged, &self.dest).unwrap();
        self.last_live_version = self.staged_version;
        self.phase = "swapped".into();
    }

    fn swap_fails(&mut self) {
        let lock = self.lock.as_ref().unwrap();
        let current = self.current.take().unwrap();
        let pending = self.pending_stamp.take().unwrap();
        if current.stamp().is_some() {
            save_receipt(
                lock.stage_dir(),
                &self.receipt,
                &self.dest,
                &[current.old_record()],
                Some(&pending),
            )
            .unwrap();
        } else if file_identity(&self.receipt).ok().as_ref() == Some(&pending) {
            fs::remove_file(&self.receipt).unwrap();
        }
        self.staged_path = None;
        self.staged_id = None;
        self.staged_version = 0;
        self.lock = None;
        self.phase = "idle".into();
        self.last_ended = "swap_failed".into();
    }

    fn finalize_receipt(&mut self) {
        let lock = self.lock.as_ref().unwrap();
        let current = self.current.take().unwrap();
        let staged_id = self.staged_id.take().unwrap();
        let pending = self.pending_stamp.take().unwrap();
        let new_record = ReceiptRecord {
            identity: staged_id,
            tag: tag_for(self.last_live_version),
            previous: Some(current.tag().to_owned()),
        };
        save_receipt(
            lock.stage_dir(),
            &self.receipt,
            &self.dest,
            &[new_record],
            Some(&pending),
        )
        .unwrap();
        self.staged_version = 0;
        self.was_managed = true;
        self.lock = None;
        self.phase = "idle".into();
        self.last_ended = "finalized".into();
    }

    fn crash(&mut self) {
        // Drop lock and staged artifacts as if the process died and the stale lock was cleared.
        self.lock = None;
        self.staged_path = None;
        self.staged_id = None;
        self.current = None;
        self.pending_stamp = None;
        self.staged_version = 0;
        self.phase = "idle".into();
        self.last_ended = "crashed".into();
    }

    fn tamper_binary(&mut self) {
        fs::write(&self.dest, b"externally tampered binary\n").unwrap();
        let current_ver = format!("0.3.{}", self.last_live_version);
        assert!(
            load_or_adopt(&self.dest, &self.receipt, &current_ver).is_err(),
            "tampered managed binary must be refused"
        );
        self.tampered = true;
    }

    fn snapshot(&self) -> UpdateView {
        let live_version = if self.tampered {
            self.last_live_version
        } else {
            version_from_live_bytes(&fs::read(&self.dest).unwrap())
        };
        let (receipt_mode, receipt_primary, receipt_secondary) = if !self.receipt.exists() {
            ("none".into(), 0, 0)
        } else {
            let parsed: Receipt =
                serde_json::from_slice(&fs::read(&self.receipt).unwrap()).unwrap();
            match parsed.records.as_slice() {
                [only] => ("single".into(), version_from_tag(&only.tag), 0),
                [first, second] => (
                    "dual".into(),
                    version_from_tag(&first.tag),
                    version_from_tag(&second.tag),
                ),
                other => panic!("unexpected receipt record count: {}", other.len()),
            }
        };
        UpdateView {
            live_version,
            receipt_mode,
            receipt_primary,
            receipt_secondary,
            locked: self.dir.path().join(LOCK_NAME).exists(),
            phase: self.phase.clone(),
            staged_version: self.staged_version,
            was_managed: self.was_managed,
            tampered: self.tampered,
            last_ended: self.last_ended.clone(),
        }
    }
}

impl State<UpdateDriver> for UpdateView {
    fn from_driver(driver: &UpdateDriver) -> Result<Self> {
        Ok(driver.snapshot())
    }
}

impl Driver for UpdateDriver {
    type State = UpdateView;

    fn config() -> Config {
        Config {
            state: &["self_update_fixed::self_update_protocol::k"],
            nondet: &[],
        }
    }

    fn step(&mut self, step: &Step) -> Result {
        match step.action_taken.as_str() {
            "init" => self.reset(),
            "BeginUpdate" => self.begin_update(),
            "PrecommitReceipt" => self.precommit_receipt(),
            "SwapBinary" => self.swap_binary(),
            "SwapFails" => self.swap_fails(),
            "FinalizeReceipt" => self.finalize_receipt(),
            "Crash" => self.crash(),
            "TamperBinary" => self.tamper_binary(),
            other => panic!("unexpected self_update action: {other}"),
        }
        Ok(())
    }
}

#[test]
#[ignore = "needs the quint CLI; run by ci.yml"]
#[quint_run(
    spec = "../../specs/agent-runtime/self_update.qnt",
    main = "self_update_fixed",
    max_samples = 128,
    max_steps = 25,
    seed = "0x51a7"
)]
fn quint_self_update() -> UpdateDriver {
    UpdateDriver::default()
}
