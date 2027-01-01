//! Install lock and `.sawyer-install.json` receipt compatible with `installers/install.py`.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use super::detect;

pub(crate) const OWNER: &str = "javiermuniz/sawyer:standalone:1";
pub(crate) const RECEIPT_NAME: &str = ".sawyer-install.json";
pub(crate) const LOCK_NAME: &str = ".sawyer-install.lock";
pub(crate) const MAX_BINARY_SIZE: u64 = 512 * 1024 * 1024;
const MAX_RECEIPT_SIZE: u64 = 4096;

const REFUSE: &str = "Not an owned standalone file. Use the original application or package manager. Leave unknown files in place.";

/// File identity matching `installers/install.py`: `[st_dev, st_ino, sha256]`.
pub(crate) type FileIdentity = (u64, u64, String);

/// Persisted standalone receipt compatible with `installers/install.py`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub(crate) owner: String,
    pub(crate) path: String,
    pub(crate) records: Vec<ReceiptRecord>,
}

/// One installed version record in `.sawyer-install.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReceiptRecord {
    pub(crate) identity: FileIdentity,
    pub(crate) tag: String,
    pub(crate) previous: Option<String>,
}

/// Validated current state of the standalone binary before replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CurrentInstall {
    Managed {
        record: ReceiptRecord,
        stamp: FileIdentity,
    },
    AdoptedQuickInstall {
        identity: FileIdentity,
        tag: String,
    },
}

impl CurrentInstall {
    pub(crate) fn tag(&self) -> &str {
        match self {
            Self::Managed { record, .. } => &record.tag,
            Self::AdoptedQuickInstall { tag, .. } => tag,
        }
    }

    pub(crate) fn identity(&self) -> &FileIdentity {
        match self {
            Self::Managed { record, .. } => &record.identity,
            Self::AdoptedQuickInstall { identity, .. } => identity,
        }
    }

    pub(crate) fn old_record(&self) -> ReceiptRecord {
        match self {
            Self::Managed { record, .. } => record.clone(),
            Self::AdoptedQuickInstall { identity, tag } => ReceiptRecord {
                identity: identity.clone(),
                tag: tag.clone(),
                previous: None,
            },
        }
    }

    pub(crate) fn stamp(&self) -> Option<&FileIdentity> {
        match self {
            Self::Managed { stamp, .. } => Some(stamp),
            Self::AdoptedQuickInstall { .. } => None,
        }
    }
}

/// Exclusive lock directory `.sawyer-install.lock` with a private staging folder inside it.
pub(crate) struct InstallLock {
    lock_dir: PathBuf,
    stage: Option<TempDir>,
}

impl InstallLock {
    /// Acquire `.sawyer-install.lock` in `parent` without overwriting an existing lock.
    pub(crate) fn acquire(parent: &Path) -> Result<Self, String> {
        let lock_dir = parent.join(LOCK_NAME);
        fs::create_dir(&lock_dir).map_err(|err| {
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                format!("Installer busy or stale lock: {}", lock_dir.display())
            } else {
                format!("Could not create lock {}: {err}", lock_dir.display())
            }
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(err) = fs::set_permissions(&lock_dir, fs::Permissions::from_mode(0o700)) {
                let _ = fs::remove_dir(&lock_dir);
                return Err(format!(
                    "Could not set permissions on {}: {err}",
                    lock_dir.display()
                ));
            }
        }
        let stage = match TempDir::new_in(&lock_dir) {
            Ok(dir) => dir,
            Err(err) => {
                let _ = fs::remove_dir(&lock_dir);
                return Err(format!(
                    "Could not create staging directory in {}: {err}",
                    lock_dir.display()
                ));
            }
        };
        Ok(Self {
            lock_dir,
            stage: Some(stage),
        })
    }

    pub(crate) fn stage_dir(&self) -> &Path {
        // `stage` is always `Some` until `Drop`.
        self.stage
            .as_ref()
            .map(TempDir::path)
            .unwrap_or(self.lock_dir.as_path())
    }
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        // Drop `TempDir` before removing the parent lock directory.
        drop(self.stage.take());
        let _ = fs::remove_dir(&self.lock_dir);
    }
}

pub(crate) fn receipt_path(dest: &Path) -> PathBuf {
    dest.with_file_name(RECEIPT_NAME)
}

/// Compute lowercase hex SHA-256 for a file.
pub(crate) fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|err| format!("Could not read {}: {err}", path.display()))?;
    let mut ctx = Context::new(&SHA256);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| format!("Could not read {}: {err}", path.display()))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(hex_encode(ctx.finish().as_ref()))
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Validate a regular single-link file and compute `[dev, ino, sha256]`.
pub(crate) fn file_identity(path: &Path) -> Result<FileIdentity, String> {
    file_identity_with_limit(path, MAX_BINARY_SIZE)
}

fn file_identity_with_limit(path: &Path, max_size: u64) -> Result<FileIdentity, String> {
    let meta = fs::symlink_metadata(path).map_err(|_| REFUSE.to_owned())?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > max_size {
        return Err(REFUSE.to_owned());
    }
    let (dev, ino) = platform_file_id(path, &meta)?;
    if ino == 0 {
        return Err(REFUSE.to_owned());
    }
    let digest = sha256_file(path)?;
    Ok((dev, ino, digest))
}

#[cfg(unix)]
fn platform_file_id(_path: &Path, meta: &fs::Metadata) -> Result<(u64, u64), String> {
    use std::os::unix::fs::MetadataExt;
    let euid = unsafe { libc::geteuid() };
    if meta.nlink() != 1 || meta.uid() != euid || (meta.mode() & 0o022) != 0 {
        return Err(REFUSE.to_owned());
    }
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn platform_file_id(path: &Path, meta: &fs::Metadata) -> Result<(u64, u64), String> {
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(REFUSE.to_owned());
    }
    let file = File::open(path).map_err(|_| REFUSE.to_owned())?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    if ok == 0 || info.nNumberOfLinks != 1 {
        return Err(REFUSE.to_owned());
    }
    let dev = u64::from(info.dwVolumeSerialNumber);
    let ino = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((dev, ino))
}

fn path_exists_unfollowed(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Load `.sawyer-install.json`, or adopt a receiptless quick install at `dest`.
pub(crate) fn load_or_adopt(
    dest: &Path,
    receipt: &Path,
    current_version: &str,
) -> Result<CurrentInstall, String> {
    if !path_exists_unfollowed(receipt) {
        let identity = file_identity(dest)?;
        detect::parse_stable_version(current_version).map_err(|_| {
            format!(
                "Cannot adopt non-stable version {current_version}. Use the original installer."
            )
        })?;
        return Ok(CurrentInstall::AdoptedQuickInstall {
            identity,
            tag: format!("v{current_version}"),
        });
    }
    let stamp = file_identity_with_limit(receipt, MAX_RECEIPT_SIZE)?;
    let raw = fs::read(receipt).map_err(|_| REFUSE.to_owned())?;
    let parsed: Receipt = serde_json::from_slice(&raw).map_err(|_| REFUSE.to_owned())?;
    if parsed.owner != OWNER
        || parsed.path != dest.to_string_lossy()
        || !path_exists_unfollowed(dest)
        || parsed.records.is_empty()
        || parsed.records.len() > 2
    {
        return Err(REFUSE.to_owned());
    }
    let actual = file_identity(dest)?;
    let mut matches = parsed
        .records
        .into_iter()
        .filter(|record| record.identity == actual);
    let record = matches.next().ok_or_else(|| REFUSE.to_owned())?;
    if matches.next().is_some() {
        return Err(REFUSE.to_owned());
    }
    detect::parse_stable_tag(&record.tag).map_err(|_| REFUSE.to_owned())?;
    if let Some(prev) = &record.previous {
        detect::parse_stable_tag(prev).map_err(|_| REFUSE.to_owned())?;
    }
    Ok(CurrentInstall::Managed { record, stamp })
}

/// Write `.sawyer-install.json` atomically using a staged file inside `stage_dir`.
pub(crate) fn save_receipt(
    stage_dir: &Path,
    receipt: &Path,
    dest: &Path,
    records: &[ReceiptRecord],
    expected_stamp: Option<&FileIdentity>,
) -> Result<FileIdentity, String> {
    let staged = stage_dir.join(format!("receipt-{}", uuid::Uuid::new_v4()));
    let payload = Receipt {
        owner: OWNER.to_owned(),
        path: dest.to_string_lossy().into_owned(),
        records: records.to_vec(),
    };
    let bytes = serde_json::to_vec(&payload)
        .map_err(|err| format!("Could not encode install receipt: {err}"))?;
    {
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .map_err(|err| format!("Could not stage receipt: {err}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&staged, fs::Permissions::from_mode(0o600))
                .map_err(|err| format!("Could not set receipt permissions: {err}"))?;
        }
        out.write_all(&bytes)
            .map_err(|err| format!("Could not write staged receipt: {err}"))?;
        out.sync_all()
            .map_err(|err| format!("Could not sync staged receipt: {err}"))?;
    }
    if let Some(stamp) = expected_stamp {
        if file_identity_with_limit(receipt, MAX_RECEIPT_SIZE)? != *stamp {
            let _ = fs::remove_file(&staged);
            return Err(REFUSE.to_owned());
        }
        fs::rename(&staged, receipt)
            .map_err(|err| format!("Could not replace {}: {err}", receipt.display()))?;
    } else {
        // Hard-link avoids clobbering a receipt created concurrently.
        fs::hard_link(&staged, receipt)
            .map_err(|err| format!("Could not create {}: {err}", receipt.display()))?;
        let _ = fs::remove_file(&staged);
    }
    file_identity_with_limit(receipt, MAX_RECEIPT_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adopts_quick_install_and_recovers_two_record_receipt() {
        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("sawyer");
        let receipt = receipt_path(&dest);
        fs::write(&dest, b"v0.3.0 binary").unwrap();

        let adopted = load_or_adopt(&dest, &receipt, "0.3.0").unwrap();
        assert!(matches!(
            adopted,
            CurrentInstall::AdoptedQuickInstall { .. }
        ));
        assert_eq!(adopted.tag(), "v0.3.0");

        let lock = InstallLock::acquire(dir.path()).unwrap();
        let old = adopted.old_record();
        let fake_new = ReceiptRecord {
            identity: (1, 999_999, "a".repeat(64)),
            tag: "v0.3.1".into(),
            previous: Some("v0.3.0".into()),
        };
        let stamp = save_receipt(
            lock.stage_dir(),
            &receipt,
            &dest,
            &[old.clone(), fake_new],
            None,
        )
        .unwrap();

        // Two-record receipt selects the live file's matching record.
        let recovered = load_or_adopt(&dest, &receipt, "0.3.0").unwrap();
        assert_eq!(recovered, CurrentInstall::Managed { record: old, stamp });

        // Concurrent lock acquisition fails while lock is held.
        assert!(InstallLock::acquire(dir.path()).is_err());
        drop(lock);
        assert!(!dir.path().join(LOCK_NAME).exists());
    }

    #[test]
    fn refuses_modified_binary_when_receipt_exists() {
        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("sawyer");
        let receipt = receipt_path(&dest);
        fs::write(&dest, b"original").unwrap();
        let id = file_identity(&dest).unwrap();
        let lock = InstallLock::acquire(dir.path()).unwrap();
        let rec = ReceiptRecord {
            identity: id,
            tag: "v0.3.0".into(),
            previous: None,
        };
        save_receipt(lock.stage_dir(), &receipt, &dest, &[rec], None).unwrap();
        drop(lock);

        fs::write(&dest, b"tampered").unwrap();
        assert!(load_or_adopt(&dest, &receipt, "0.3.0").is_err());
    }
}
