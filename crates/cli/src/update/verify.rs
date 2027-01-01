//! Platform signature checks and staged executable smoke checks.

use std::path::Path;
use std::process::Stdio;

use sawyer_tools::native_env::subprocess_command;

use super::detect::{TARGET_MACOS_ARM64, TARGET_MACOS_X64, TARGET_WINDOWS_X64};

/// Apple Developer ID Team Identifier pinned for macOS releases.
pub(crate) const APPLE_TEAM_ID: &str = "Y86FNXQQQ2";

/// Authenticode signer subject pinned for Windows releases.
pub(crate) const WINDOWS_PUBLISHER_SUBJECT: &str =
    "CN=ZetaMinusOne LLC, O=ZetaMinusOne LLC, L=San Juan, S=San Juan, C=PR";

/// Verifier abstraction so tests can exercise the update pipeline with local fixtures.
pub(crate) trait BinaryVerifier {
    fn verify(
        &self,
        staged: &Path,
        archive: &Path,
        target: &str,
        tag: &str,
        windows_publisher_sha256: &str,
    ) -> Result<(), String>;
}

/// Production verifier enforcing OS signatures, notarization, and `--version` output.
pub(crate) struct ProductionVerifier;

impl BinaryVerifier for ProductionVerifier {
    fn verify(
        &self,
        staged: &Path,
        archive: &Path,
        target: &str,
        tag: &str,
        windows_publisher_sha256: &str,
    ) -> Result<(), String> {
        match target {
            TARGET_MACOS_ARM64 | TARGET_MACOS_X64 => verify_macos_codesign(staged)?,
            TARGET_WINDOWS_X64 => verify_windows_authenticode(staged, windows_publisher_sha256)?,
            _ => verify_linux_optional_gh_attestation(archive, tag)?,
        }
        verify_version_output(staged, tag)
    }
}

fn verify_macos_codesign(staged: &Path) -> Result<(), String> {
    let requirement = format!(
        "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
         and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
         and certificate leaf[subject.OU] = \"{APPLE_TEAM_ID}\" and notarized"
    );
    let output = subprocess_command("/usr/bin/codesign", None)
        .args([
            "--verify",
            "--strict",
            "--check-notarization",
            &format!("-R={requirement}"),
        ])
        .arg(staged)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("Could not run codesign: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "macOS signature or notarization check failed: {}",
            stderr.trim()
        ));
    }
    Ok(())
}

fn verify_windows_authenticode(staged: &Path, expected_sha256: &str) -> Result<(), String> {
    let script = concat!(
        "$ErrorActionPreference = 'Stop'\n",
        "$s = Get-AuthenticodeSignature -LiteralPath $env:SAWYER_FILE\n",
        "if ($s.Status -ne 'Valid' -or !$s.TimeStamperCertificate) { throw 'Invalid signature or timestamp' }\n",
        "if ($s.SignerCertificate.Subject -cne $env:SAWYER_SUBJECT) { throw 'Unexpected signer subject' }\n",
        // Windows PowerShell 5.1 has no `HashData` or `ToHexString`. Use APIs that both shells have.
        "$sha = [Security.Cryptography.SHA256]::Create()\n",
        "$hash = [BitConverter]::ToString($sha.ComputeHash($s.SignerCertificate.RawData)).Replace('-', '')\n",
        "if ($hash -ine $env:SAWYER_PIN) { throw 'Wrong publisher certificate' }\n",
    );
    let shell = if subprocess_command("pwsh", None)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        "pwsh"
    } else {
        "powershell.exe"
    };
    let output = subprocess_command(shell, None)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("SAWYER_FILE", staged)
        .env("SAWYER_SUBJECT", WINDOWS_PUBLISHER_SUBJECT)
        .env("SAWYER_PIN", expected_sha256)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("Could not run PowerShell signature check: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "Windows Authenticode signature check failed: {}",
            stderr.trim()
        ));
    }
    Ok(())
}

/// On Linux, if `gh` is installed and logged in to github.com, run GitHub's asset
/// attestation check in addition to the dual-source SHA-256 check.
fn verify_linux_optional_gh_attestation(archive: &Path, tag: &str) -> Result<(), String> {
    let auth = subprocess_command("gh", None)
        .args(["auth", "status", "--hostname", "github.com"])
        .env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let Ok(status) = auth else {
        return Ok(());
    };
    if !status.success() {
        return Ok(());
    }
    let verify = subprocess_command("gh", None)
        .args(["release", "verify-asset", tag])
        .arg(archive)
        .args(["-R", "github.com/javiermuniz/sawyer"])
        .env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("Could not run gh release verify-asset: {err}"))?;
    if !verify.status.success() {
        let stderr = String::from_utf8_lossy(&verify.stderr);
        return Err(format!(
            "GitHub release attestation check failed: {}",
            stderr.trim()
        ));
    }
    Ok(())
}

pub(crate) fn verify_version_output(staged: &Path, tag: &str) -> Result<(), String> {
    let expected = format!("sawyer {}", &tag[1..]);
    let output = subprocess_command(staged, None)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("Could not execute staged binary: {err}"))?;
    if !output.status.success() {
        return Err("Staged binary exited with an error during --version check.".into());
    }
    let actual = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if actual != expected {
        return Err(format!(
            "Staged binary version mismatch (expected `{expected}`, got `{actual}`)."
        ));
    }
    Ok(())
}
