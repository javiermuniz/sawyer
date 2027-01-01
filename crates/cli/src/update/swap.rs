//! Two-phase receipt commit and atomic binary replacement across Unix and Windows.

use std::fs;
use std::path::Path;

use super::receipt::{
    file_identity, save_receipt, CurrentInstall, FileIdentity, InstallLock, ReceiptRecord,
};

#[cfg(any(windows, test))]
const OLD_BINARY_PREFIX: &str = ".sawyer-old-";
#[cfg(any(windows, test))]
const OLD_BINARY_SUFFIX: &str = ".exe";
/// Names the one backup that a Windows update moved aside, with its SHA-256.
#[cfg(any(windows, test))]
pub(crate) const BACKUP_RECORD_NAME: &str = ".sawyer-update-backup.json";
#[cfg(any(windows, test))]
const MAX_BACKUP_RECORD_SIZE: u64 = 1024;

#[cfg(any(windows, test))]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupRecord {
    backup: String,
    sha256: String,
}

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
    let swap_result = swap_files(staged, dest, lock.stage_dir(), &current.identity().2);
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
fn swap_files(
    staged: &Path,
    dest: &Path,
    _stage_dir: &Path,
    _old_sha256: &str,
) -> Result<(), String> {
    fs::rename(staged, dest).map_err(|err| format!("Could not replace {}: {err}", dest.display()))
}

#[cfg(windows)]
fn swap_files(
    staged: &Path,
    dest: &Path,
    stage_dir: &Path,
    old_sha256: &str,
) -> Result<(), String> {
    move_aside_swap(staged, dest, stage_dir, old_sha256)
}

/// Replace a running Windows executable. Windows cannot overwrite a running image,
/// so move it aside in the same directory, then move the new file into place.
///
/// The backup name is recorded before the first rename. If the process stops between
/// the two renames, the record identifies the file to rename back to `dest`.
#[cfg(any(windows, test))]
fn move_aside_swap(
    staged: &Path,
    dest: &Path,
    stage_dir: &Path,
    old_sha256: &str,
) -> Result<(), String> {
    let dir = dest
        .parent()
        .ok_or_else(|| "Invalid installation path.".to_owned())?;
    // Remove the backup of an earlier update first. Keep one record only.
    cleanup_recorded_backup(dir, dest);
    let record = dir.join(BACKUP_RECORD_NAME);
    if fs::symlink_metadata(&record).is_ok() {
        return Err(format!(
            "An earlier update left a backup that Sawyer could not remove. Inspect {}. No files changed.",
            record.display()
        ));
    }
    let backup_name = format!(
        "{OLD_BINARY_PREFIX}{}-{}{OLD_BINARY_SUFFIX}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let backup = dir.join(&backup_name);
    let payload = serde_json::to_vec(&BackupRecord {
        backup: backup_name,
        sha256: old_sha256.to_owned(),
    })
    .map_err(|err| format!("Could not encode backup record: {err}"))?;
    let staged_record = stage_dir.join(format!("backup-{}", uuid::Uuid::new_v4()));
    // Sync through the writable handle: Windows refuses to flush a read-only handle.
    // Close the handle before the rename.
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged_record)
        .and_then(|mut file| {
            use std::io::Write;
            file.write_all(&payload)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&staged_record, &record))
        .map_err(|err| format!("Could not record the backup name: {err}"))?;

    if let Err(err) = fs::rename(dest, &backup) {
        let _ = fs::remove_file(&record);
        return Err(format!("Could not move current executable aside: {err}"));
    }
    if let Err(err) = fs::rename(staged, dest) {
        return match fs::rename(&backup, dest) {
            Ok(()) => {
                let _ = fs::remove_file(&record);
                Err(format!("Could not move new executable into place: {err}"))
            }
            // Keep the record. It names the only copy of the executable.
            Err(restore) => Err(format!(
                "Could not move new executable into place: {err}. Could not restore the previous executable: {restore}. Rename {} to {} to recover.",
                backup.display(),
                dest.display()
            )),
        };
    }
    // A running image cannot be deleted. In that case the next start removes it.
    if fs::remove_file(&backup).is_ok() {
        let _ = fs::remove_file(&record);
    }
    Ok(())
}

/// Remove the recorded backup of an earlier Windows update when Sawyer starts.
///
/// Act only for the standalone executable itself. Another build in the same
/// directory must not treat its own path as the live executable. Hold the install
/// lock, because an update publishes the record before it moves the executable
/// aside. If an installer or an update holds the lock, skip the cleanup.
#[cfg(any(windows, test))]
pub(crate) fn cleanup_recorded_backup_at_start(exe: &Path, standalone_dest: &Path) {
    if !super::detect::paths_match_unfollowed(exe, standalone_dest) {
        return;
    }
    let Some(dir) = standalone_dest.parent() else {
        return;
    };
    if fs::symlink_metadata(dir.join(BACKUP_RECORD_NAME)).is_err() {
        return;
    }
    let Ok(_lock) = InstallLock::acquire(dir) else {
        return;
    };
    cleanup_recorded_backup(dir, standalone_dest);
}

/// Remove the one backup that an earlier Windows update recorded in `dir`.
/// The caller must hold the install lock of `dir`.
///
/// Delete only the file that the record names, and only when its SHA-256 matches
/// and `dest` exists. Never delete by name pattern: a user can keep manual backups.
#[cfg(any(windows, test))]
fn cleanup_recorded_backup(dir: &Path, dest: &Path) {
    let record_path = dir.join(BACKUP_RECORD_NAME);
    let Ok(meta) = fs::symlink_metadata(&record_path) else {
        return;
    };
    if !meta.file_type().is_file() || meta.len() > MAX_BACKUP_RECORD_SIZE {
        return;
    }
    let Some(record) = fs::read(&record_path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<BackupRecord>(&raw).ok())
    else {
        return;
    };
    let name = record.backup.as_str();
    if !name.starts_with(OLD_BINARY_PREFIX)
        || !name.ends_with(OLD_BINARY_SUFFIX)
        || name.contains(['/', '\\', ':'])
    {
        return;
    }
    // Without a live executable, the backup can be the only copy. Keep it.
    if !fs::symlink_metadata(dest).is_ok_and(|meta| meta.file_type().is_file()) {
        return;
    }
    let backup = dir.join(name);
    match fs::symlink_metadata(&backup) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let _ = fs::remove_file(&record_path);
        }
        Ok(meta) if meta.file_type().is_file() => {
            let recorded = super::receipt::sha256_file(&backup).ok().as_deref()
                == Some(record.sha256.as_str());
            if recorded && fs::remove_file(&backup).is_ok() {
                let _ = fs::remove_file(&record_path);
            }
        }
        _ => {}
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

    fn sha(path: &Path) -> String {
        crate::update::receipt::sha256_file(path).unwrap()
    }

    #[test]
    fn move_aside_swap_replaces_and_removes_only_its_backup() {
        let dir = TempDir::new().unwrap();
        let stage = TempDir::new().unwrap();
        let dest = dir.path().join("sawyer.exe");
        let manual = dir.path().join(".sawyer-old-manual.exe");
        let staged = stage.path().join("sawyer.exe");
        fs::write(&dest, b"old").unwrap();
        fs::write(&manual, b"user backup").unwrap();
        fs::write(&staged, b"new").unwrap();
        let old_sha = sha(&dest);

        move_aside_swap(&staged, &dest, stage.path(), &old_sha).unwrap();

        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert_eq!(fs::read(&manual).unwrap(), b"user backup");
        assert!(!dir.path().join(BACKUP_RECORD_NAME).exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn move_aside_swap_restores_the_executable_when_the_new_file_is_missing() {
        let dir = TempDir::new().unwrap();
        let stage = TempDir::new().unwrap();
        let dest = dir.path().join("sawyer.exe");
        fs::write(&dest, b"old").unwrap();
        let old_sha = sha(&dest);

        let err = move_aside_swap(
            &stage.path().join("absent.exe"),
            &dest,
            stage.path(),
            &old_sha,
        )
        .unwrap_err();

        assert!(
            err.contains("Could not move new executable into place"),
            "{err}"
        );
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn cleanup_removes_only_the_recorded_backup_with_a_matching_hash() {
        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("sawyer.exe");
        let recorded = dir.path().join(".sawyer-old-1-abc.exe");
        let manual = dir.path().join(".sawyer-old-2-def.exe");
        let record = dir.path().join(BACKUP_RECORD_NAME);
        fs::write(&recorded, b"old").unwrap();
        fs::write(&manual, b"user backup").unwrap();
        let write_record = |sha256: &str| {
            let body = serde_json::json!({ "backup": ".sawyer-old-1-abc.exe", "sha256": sha256 });
            fs::write(&record, body.to_string()).unwrap();
        };

        // No live executable: the backup can be the only copy.
        write_record(&sha(&recorded));
        cleanup_recorded_backup(dir.path(), &dest);
        assert!(recorded.exists() && record.exists());

        // Hash mismatch: the file is not the one that the update moved aside.
        fs::write(&dest, b"new").unwrap();
        write_record(&"0".repeat(64));
        cleanup_recorded_backup(dir.path(), &dest);
        assert!(recorded.exists() && record.exists());

        write_record(&sha(&recorded));
        cleanup_recorded_backup(dir.path(), &dest);
        assert!(!recorded.exists() && !record.exists());
        assert!(manual.exists() && dest.exists());

        // Without a record, a file with the backup name pattern stays.
        cleanup_recorded_backup(dir.path(), &dest);
        assert!(manual.exists());
    }

    /// State after an update: a live executable, its recorded backup, and the record.
    fn recorded_backup(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let dest = dir.join("sawyer.exe");
        let backup = dir.join(".sawyer-old-1-abc.exe");
        let record = dir.join(BACKUP_RECORD_NAME);
        fs::write(&dest, b"new").unwrap();
        fs::write(&backup, b"old").unwrap();
        let body = serde_json::json!({ "backup": ".sawyer-old-1-abc.exe", "sha256": sha(&backup) });
        fs::write(&record, body.to_string()).unwrap();
        (dest, backup, record)
    }

    #[test]
    fn start_cleanup_ignores_another_executable_in_the_same_directory() {
        let dir = TempDir::new().unwrap();
        let (dest, backup, record) = recorded_backup(dir.path());
        // An interrupted swap left no `sawyer.exe`. A development build starts beside it.
        fs::remove_file(&dest).unwrap();
        let other = dir.path().join("sawyer-dev.exe");
        fs::write(&other, b"dev").unwrap();

        cleanup_recorded_backup_at_start(&other, &dest);

        assert!(backup.exists() && record.exists());
        assert!(!dir.path().join(crate::update::receipt::LOCK_NAME).exists());
    }

    #[test]
    fn start_cleanup_waits_while_an_update_holds_the_lock() {
        let dir = TempDir::new().unwrap();
        let (dest, backup, record) = recorded_backup(dir.path());

        // An update published its record and has not moved the executable aside yet.
        let lock = InstallLock::acquire(dir.path()).unwrap();
        fs::remove_file(&backup).unwrap();
        cleanup_recorded_backup_at_start(&dest, &dest);
        assert!(record.exists());
        fs::write(&backup, b"old").unwrap();
        cleanup_recorded_backup_at_start(&dest, &dest);
        assert!(backup.exists() && record.exists());
        drop(lock);

        cleanup_recorded_backup_at_start(&dest, &dest);
        assert!(!backup.exists() && !record.exists());
        assert!(dest.exists());
        assert!(!dir.path().join(crate::update::receipt::LOCK_NAME).exists());
    }
}
