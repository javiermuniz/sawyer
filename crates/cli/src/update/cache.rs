//! 24-hour cached background update check for interactive mode.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::detect;
use super::fetch::{self, UpdateSources};

pub(crate) const CACHE_FILE_NAME: &str = "update-check.json";
pub(crate) const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
const BACKGROUND_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateCache {
    pub(crate) checked_at: u64,
    pub(crate) latest_tag: String,
}

/// Return true if passive update checks are permitted by env and settings.
pub(crate) fn update_check_enabled(settings_flag: Option<bool>) -> bool {
    if std::env::var("SAWYER_NO_UPDATE_CHECK")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return false;
    }
    settings_flag.unwrap_or(true)
}

fn cache_path(config_dir: &Path) -> PathBuf {
    config_dir.join(CACHE_FILE_NAME)
}

pub(crate) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn read_cache(config_dir: &Path) -> Option<UpdateCache> {
    let raw = fs::read(cache_path(config_dir)).ok()?;
    let cache: UpdateCache = serde_json::from_slice(&raw).ok()?;
    detect::parse_stable_tag(&cache.latest_tag).ok()?;
    Some(cache)
}

pub(crate) fn write_cache(config_dir: &Path, checked_at: u64, latest_tag: &str) {
    if detect::parse_stable_tag(latest_tag).is_err() {
        return;
    }
    if fs::create_dir_all(config_dir).is_err() {
        return;
    }
    let payload = match serde_json::to_vec(&UpdateCache {
        checked_at,
        latest_tag: latest_tag.to_owned(),
    }) {
        Ok(bytes) => bytes,
        Err(_) => return,
    };
    let tmp = config_dir.join(format!(".update-check-{}.tmp", uuid::Uuid::new_v4()));
    let write_ok = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
            }
            file.write_all(&payload)?;
            file.flush()
        })
        .is_ok();
    if write_ok {
        let _ = fs::rename(&tmp, cache_path(config_dir));
    } else {
        let _ = fs::remove_file(&tmp);
    }
}

/// Format a muted notice when `latest_tag` is newer than `current_version`.
pub(crate) fn format_notice_if_newer(current_version: &str, latest_tag: &str) -> Option<String> {
    let current = detect::parse_stable_version(current_version).ok()?;
    let latest = detect::parse_stable_tag(latest_tag).ok()?;
    if latest > current {
        Some(format!(
            "Update available: v{current_version} -> {latest_tag} (run sawyer update)"
        ))
    } else {
        None
    }
}

/// Return a cached update notice without network access.
#[cfg(test)]
pub(crate) fn cached_notice(config_dir: &Path, current_version: &str) -> Option<String> {
    let cache = read_cache(config_dir)?;
    format_notice_if_newer(current_version, &cache.latest_tag)
}

/// Return true if no cache exists or the cached check is at least 24 hours old.
#[cfg(test)]
pub(crate) fn needs_refresh(config_dir: &Path, now_secs: u64) -> bool {
    match read_cache(config_dir) {
        Some(cache) => now_secs.saturating_sub(cache.checked_at) >= CHECK_INTERVAL_SECS,
        None => true,
    }
}

/// Refresh the cache from `sources` when stale, returning any newer-version notice.
///
/// A failed request also records the time, so an outage causes one request per
/// interval and not one per start. File access runs on the blocking pool.
pub(crate) async fn refresh_if_stale(
    config_dir: &Path,
    current_version: &str,
    sources: &UpdateSources,
    now_secs: u64,
) -> Option<String> {
    let dir = config_dir.to_path_buf();
    let cached = tokio::task::spawn_blocking(move || read_cache(&dir))
        .await
        .ok()?;
    let fresh = cached
        .as_ref()
        .is_some_and(|cache| now_secs.saturating_sub(cache.checked_at) < CHECK_INTERVAL_SECS);
    let latest_tag = if fresh {
        cached?.latest_tag
    } else {
        let fetched = fetch::fetch_metadata(sources, BACKGROUND_TIMEOUT)
            .await
            .ok()
            .map(|meta| meta.tag);
        let tag = fetched
            .or(cached.map(|cache| cache.latest_tag))
            .unwrap_or_else(|| format!("v{current_version}"));
        let (dir, stored) = (config_dir.to_path_buf(), tag.clone());
        let _ = tokio::task::spawn_blocking(move || write_cache(&dir, now_secs, &stored)).await;
        tag
    };
    format_notice_if_newer(current_version, &latest_tag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn caches_latest_tag_and_respects_24h_ttl() {
        let dir = TempDir::new().unwrap();
        assert!(needs_refresh(dir.path(), 1_000_000));
        assert_eq!(cached_notice(dir.path(), "0.3.0"), None);

        write_cache(dir.path(), 1_000_000, "v0.3.1");
        assert!(!needs_refresh(
            dir.path(),
            1_000_000 + CHECK_INTERVAL_SECS - 1
        ));
        assert!(needs_refresh(dir.path(), 1_000_000 + CHECK_INTERVAL_SECS));

        assert_eq!(
            cached_notice(dir.path(), "0.3.0").as_deref(),
            Some("Update available: v0.3.0 -> v0.3.1 (run sawyer update)")
        );
        assert_eq!(cached_notice(dir.path(), "0.3.1"), None);
        assert_eq!(cached_notice(dir.path(), "0.4.0"), None);
    }

    #[tokio::test]
    async fn a_failed_check_waits_for_the_next_interval() {
        let dir = TempDir::new().unwrap();
        // Nothing listens on this port, so the request fails at once.
        let sources = UpdateSources::loopback("http://127.0.0.1:1");

        assert_eq!(
            refresh_if_stale(dir.path(), "0.3.0", &sources, 1_000_000).await,
            None
        );
        assert!(!needs_refresh(
            dir.path(),
            1_000_000 + CHECK_INTERVAL_SECS - 1
        ));

        // A failed check keeps the last known release.
        write_cache(dir.path(), 1_000_000, "v0.3.1");
        let later = 1_000_000 + CHECK_INTERVAL_SECS;
        assert_eq!(
            refresh_if_stale(dir.path(), "0.3.0", &sources, later)
                .await
                .as_deref(),
            Some("Update available: v0.3.0 -> v0.3.1 (run sawyer update)")
        );
        assert_eq!(read_cache(dir.path()).unwrap().checked_at, later);
    }
}
