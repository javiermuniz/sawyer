//! Native self-update (`sawyer update` and `sawyer update --check`).

pub(crate) mod cache;
pub(crate) mod detect;
pub(crate) mod fetch;
pub(crate) mod receipt;
pub(crate) mod swap;
#[cfg(test)]
mod trace;
pub(crate) mod unpack;
pub(crate) mod verify;

use std::path::{Path, PathBuf};
use std::time::Duration;

use detect::{InstallChannel, TARGET_WINDOWS_X64};
use fetch::UpdateSources;
use receipt::{receipt_path, InstallLock};
use verify::{BinaryVerifier, ProductionVerifier};

const USAGE: &str = "\
Usage:
    sawyer update          Update Sawyer to the latest stable release
    sawyer update --check  Check if a newer stable release is available";

const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Run `sawyer update` or `sawyer update --check`.
pub(crate) async fn command(args: &[&str]) -> Result<(), String> {
    let check_only = match args {
        ["update"] => false,
        ["update", "--check"] => true,
        ["update", "--help" | "-h"] => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => {
            return Err(format!("Unknown arguments for `sawyer update`.\n{USAGE}"));
        }
    };

    let channel = detect::current_channel()?;
    if let Some(refusal) = channel.refusal_message() {
        return Err(refusal);
    }
    let InstallChannel::Standalone { dest } = channel else {
        return Err("Not a standalone installation. No files changed.".into());
    };
    let (root, _) = detect::standalone_root_and_dest()?;
    detect::validate_parent_dirs(&dest, &root)?;

    let target = detect::current_target()?;
    let sources = UpdateSources::production();
    let config_dir = crate::config::paths::user_config_dir();
    let outcome = run_update_with(
        &dest,
        env!("CARGO_PKG_VERSION"),
        target,
        check_only,
        &sources,
        &ProductionVerifier,
        config_dir.as_deref(),
    )
    .await?;

    print_outcome(&outcome);
    Ok(())
}

/// Outcome of a `sawyer update` or `sawyer update --check` invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpdateOutcome {
    UpToDate {
        current_tag: String,
    },
    Available {
        current_tag: String,
        latest_tag: String,
        notes_url: String,
    },
    Updated {
        previous_tag: String,
        new_tag: String,
        dest: PathBuf,
        notes_url: String,
        schema_notice: bool,
    },
}

fn print_outcome(outcome: &UpdateOutcome) {
    match outcome {
        UpdateOutcome::UpToDate { current_tag } => {
            println!("Sawyer {current_tag} is already up to date.");
        }
        UpdateOutcome::Available {
            current_tag,
            latest_tag,
            notes_url,
        } => {
            println!("Update available: {current_tag} -> {latest_tag}");
            println!("Run `sawyer update` to install. Release notes: {notes_url}");
        }
        UpdateOutcome::Updated {
            previous_tag,
            new_tag,
            dest,
            notes_url,
            schema_notice,
        } => {
            println!(
                "Updated Sawyer {previous_tag} -> {new_tag} at {}",
                dest.display()
            );
            println!("Release notes: {notes_url}");
            if *schema_notice {
                println!(
                    "Note: session upgrades are one-way. Existing sessions in ~/.sawyer/sessions were not modified."
                );
            }
        }
    }
}

/// Execute the full check or update workflow against `dest` and `sources`.
pub(crate) async fn run_update_with(
    dest: &Path,
    current_version: &str,
    target: &str,
    check_only: bool,
    sources: &UpdateSources,
    verifier: &dyn BinaryVerifier,
    config_dir: Option<&Path>,
) -> Result<UpdateOutcome, String> {
    let current_tuple = detect::parse_stable_version(current_version)?;
    let current_tag = format!("v{current_version}");

    let metadata = fetch::fetch_metadata(sources, CHECK_TIMEOUT).await?;
    let latest_tuple = metadata.validate()?;
    if let Some(dir) = config_dir {
        cache::write_cache(dir, cache::now_unix_secs(), &metadata.tag);
    }

    if latest_tuple <= current_tuple {
        return Ok(UpdateOutcome::UpToDate { current_tag });
    }
    if check_only {
        return Ok(UpdateOutcome::Available {
            current_tag,
            latest_tag: metadata.tag,
            notes_url: metadata.notes_url,
        });
    }

    let parent = dest
        .parent()
        .ok_or_else(|| "Invalid installation path.".to_owned())?;
    let receipt = receipt_path(dest);
    let lock = InstallLock::acquire(parent)?;
    let current = receipt::load_or_adopt(dest, &receipt, current_version)?;
    let installed_tuple = detect::parse_stable_tag(current.tag())?;
    if latest_tuple <= installed_tuple {
        return Ok(UpdateOutcome::UpToDate {
            current_tag: current.tag().to_owned(),
        });
    }

    let asset = metadata.asset_for(target)?;
    let archive_path = lock.stage_dir().join(&asset.name);
    fetch::download_archive(sources, &metadata.tag, asset, &archive_path).await?;

    let bin_name = if target == TARGET_WINDOWS_X64 {
        "sawyer.exe"
    } else {
        "sawyer"
    };
    let staged_binary = lock.stage_dir().join(bin_name);
    if target == TARGET_WINDOWS_X64 {
        unpack::extract_zip(&archive_path, &staged_binary, bin_name)?;
    } else {
        unpack::extract_tar_gz(&archive_path, &staged_binary, bin_name)?;
    }

    verifier.verify(
        &staged_binary,
        &archive_path,
        target,
        &metadata.tag,
        &metadata.windows_publisher_sha256,
    )?;

    let previous_tag = current.tag().to_owned();
    swap::replace_binary(
        &lock,
        dest,
        &receipt,
        &staged_binary,
        &current,
        &metadata.tag,
    )?;

    let schema_notice = latest_tuple.0 != installed_tuple.0 || latest_tuple.1 != installed_tuple.1;
    Ok(UpdateOutcome::Updated {
        previous_tag,
        new_tag: metadata.tag,
        dest: dest.to_path_buf(),
        notes_url: metadata.notes_url,
        schema_notice,
    })
}

/// Best-effort cleanup of leftover `.sawyer-old-*.exe` files on startup.
pub(crate) fn cleanup_stale_binaries() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            swap::cleanup_stale_binaries_in(dir);
        }
    }
}

/// Return any cached update notice for interactive startup.
/// Returns `None` for managed host sessions, external package installs, or when disabled.
pub(crate) fn startup_cached_notice(settings_flag: Option<bool>) -> Option<String> {
    if !cache::update_check_enabled(settings_flag) || !detect::is_standalone_install() {
        return None;
    }
    let config_dir = crate::config::paths::user_config_dir()?;
    cache::cached_notice(&config_dir, env!("CARGO_PKG_VERSION"))
}

/// Spawn a non-blocking 24-hour update check for standalone interactive sessions.
/// Sends any newer-version notice through `notify`.
pub(crate) fn spawn_startup_check(
    settings_flag: Option<bool>,
    notify: tokio::sync::oneshot::Sender<String>,
) {
    if !cache::update_check_enabled(settings_flag) || !detect::is_standalone_install() {
        return;
    }
    let Some(config_dir) = crate::config::paths::user_config_dir() else {
        return;
    };
    tokio::spawn(async move {
        let sources = UpdateSources::production();
        let now = cache::now_unix_secs();
        if let Some(notice) =
            cache::refresh_if_stale(&config_dir, env!("CARGO_PKG_VERSION"), &sources, now).await
        {
            let _ = notify.send(notice);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::fetch::{expected_archive_name, REPO};
    use crate::update::receipt::{file_identity, load_or_adopt, CurrentInstall};
    use crate::update::unpack::test_helpers::{build_tar_gz, build_zip};
    use ring::digest::{digest, SHA256};
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use tempfile::TempDir;

    struct StubVerifier;

    impl BinaryVerifier for StubVerifier {
        fn verify(
            &self,
            staged: &Path,
            _archive: &Path,
            _target: &str,
            tag: &str,
            _windows_publisher_sha256: &str,
        ) -> Result<(), String> {
            let text = fs::read_to_string(staged).map_err(|e| e.to_string())?;
            if text.contains(&tag[1..]) {
                Ok(())
            } else {
                Err("stub binary version mismatch".into())
            }
        }
    }

    fn spawn_fixture_server(
        metadata_json: String,
        archive_path_suffix: String,
        archive_bytes: Vec<u8>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(6).flatten() {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                let (status, body) = if path == "/release.json" {
                    ("200 OK", metadata_json.as_bytes().to_vec())
                } else if path == archive_path_suffix {
                    ("200 OK", archive_bytes.clone())
                } else {
                    ("404 Not Found", b"not found".to_vec())
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        format!("http://{addr}")
    }

    fn fixture_metadata(tag: &str, target: &str, archive_sha: &str) -> String {
        let mut assets = serde_json::Map::new();
        for t in detect::ALL_TARGETS {
            let sha = if t == target {
                archive_sha.to_owned()
            } else {
                "a".repeat(64)
            };
            assets.insert(
                t.to_owned(),
                serde_json::json!({
                    "name": expected_archive_name(t),
                    "sha256": sha,
                }),
            );
        }
        serde_json::json!({
            "schema": 1,
            "repository": REPO,
            "tag": tag,
            "version": &tag[1..],
            "commit": "1".repeat(40),
            "runtimeCommit": "2".repeat(40),
            "notesUrl": format!("https://github.com/{REPO}/releases/tag/{tag}"),
            "windowsPublisherSha256": "3".repeat(64),
            "assets": assets,
        })
        .to_string()
    }

    #[tokio::test]
    async fn end_to_end_check_and_update_adopts_quick_install() {
        let dir = TempDir::new().unwrap();
        let config_dir = dir.path().join("config");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();

        let target = detect::current_target().unwrap();
        let is_win = target == TARGET_WINDOWS_X64;
        let bin_name = if is_win { "sawyer.exe" } else { "sawyer" };
        let dest = bin_dir.join(bin_name);
        fs::write(&dest, b"sawyer 0.3.0").unwrap();

        let new_payload = b"sawyer 0.3.1";
        let archive = if is_win {
            build_zip(&[(bin_name, true, 0o100755 << 16, new_payload)])
        } else {
            build_tar_gz(&[(bin_name, b'0', new_payload)])
        };
        let sha = receipt::hex_encode(digest(&SHA256, &archive).as_ref());
        let meta = fixture_metadata("v0.3.1", target, &sha);
        let archive_url_path = format!(
            "/releases/download/v0.3.1/{}",
            expected_archive_name(target)
        );
        let base_url = spawn_fixture_server(meta, archive_url_path, archive);
        let sources = UpdateSources::loopback(&base_url);

        // --check reports availability without modifying the binary or creating a receipt.
        let before_id = file_identity(&dest).unwrap();
        let check = run_update_with(
            &dest,
            "0.3.0",
            target,
            true,
            &sources,
            &StubVerifier,
            Some(&config_dir),
        )
        .await
        .unwrap();
        assert!(matches!(
            check,
            UpdateOutcome::Available { ref latest_tag, .. } if latest_tag == "v0.3.1"
        ));
        assert_eq!(file_identity(&dest).unwrap(), before_id);
        assert!(!receipt_path(&dest).exists());
        assert_eq!(
            cache::cached_notice(&config_dir, "0.3.0").as_deref(),
            Some("Update available: v0.3.0 -> v0.3.1 (run sawyer update)")
        );

        // Real update adopts the receiptless file, replaces it, and writes `.sawyer-install.json`.
        let updated = run_update_with(
            &dest,
            "0.3.0",
            target,
            false,
            &sources,
            &StubVerifier,
            Some(&config_dir),
        )
        .await
        .unwrap();
        assert!(matches!(
            updated,
            UpdateOutcome::Updated {
                ref previous_tag,
                ref new_tag,
                schema_notice: false,
                ..
            } if previous_tag == "v0.3.0" && new_tag == "v0.3.1"
        ));
        assert_eq!(fs::read(&dest).unwrap(), new_payload);
        assert!(matches!(
            load_or_adopt(&dest, &receipt_path(&dest), "0.3.1").unwrap(),
            CurrentInstall::Managed { .. }
        ));

        // Re-running at v0.3.1 reports already up to date.
        let again = run_update_with(
            &dest,
            "0.3.1",
            target,
            false,
            &sources,
            &StubVerifier,
            Some(&config_dir),
        )
        .await
        .unwrap();
        assert_eq!(
            again,
            UpdateOutcome::UpToDate {
                current_tag: "v0.3.1".into()
            }
        );
    }

    #[tokio::test]
    async fn rejects_archive_checksum_mismatch_without_touching_binary() {
        let dir = TempDir::new().unwrap();
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let target = detect::current_target().unwrap();
        let is_win = target == TARGET_WINDOWS_X64;
        let bin_name = if is_win { "sawyer.exe" } else { "sawyer" };
        let dest = bin_dir.join(bin_name);
        fs::write(&dest, b"sawyer 0.3.0").unwrap();

        let archive = b"corrupted archive bytes".to_vec();
        let meta = fixture_metadata("v0.3.1", target, &"f".repeat(64));
        let archive_url_path = format!(
            "/releases/download/v0.3.1/{}",
            expected_archive_name(target)
        );
        let base_url = spawn_fixture_server(meta, archive_url_path, archive);
        let sources = UpdateSources::loopback(&base_url);

        let err = run_update_with(&dest, "0.3.0", target, false, &sources, &StubVerifier, None)
            .await
            .unwrap_err();
        assert!(err.contains("checksum mismatch"), "{err}");
        assert_eq!(fs::read(&dest).unwrap(), b"sawyer 0.3.0");
        assert!(!receipt_path(&dest).exists());
        assert!(!bin_dir.join(receipt::LOCK_NAME).exists());
    }
}
