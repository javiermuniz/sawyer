//! Platform target selection, version parsing, and installation channel detection.

use std::path::{Component, Path, PathBuf};

pub(crate) const TARGET_MACOS_ARM64: &str = "aarch64-apple-darwin";
pub(crate) const TARGET_MACOS_X64: &str = "x86_64-apple-darwin";
pub(crate) const TARGET_WINDOWS_X64: &str = "x86_64-pc-windows-msvc";
pub(crate) const TARGET_LINUX_X64_GNU: &str = "x86_64-unknown-linux-gnu";
pub(crate) const TARGET_LINUX_X64_MUSL: &str = "x86_64-unknown-linux-musl";
pub(crate) const TARGET_LINUX_ARM64_MUSL: &str = "aarch64-unknown-linux-musl";

pub(crate) const ALL_TARGETS: [&str; 6] = [
    TARGET_MACOS_ARM64,
    TARGET_MACOS_X64,
    TARGET_WINDOWS_X64,
    TARGET_LINUX_X64_GNU,
    TARGET_LINUX_X64_MUSL,
    TARGET_LINUX_ARM64_MUSL,
];

/// Detected installation channel for the current Sawyer executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InstallChannel {
    ManagedHost,
    AppBundle { app_name: String },
    Homebrew,
    WinGet,
    Cargo,
    SourceCheckout,
    SystemPackage,
    Standalone { dest: PathBuf },
    Other { path: PathBuf },
}

impl InstallChannel {
    pub(crate) fn is_standalone(&self) -> bool {
        matches!(self, Self::Standalone { .. })
    }

    /// Return a refusal message for non-standalone channels.
    pub(crate) fn refusal_message(&self) -> Option<String> {
        match self {
            Self::Standalone { .. } => None,
            Self::ManagedHost => Some(
                "Manage Sawyer updates outside the host session. No files changed.".into(),
            ),
            Self::AppBundle { app_name } => Some(format!(
                "Sawyer is bundled inside {app_name}. Update {app_name} to update Sawyer. No files changed."
            )),
            Self::Homebrew => Some(
                "Sawyer was installed with Homebrew. Run `brew upgrade sawyer`. No files changed."
                    .into(),
            ),
            Self::WinGet => Some(
                "Sawyer was installed with WinGet. Run `winget upgrade` for this package. No files changed."
                    .into(),
            ),
            Self::Cargo => Some(
                "Sawyer was installed with Cargo. Rebuild or run `cargo install` to update. No files changed."
                    .into(),
            ),
            Self::SourceCheckout => Some(
                "Sawyer is running from a source checkout. Pull the latest commit and run `cargo build`. No files changed."
                    .into(),
            ),
            Self::SystemPackage => Some(
                "Sawyer is managed by a system package manager. Use that package manager to update. No files changed."
                    .into(),
            ),
            Self::Other { path } => Some(format!(
                "Sawyer at {} is not a standalone installation. Use the original installer or package manager. See https://sawyer.build/docs/maintenance/. No files changed.",
                path.display()
            )),
        }
    }
}

/// Detect the installation channel of the running executable.
pub(crate) fn current_channel() -> Result<InstallChannel, String> {
    if crate::accounts::managed() {
        return Ok(InstallChannel::ManagedHost);
    }
    let exe = std::env::current_exe()
        .map_err(|err| format!("Could not resolve current executable path: {err}"))?;
    let standalone = standalone_destination().ok();
    Ok(classify_executable(&exe, standalone.as_deref()))
}

/// Return true when the current executable is an eligible standalone install.
pub(crate) fn is_standalone_install() -> bool {
    current_channel().is_ok_and(|channel| channel.is_standalone())
}

/// Classify `exe` against external package managers and the standalone path.
pub(crate) fn classify_executable(exe: &Path, standalone_dest: Option<&Path>) -> InstallChannel {
    // A link at the standalone path belongs to the owner of its target, for example an app.
    let standalone_dest = standalone_dest.filter(|dest| !is_symlink_or_reparse(dest));
    if let Some(dest) = standalone_dest {
        if paths_match_unfollowed(exe, dest) {
            return standalone_or_cargo(dest);
        }
    }
    let resolved = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    if let Some(dest) = standalone_dest {
        let dest_canonical = std::fs::canonicalize(dest).ok();
        if dest_canonical.as_deref() == Some(resolved.as_path()) && !is_symlink_or_reparse(exe) {
            return standalone_or_cargo(dest);
        }
    }
    classify_non_standalone(&resolved)
}

/// `cargo install --root ~/.local` also writes `~/.local/bin/sawyer`, without a receipt.
/// A receipt shows that a Sawyer installer or an earlier update owns the file.
fn standalone_or_cargo(dest: &Path) -> InstallChannel {
    let has_receipt = std::fs::symlink_metadata(super::receipt::receipt_path(dest)).is_ok();
    if !has_receipt && cargo_tracks(dest) {
        return InstallChannel::Cargo;
    }
    InstallChannel::Standalone {
        dest: dest.to_path_buf(),
    }
}

/// Return true if the Cargo install records in `<root>/` list the file `<root>/bin/<name>`.
fn cargo_tracks(dest: &Path) -> bool {
    const MAX_RECORD_SIZE: u64 = 4 * 1024 * 1024;
    let (Some(name), Some(root)) = (
        dest.file_name().and_then(|name| name.to_str()),
        dest.parent().and_then(Path::parent),
    ) else {
        return false;
    };
    let read = |file: &str| {
        let path = root.join(file);
        let small = std::fs::metadata(&path).is_ok_and(|meta| meta.len() <= MAX_RECORD_SIZE);
        small.then(|| std::fs::read_to_string(path).ok()).flatten()
    };
    if let Some(json) = read(".crates2.json") {
        let listed = serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|value| value.get("installs")?.as_object().cloned())
            .is_some_and(|installs| {
                installs.values().any(|install| {
                    install["bins"]
                        .as_array()
                        .is_some_and(|bins| bins.iter().any(|bin| bin.as_str() == Some(name)))
                })
            });
        if listed {
            return true;
        }
    }
    // `.crates.toml` lines have the form `"pkg 1.0.0 (source)" = ["bin", ...]`.
    let quoted = format!("\"{name}\"");
    read(".crates.toml").is_some_and(|toml| {
        toml.lines()
            .filter_map(|line| line.rsplit_once(" = ["))
            .any(|(_, bins)| bins.contains(&quoted))
    })
}

pub(crate) fn paths_match_unfollowed(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn is_symlink_or_reparse(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn classify_non_standalone(path: &Path) -> InstallChannel {
    let normalized = path.to_string_lossy().replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();

    if let Some(app_name) = macos_app_bundle_name(&normalized) {
        return InstallChannel::AppBundle { app_name };
    }
    if lower.contains("/cellar/sawyer/")
        || lower.contains("/caskroom/sawyer/")
        || lower.starts_with("/opt/homebrew/")
        || lower.starts_with("/usr/local/cellar/")
        || lower.contains("/.linuxbrew/")
    {
        return InstallChannel::Homebrew;
    }
    if lower.contains("/microsoft/winget/") {
        return InstallChannel::WinGet;
    }
    if lower.contains("/.cargo/bin/") {
        return InstallChannel::Cargo;
    }
    if lower.contains("/target/debug/")
        || lower.contains("/target/release/")
        || lower.contains("/target/aarch64-")
        || lower.contains("/target/x86_64-")
    {
        return InstallChannel::SourceCheckout;
    }
    if lower.starts_with("/nix/store/")
        || lower.starts_with("/snap/")
        || lower.starts_with("/usr/bin/")
        || lower.starts_with("/usr/local/bin/")
    {
        return InstallChannel::SystemPackage;
    }
    InstallChannel::Other {
        path: path.to_path_buf(),
    }
}

fn macos_app_bundle_name(normalized: &str) -> Option<String> {
    let parts: Vec<&str> = normalized.split('/').collect();
    for window in parts.windows(3) {
        if window[0].ends_with(".app") && window[1] == "Contents" && window[2] == "MacOS" {
            return Some(window[0].to_owned());
        }
    }
    None
}

/// Return the standard per-user standalone executable path and root directory.
pub(crate) fn standalone_root_and_dest() -> Result<(PathBuf, PathBuf), String> {
    #[cfg(windows)]
    {
        let root_str =
            std::env::var("LOCALAPPDATA").map_err(|_| "LOCALAPPDATA is not set.".to_owned())?;
        let root = PathBuf::from(&root_str);
        if !root.is_absolute() || root_str.starts_with("\\\\") {
            return Err("Local application data must be on a local drive.".into());
        }
        let bytes = root_str.as_bytes();
        if bytes.len() < 3
            || !bytes[0].is_ascii_alphabetic()
            || bytes[1] != b':'
            || bytes[2] != b'\\'
        {
            return Err("Local application data must be on a local drive.".into());
        }
        if let Some(home) = dirs::home_dir() {
            let expected = home.join("AppData").join("Local");
            if !paths_match_unfollowed(&root, &expected) {
                return Err("Expected local user profile.".into());
            }
        }
        let dest = root.join("Sawyer").join("bin").join("sawyer.exe");
        Ok((root, dest))
    }
    #[cfg(not(windows))]
    {
        let root = dirs::home_dir().ok_or_else(|| "Home directory is not set.".to_owned())?;
        let root_str = root.to_string_lossy();
        if !root.is_absolute()
            || root.parent().is_none()
            || root_str.chars().any(char::is_control)
            || root.components().any(|c| matches!(c, Component::ParentDir))
        {
            return Err("Unsafe home directory.".into());
        }
        let dest = root.join(".local").join("bin").join("sawyer");
        Ok((root, dest))
    }
}

/// Return the standard per-user standalone executable path.
pub(crate) fn standalone_destination() -> Result<PathBuf, String> {
    standalone_root_and_dest().map(|(_, dest)| dest)
}

/// Validate ancestor directories for `dest` under `root`.
/// Matches the ownership, mode, and non-symlink rules of `installers/install.py`.
pub(crate) fn validate_parent_dirs(dest: &Path, root: &Path) -> Result<(), String> {
    if !root.is_absolute()
        || root.parent().is_none()
        || root.components().any(|c| matches!(c, Component::ParentDir))
        || root.to_string_lossy().chars().any(char::is_control)
    {
        return Err("Unsafe home directory.".into());
    }
    let mut ancestors: Vec<&Path> = dest.ancestors().skip(1).collect();
    ancestors.reverse();
    for dir in ancestors {
        if dir.starts_with(root) && dir != root && !dir.exists() {
            std::fs::create_dir(dir)
                .map_err(|err| format!("Could not create directory {}: {err}", dir.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(
                    |err| format!("Could not set permissions on {}: {err}", dir.display()),
                )?;
            }
        }
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|err| format!("Cannot inspect directory {}: {err}", dir.display()))?;
        if !meta.file_type().is_dir() || is_symlink_or_reparse(dir) {
            return Err(format!("Unsafe directory: {}", dir.display()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let euid = unsafe { libc::geteuid() };
            let uid = meta.uid();
            let mode = meta.mode();
            let writable_by_others = (mode & 0o022) != 0;
            let sticky = (mode & 0o1000) != 0;
            if dir.starts_with(root) {
                if uid != euid || writable_by_others {
                    return Err(format!("Untrusted directory: {}", dir.display()));
                }
            } else if (uid != 0 && uid != euid) || (writable_by_others && !sticky) {
                return Err(format!("Untrusted directory: {}", dir.display()));
            }
        }
    }
    Ok(())
}

/// Select the release archive target triple for this machine.
pub(crate) fn current_target() -> Result<&'static str, String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Ok(TARGET_MACOS_ARM64)
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        // On Rosetta, prefer the native Apple Silicon archive.
        if macos_has_arm64() {
            Ok(TARGET_MACOS_ARM64)
        } else {
            Ok(TARGET_MACOS_X64)
        }
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Ok(TARGET_WINDOWS_X64)
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        Ok(TARGET_LINUX_ARM64_MUSL)
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if linux_glibc_at_least(2, 35) {
            Ok(TARGET_LINUX_X64_GNU)
        } else {
            Ok(TARGET_LINUX_X64_MUSL)
        }
    }
    #[cfg(not(any(
        all(
            target_os = "macos",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(target_os = "windows", target_arch = "x86_64"),
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
    )))]
    {
        Err("Unsupported platform for self-update. See https://sawyer.build/download/.".into())
    }
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
fn macos_has_arm64() -> bool {
    sawyer_tools::native_env::subprocess_command("/usr/sbin/sysctl", None)
        .args(["-n", "hw.optional.arm64"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .is_some_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "1")
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn linux_glibc_at_least(min_major: u64, min_minor: u64) -> bool {
    let Ok(output) = sawyer_tools::native_env::subprocess_command("getconf", None)
        .arg("GNU_LIBC_VERSION")
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    parse_glibc_version(&String::from_utf8_lossy(&output.stdout))
        .is_some_and(|ver| ver >= (min_major, min_minor))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
pub(crate) fn parse_glibc_version(text: &str) -> Option<(u64, u64)> {
    let mut parts = text.split_whitespace();
    if parts.next()? != "glibc" {
        return None;
    }
    let version = parts.next()?;
    let (major, minor) = version.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Parse a strict stable tag (`vX.Y.Z`) with no leading zeros or prerelease suffix.
pub(crate) fn parse_stable_tag(tag: &str) -> Result<(u64, u64, u64), String> {
    let version = tag
        .strip_prefix('v')
        .ok_or_else(|| format!("Expected a stable vX.Y.Z tag, got {tag}"))?;
    parse_stable_version(version)
}

/// Parse a strict stable version (`X.Y.Z`) with no leading zeros or prerelease suffix.
pub(crate) fn parse_stable_version(version: &str) -> Result<(u64, u64, u64), String> {
    let mut parts = version.split('.');
    let major = parse_component(parts.next(), version)?;
    let minor = parse_component(parts.next(), version)?;
    let patch = parse_component(parts.next(), version)?;
    if parts.next().is_some() {
        return Err(format!("Expected a stable X.Y.Z version, got {version}"));
    }
    Ok((major, minor, patch))
}

fn parse_component(raw: Option<&str>, full: &str) -> Result<u64, String> {
    let s = raw.ok_or_else(|| format!("Expected a stable X.Y.Z version, got {full}"))?;
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0'))
    {
        return Err(format!("Expected a stable X.Y.Z version, got {full}"));
    }
    s.parse::<u64>()
        .map_err(|_| format!("Expected a stable X.Y.Z version, got {full}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_stable_tags_and_rejects_prereleases() {
        assert_eq!(parse_stable_tag("v0.3.0").unwrap(), (0, 3, 0));
        assert_eq!(parse_stable_tag("v10.20.30").unwrap(), (10, 20, 30));
        assert!(parse_stable_tag("0.3.0").is_err());
        assert!(parse_stable_tag("v0.2.0-beta.1").is_err());
        assert!(parse_stable_tag("v01.2.3").is_err());
        assert!(parse_stable_tag("v1.2").is_err());
        assert!(parse_stable_tag("v1.2.3.4").is_err());
    }

    #[test]
    fn classifies_external_channels_and_standalone_paths() {
        let dest = Path::new("/Users/test/.local/bin/sawyer");
        assert_eq!(
            classify_executable(dest, Some(dest)),
            InstallChannel::Standalone {
                dest: dest.to_path_buf()
            }
        );
        assert_eq!(
            classify_executable(
                Path::new("/Applications/Lattis.app/Contents/MacOS/sawyer"),
                Some(dest)
            ),
            InstallChannel::AppBundle {
                app_name: "Lattis.app".into()
            }
        );
        assert_eq!(
            classify_executable(
                Path::new("/opt/homebrew/Cellar/sawyer/0.3.0/bin/sawyer"),
                Some(dest)
            ),
            InstallChannel::Homebrew
        );
        assert_eq!(
            classify_executable(
                Path::new(r"C:\Users\u\AppData\Local\Microsoft\WinGet\Packages\sawyer\sawyer.exe"),
                Some(dest)
            ),
            InstallChannel::WinGet
        );
        assert_eq!(
            classify_executable(Path::new("/Users/test/.cargo/bin/sawyer"), Some(dest)),
            InstallChannel::Cargo
        );
        assert_eq!(
            classify_executable(Path::new("/work/sawyer/target/debug/sawyer"), Some(dest)),
            InstallChannel::SourceCheckout
        );
        assert_eq!(
            classify_executable(Path::new("/usr/local/bin/sawyer"), Some(dest)),
            InstallChannel::SystemPackage
        );
        assert!(matches!(
            classify_executable(Path::new("/tmp/custom/sawyer"), Some(dest)),
            InstallChannel::Other { .. }
        ));
    }

    #[test]
    fn refuses_a_receiptless_cargo_install_at_the_standalone_path() {
        let root = tempfile::TempDir::new().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let dest = bin.join("sawyer");
        std::fs::write(&dest, b"binary").unwrap();
        let standalone = InstallChannel::Standalone { dest: dest.clone() };
        assert_eq!(classify_executable(&dest, Some(&dest)), standalone);

        // Another Cargo package in the same root does not claim the file.
        let toml = root.path().join(".crates.toml");
        std::fs::write(&toml, "[v1]\n\"ripgrep 14.1.0 (registry+https://github.com/rust-lang/crates.io-index)\" = [\"rg\"]\n").unwrap();
        assert_eq!(classify_executable(&dest, Some(&dest)), standalone);

        std::fs::write(
            &toml,
            "[v1]\n\"sawyer-cli 0.3.1 (path+file:///work/sawyer/crates/cli)\" = [\"sawyer\"]\n",
        )
        .unwrap();
        assert_eq!(
            classify_executable(&dest, Some(&dest)),
            InstallChannel::Cargo
        );

        std::fs::remove_file(&toml).unwrap();
        let json = serde_json::json!({ "installs": {
            "sawyer-cli 0.3.1 (path+file:///work/sawyer/crates/cli)": { "bins": ["sawyer"] }
        }});
        std::fs::write(root.path().join(".crates2.json"), json.to_string()).unwrap();
        assert_eq!(
            classify_executable(&dest, Some(&dest)),
            InstallChannel::Cargo
        );

        // A receipt shows that a Sawyer installer owns the file.
        std::fs::write(crate::update::receipt::receipt_path(&dest), b"{}").unwrap();
        assert_eq!(classify_executable(&dest, Some(&dest)), standalone);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_standalone_path_belongs_to_its_target() {
        let root = tempfile::TempDir::new().unwrap();
        let macos = root.path().join("Host.app/Contents/MacOS");
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::create_dir(&bin).unwrap();
        let bundled = macos.join("sawyer");
        std::fs::write(&bundled, b"binary").unwrap();
        let dest = bin.join("sawyer");
        std::os::unix::fs::symlink(&bundled, &dest).unwrap();

        // `current_exe` can report the link or its target.
        for exe in [&dest, &bundled] {
            assert_eq!(
                classify_executable(exe, Some(&dest)),
                InstallChannel::AppBundle {
                    app_name: "Host.app".into()
                }
            );
        }
    }

    #[test]
    fn parses_glibc_version_strings() {
        assert_eq!(parse_glibc_version("glibc 2.35\n"), Some((2, 35)));
        assert_eq!(parse_glibc_version("glibc 2.39"), Some((2, 39)));
        assert_eq!(parse_glibc_version("musl 1.2"), None);
    }
}
