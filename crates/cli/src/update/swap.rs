//! Two-phase receipt commit and atomic binary replacement across Unix and Windows.

use std::fs;
use std::path::Path;

use super::receipt::{
    file_identity, save_receipt, CurrentInstall, FileIdentity, InstallLock, ReceiptRecord,
};

const OLD_BINARY_PREFIX: &str = ".sawyer-old-";
const OLD_BINARY_SUFFIX: &str = ".exe";

/// Replace `dest` with `staged` using the two-phase receipt protocol from `installers/install.py`.
pub(crate) fn replace_binary(
    lock: &InstallLock,
    dest: &Path,
    receipt: &Path,
    staged: &Path,
    current: &CurrentInstall,
    new_tag: &str,
) -> Result<FileIdentity, String> {
    let staged_id = file_identity(staged)?;
    if file_identity(dest)? != *current.identity() {
        return Err(
            "Installed binary changed while staging the update. Retry `sawyer update`.".into(),
        );
    }
    let old_record = current.old_record();
    let new_record = ReceiptRecord {
        identity: staged_id.clone(),
        tag: new_tag.to_owned(),
        previous: Some(current.tag().to_owned()),
    };

    // Phase 1: record both old and new identities so a crash mid-swap remains recoverable.
    let pending_stamp = save_receipt(
        lock.stage_dir(),
        receipt,
        dest,
        &[old_record.clone(), new_record.clone()],
        current.stamp(),
    )?;

    // Phase 2: swap the binary into place.
    let swap_result = swap_files(staged, dest);
    if let Err(err) = swap_result {
        // Restore the pre-swap receipt state on failure.
        if current.stamp().is_some() {
            let _ = save_receipt(
                lock.stage_dir(),
                receipt,
                dest,
                &[old_record],
                Some(&pending_stamp),
            );
        } else if file_identity(receipt).ok().as_ref() == Some(&pending_stamp) {
            let _ = fs::remove_file(receipt);
        }
        return Err(err);
    }

    // Phase 3: narrow the receipt to the newly installed binary.
    save_receipt(
        lock.stage_dir(),
        receipt,
        dest,
        &[new_record],
        Some(&pending_stamp),
    )?;
    if file_identity(dest)? != staged_id {
        return Err("Installed binary changed immediately after replacement.".into());
    }
    Ok(staged_id)
}

#[cfg(unix)]
fn swap_files(staged: &Path, dest: &Path) -> Result<(), String> {
    fs::rename(staged, dest).map_err(|err| format!("Could not replace {}: {err}", dest.display()))
}

#[cfg(windows)]
fn swap_files(staged: &Path, dest: &Path) -> Result<(), String> {
    let backup = dest.with_file_name(format!(
        "{OLD_BINARY_PREFIX}{}-{}{OLD_BINARY_SUFFIX}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    // Windows permits renaming a running executable within the same directory.
    fs::rename(dest, &backup)
        .map_err(|err| format!("Could not move current executable aside: {err}"))?;
    if let Err(err) = fs::rename(staged, dest) {
        let _ = fs::rename(&backup, dest);
        return Err(format!("Could not move new executable into place: {err}"));
    }
    // Best-effort cleanup; if locked by this running process, the next run removes it.
    let _ = fs::remove_file(&backup);
    Ok(())
}

/// Remove leftover `.sawyer-old-*.exe` files from previous Windows self-updates.
pub(crate) fn cleanup_stale_binaries_in(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(OLD_BINARY_PREFIX) || !name.ends_with(OLD_BINARY_SUFFIX) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_file() {
            let _ = fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::receipt::{load_or_adopt, receipt_path};
    use tempfile::TempDir;

    #[test]
    fn swaps_adopted_and_managed_binaries_and_updates_receipt() {
        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("sawyer");
        let receipt = receipt_path(&dest);
        fs::write(&dest, b"v0.3.0 payload").unwrap();

        // First update adopts a receiptless quick install.
        let lock = InstallLock::acquire(dir.path()).unwrap();
        let current = load_or_adopt(&dest, &receipt, "0.3.0").unwrap();
        let staged = lock.stage_dir().join("sawyer");
        fs::write(&staged, b"v0.3.1 payload").unwrap();
        let new_id = replace_binary(&lock, &dest, &receipt, &staged, &current, "v0.3.1").unwrap();
        drop(lock);

        assert_eq!(fs::read(&dest).unwrap(), b"v0.3.1 payload");
        let loaded = load_or_adopt(&dest, &receipt, "0.3.1").unwrap();
        match loaded {
            CurrentInstall::Managed { record, .. } => {
                assert_eq!(record.tag, "v0.3.1");
                assert_eq!(record.previous.as_deref(), Some("v0.3.0"));
                assert_eq!(record.identity, new_id);
            }
            other => panic!("expected managed receipt, got {other:?}"),
        }

        // Second update advances from v0.3.1 to v0.3.2.
        let lock = InstallLock::acquire(dir.path()).unwrap();
        let current = load_or_adopt(&dest, &receipt, "0.3.1").unwrap();
        let staged = lock.stage_dir().join("sawyer");
        fs::write(&staged, b"v0.3.2 payload").unwrap();
        replace_binary(&lock, &dest, &receipt, &staged, &current, "v0.3.2").unwrap();
        drop(lock);

        assert_eq!(fs::read(&dest).unwrap(), b"v0.3.2 payload");
        let loaded = load_or_adopt(&dest, &receipt, "0.3.2").unwrap();
        assert_eq!(loaded.tag(), "v0.3.2");
    }

    #[test]
    fn cleans_up_stale_windows_backup_binaries_only() {
        let dir = TempDir::new().unwrap();
        let stale = dir.path().join(".sawyer-old-1234-abc.exe");
        let keep = dir.path().join("sawyer.exe");
        fs::write(&stale, b"old").unwrap();
        fs::write(&keep, b"live").unwrap();
        cleanup_stale_binaries_in(dir.path());
        assert!(!stale.exists());
        assert!(keep.exists());
    }
}
