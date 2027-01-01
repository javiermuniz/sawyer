//! Release metadata and archive downloads with host pinning and SHA-256 checks.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use futures::StreamExt;
use ring::digest::{Context, SHA256};
use serde::Deserialize;

use super::detect::{self, ALL_TARGETS, TARGET_WINDOWS_X64};
use super::receipt::{hex_encode, MAX_BINARY_SIZE};

pub(crate) const REPO: &str = "javiermuniz/sawyer";
pub(crate) const DEFAULT_METADATA_URL: &str = "https://sawyer.build/release.json";
pub(crate) const DEFAULT_DOWNLOAD_BASE: &str =
    "https://github.com/javiermuniz/sawyer/releases/download";

const MAX_METADATA_BYTES: usize = 65_536;
const ALLOWED_PRODUCTION_HOSTS: [&str; 4] = [
    "sawyer.build",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// Network origins for release metadata and archive downloads.
#[derive(Clone, Debug)]
pub(crate) struct UpdateSources {
    pub(crate) metadata_url: String,
    pub(crate) download_base: String,
    pub(crate) allow_loopback_http: bool,
}

impl UpdateSources {
    pub(crate) fn production() -> Self {
        Self {
            metadata_url: DEFAULT_METADATA_URL.to_owned(),
            download_base: DEFAULT_DOWNLOAD_BASE.to_owned(),
            allow_loopback_http: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn loopback(base_url: &str) -> Self {
        let base = base_url.trim_end_matches('/');
        Self {
            metadata_url: format!("{base}/release.json"),
            download_base: format!("{base}/releases/download"),
            allow_loopback_http: true,
        }
    }
}

/// Reviewed stable release metadata served at `https://sawyer.build/release.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReleaseMetadata {
    pub(crate) schema: u32,
    pub(crate) repository: String,
    pub(crate) tag: String,
    pub(crate) version: String,
    pub(crate) commit: String,
    pub(crate) runtime_commit: String,
    pub(crate) notes_url: String,
    pub(crate) windows_publisher_sha256: String,
    pub(crate) assets: BTreeMap<String, ReleaseAsset>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleaseAsset {
    pub(crate) name: String,
    pub(crate) sha256: String,
}

impl ReleaseMetadata {
    pub(crate) fn validate(&self) -> Result<(u64, u64, u64), String> {
        if self.schema != 1 {
            return Err(format!(
                "Unsupported release metadata schema: {}",
                self.schema
            ));
        }
        if self.repository != REPO {
            return Err("Release metadata repository mismatch.".into());
        }
        let parsed = detect::parse_stable_tag(&self.tag)?;
        if self.version != self.tag[1..] {
            return Err("Release metadata tag and version mismatch.".into());
        }
        if !is_hex(&self.commit, 40) || !is_hex(&self.runtime_commit, 40) {
            return Err("Invalid commit hash in release metadata.".into());
        }
        if !is_hex(&self.windows_publisher_sha256, 64) {
            return Err("Invalid Windows publisher fingerprint in release metadata.".into());
        }
        if self.assets.len() != ALL_TARGETS.len() {
            return Err("Incomplete asset inventory in release metadata.".into());
        }
        for target in ALL_TARGETS {
            let expected_name = expected_archive_name(target);
            let asset = self
                .assets
                .get(target)
                .ok_or_else(|| format!("Missing asset entry for {target}."))?;
            if asset.name != expected_name || !is_hex(&asset.sha256, 64) {
                return Err(format!("Invalid asset metadata for {target}."));
            }
        }
        Ok(parsed)
    }

    pub(crate) fn asset_for(&self, target: &str) -> Result<&ReleaseAsset, String> {
        self.assets
            .get(target)
            .ok_or_else(|| format!("No release archive for target {target}."))
    }
}

pub(crate) fn expected_archive_name(target: &str) -> String {
    if target == TARGET_WINDOWS_X64 {
        format!("sawyer-{target}.zip")
    } else {
        format!("sawyer-{target}.tar.gz")
    }
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn build_client(sources: &UpdateSources, timeout: Duration) -> Result<reqwest::Client, String> {
    let allow_loopback = sources.allow_loopback_http;
    let redirect = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("Too many redirects");
        }
        let url = attempt.url();
        if !url_allowed(url, allow_loopback) {
            return attempt.error("Redirect to untrusted host or scheme");
        }
        attempt.follow()
    });
    reqwest::Client::builder()
        .https_only(!allow_loopback)
        .redirect(redirect)
        .timeout(timeout)
        .user_agent(concat!("sawyer/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| format!("Could not build HTTP client: {err}"))
}

fn url_allowed(url: &reqwest::Url, allow_loopback: bool) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if allow_loopback && url.scheme() == "http" && (host == "127.0.0.1" || host == "localhost") {
        return true;
    }
    url.scheme() == "https" && ALLOWED_PRODUCTION_HOSTS.contains(&host)
}

/// Fetch and validate `release.json`.
pub(crate) async fn fetch_metadata(
    sources: &UpdateSources,
    timeout: Duration,
) -> Result<ReleaseMetadata, String> {
    let url = reqwest::Url::parse(&sources.metadata_url)
        .map_err(|err| format!("Invalid metadata URL: {err}"))?;
    if !url_allowed(&url, sources.allow_loopback_http) {
        return Err("Untrusted release metadata URL.".into());
    }
    let client = build_client(sources, timeout)?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("Could not check for updates: {err}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Release metadata request failed with HTTP {}.",
            resp.status().as_u16()
        ));
    }
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| format!("Could not read release metadata: {err}"))?;
        if body.len().saturating_add(chunk.len()) > MAX_METADATA_BYTES {
            return Err("Release metadata exceeded size limit.".into());
        }
        body.extend_from_slice(&chunk);
    }
    let meta: ReleaseMetadata = serde_json::from_slice(&body)
        .map_err(|err| format!("Could not parse release metadata: {err}"))?;
    meta.validate()?;
    Ok(meta)
}

/// Download a release archive and check its SHA-256 while streaming to `dest`.
pub(crate) async fn download_archive(
    sources: &UpdateSources,
    tag: &str,
    asset: &ReleaseAsset,
    dest: &Path,
) -> Result<(), String> {
    let url_str = format!(
        "{}/{}/{}",
        sources.download_base.trim_end_matches('/'),
        tag,
        asset.name
    );
    let url =
        reqwest::Url::parse(&url_str).map_err(|err| format!("Invalid download URL: {err}"))?;
    if !url_allowed(&url, sources.allow_loopback_http) {
        return Err("Untrusted archive download URL.".into());
    }
    let client = build_client(sources, Duration::from_secs(180))?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("Could not download {}: {err}", asset.name))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Archive download failed with HTTP {}.",
            resp.status().as_u16()
        ));
    }
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|err| format!("Could not create download file: {err}"))?;
    let mut ctx = Context::new(&SHA256);
    let mut total: u64 = 0;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| format!("Archive download interrupted: {err}"))?;
        total = total.saturating_add(chunk.len() as u64);
        if total > MAX_BINARY_SIZE {
            return Err("Archive exceeded maximum allowed size.".into());
        }
        ctx.update(&chunk);
        out.write_all(&chunk)
            .map_err(|err| format!("Could not write archive: {err}"))?;
    }
    out.flush()
        .map_err(|err| format!("Could not flush archive: {err}"))?;
    if total == 0 {
        return Err("Downloaded archive was empty.".into());
    }
    let actual = hex_encode(ctx.finish().as_ref());
    if actual != asset.sha256 {
        return Err(format!(
            "Archive checksum mismatch for {} (expected {}, got {actual}).",
            asset.name, asset.sha256
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_hosts_and_metadata_schema() {
        assert!(url_allowed(
            &reqwest::Url::parse("https://sawyer.build/release.json").unwrap(),
            false
        ));
        assert!(url_allowed(
            &reqwest::Url::parse(
                "https://github.com/javiermuniz/sawyer/releases/download/v0.3.0/a"
            )
            .unwrap(),
            false
        ));
        assert!(!url_allowed(
            &reqwest::Url::parse("http://sawyer.build/release.json").unwrap(),
            false
        ));
        assert!(!url_allowed(
            &reqwest::Url::parse("https://evil.example/sawyer.tar.gz").unwrap(),
            false
        ));
        assert!(url_allowed(
            &reqwest::Url::parse("http://127.0.0.1:8080/release.json").unwrap(),
            true
        ));
    }
}
