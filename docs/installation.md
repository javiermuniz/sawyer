# Install Sawyer

For the development preview, [build from source](../README.md#build-the-development-preview).
The managed installers accept only immutable stable releases from `javiermuniz/sawyer` on GitHub.
Windows also needs an independently reviewed signer certificate fingerprint.
Do not use a fingerprint from the downloaded program as the expected value.

## Before installation

For a first installation on macOS or Linux, run:

```sh
curl -fsSL https://sawyer.build/install.sh | bash
```

This executes code from `sawyer.build`. To inspect it first, save the script and read it before running `bash install.sh`.
The website pins one release and its checked archive hashes. This can be a labeled beta. The script checks the archive before extraction. On macOS, it also checks the Developer ID signature and notarization.

This installs a standalone copy at `~/.local/bin/sawyer`. Stable installs also write an adjacent `.sawyer-install.json` receipt so `sawyer update` can update the binary in place. It does not edit PATH or replace regular files. If necessary, run `export PATH="$HOME/.local/bin:$PATH"`. Check `sawyer --version` before you run `sawyer login`.

If a user-owned macOS link points to an app's `Contents/MacOS/sawyer`, the installer displays the target. Check that the app does not need this link. Type `y` or `yes` in the terminal to replace only the link. The app executable stays in place. Press Enter to cancel. Without a terminal, the installer refuses to replace the link. It also refuses unrelated links and managed installations.

### Managed stable installations

For managed updates and rollback, use a trusted checkout of a stable revision instead. Inspect the entire `installers/` directory.
Keep the scripts and Python files together.
Use Python 3.11 or later and a GitHub CLI with `gh release verify-asset`.
Check GitHub access with `gh auth status --hostname github.com`.
Use trusted tools on `PATH` and a private local profile with hard link support.
Do not use administrator privileges.

Check the existing command with `type -a sawyer` or `Get-Command sawyer -All`.
If another application manages Sawyer, use that application to update it.
For a package, use the original package manager. For an unknown copy, identify its owner first.
The scripts never search `PATH` for a program to replace.
They do not change profiles, execution policies, application settings, or sessions.

## macOS and Linux

Run one installation command from the checkout. Replace the example tag with an available stable tag.

```sh
sh installers/install.sh install
# Or select an exact release:
sh installers/install.sh install --version v1.2.3
```

The destination is `~/.local/bin/sawyer`. For the current shell, use:

```sh
export PATH="$HOME/.local/bin:$PATH"
"$HOME/.local/bin/sawyer" --version
```

## Windows x64

Use PowerShell 7.2 or later. Set `$pin` to the approved SHA-256 fingerprint of the DER signer certificate for the selected release.
If no independent pin is available, stop.

```powershell
.\installers\install.ps1 install -PublisherSHA256 $pin
# Or select an exact release:
.\installers\install.ps1 install -Version v1.2.3 -PublisherSHA256 $pin
```

For the current shell, use:

```powershell
$env:Path = "$env:LOCALAPPDATA\Sawyer\bin;$env:Path"
& "$env:LOCALAPPDATA\Sawyer\bin\sawyer.exe" --version
```

If Windows blocks execution, stop. Do not disable SmartScreen or change policy.

## Updates, rollback, and removal

Standalone installations support in-place updates directly from the CLI:
Sawyer versions after 0.3.1 include `sawyer update`. Run `sawyer --version` to check your copy. On 0.3.1 and earlier, do not run `sawyer update`. Use the installer commands.

```sh
sawyer update --check
sawyer update
```

`sawyer update` reads `https://sawyer.build/release.json` for the latest reviewed stable release.
It downloads the archive from GitHub Releases and checks its SHA-256 hash.
Before replacement, it checks the platform signature and runs `--version` on the staged executable.
macOS checks the Apple Developer ID signature and notarization.
Windows checks the Authenticode publisher, timestamp, and certificate fingerprint.
Linux uses the dual-source SHA-256 check and runs `gh release verify-asset` when `gh` is logged in.
`sawyer update` adopts existing receiptless quick installs at `~/.local/bin/sawyer` or `%LOCALAPPDATA%\Sawyer\bin\sawyer.exe`.
It refuses Homebrew, WinGet, Cargo, bundled apps, managed host sessions, and source checkouts without changing files.

In interactive mode, standalone installs check `https://sawyer.build/release.json` once every 24 hours.
If a newer release exists, Sawyer shows a muted notice at startup.
To disable this check, set `SAWYER_NO_UPDATE_CHECK=1` or `"checkForUpdates": false` in settings.

`sawyer update --check` does not change the installation. It records the result in `update-check.json` in the Sawyer configuration directory.
On Windows, `sawyer update` moves the running executable aside as `.sawyer-old-*.exe` and records that name in `.sawyer-update-backup.json` in the same directory. The next start removes only that recorded file.
If an interrupted update leaves no `sawyer.exe`, rename the recorded file to `sawyer.exe`.

There is no automatic background binary replacement. A version stays active until you run `sawyer update` or an explicit installer command.
`update` selects the latest stable version. It does not downgrade without a tag.
`rollback` downloads and checks the previous version again. It needs network access and the previous release.
On Windows, use the pin for the destination version. Close running copies before replacement.
Session formats support upgrades only. Stop writers and save a closed snapshot before an upgrade.
For binary rollback, preserve upgraded sessions separately. Restore the pre-upgrade snapshot before starting the older reader.
The installer never converts, restores, or deletes sessions.

```sh
sh installers/install.sh update
sh installers/install.sh update --version v1.2.3
sh installers/install.sh rollback
sh installers/install.sh remove
```

```powershell
.\installers\install.ps1 update -PublisherSHA256 $pin
.\installers\install.ps1 update -Version v1.2.3 -PublisherSHA256 $pin
.\installers\install.ps1 rollback -PublisherSHA256 $previousPin
.\installers\install.ps1 remove
```

The adjacent `.sawyer-install.json` records the path, file identity, SHA-256, and versions.
A missing receipt, changed file, or link prevents replacement and removal.
The installer checks the staged executable with `--version` before replacement. It checks the installed bytes against that executable.
Only one installer can hold `.sawyer-install.lock`. Do not change the directory during installation.
The lock cannot protect against other programs with the same account privileges.

After an interruption, check that no installer is running. Inspect any remaining lock directory before moving it aside.
Retry the operation. If a swap stopped between receipt writes, the live file selects the matching record.
If only a receipt remains after installation or removal, inspect it before moving it aside.
Never fabricate a receipt for a different copy.

## Manual download

Use a new private directory. Choose one archive from this table.

| System | Archive |
| --- | --- |
| Apple silicon | `sawyer-aarch64-apple-darwin.tar.gz` |
| Intel Mac | `sawyer-x86_64-apple-darwin.tar.gz` |
| Linux x64 with glibc 2.35 or later | `sawyer-x86_64-unknown-linux-gnu.tar.gz` |
| Other Linux x64 | `sawyer-x86_64-unknown-linux-musl.tar.gz` |
| Linux ARM64 | `sawyer-aarch64-unknown-linux-musl.tar.gz` |
| Windows x64 | `sawyer-x86_64-pc-windows-msvc.zip` |

Replace `v1.2.3` and `ARCHIVE` below. Run each command separately. If any check fails, stop.

```text
gh api repos/javiermuniz/sawyer/releases/tags/v1.2.3 --hostname github.com
gh release download v1.2.3 -R github.com/javiermuniz/sawyer -p manifest.json -p SHA256SUMS.txt -p ARCHIVE
gh release verify-asset v1.2.3 manifest.json -R github.com/javiermuniz/sawyer
gh release verify-asset v1.2.3 SHA256SUMS.txt -R github.com/javiermuniz/sawyer
gh release verify-asset v1.2.3 ARCHIVE -R github.com/javiermuniz/sawyer
gh api repos/javiermuniz/sawyer/commits/v1.2.3 --hostname github.com --jq .sha
```

Require `immutable: true`, `draft: false`, and `prerelease: false` for the exact tag.
Check `manifest.json` for schema 1, protocol 1, the repository, release, version, source commit, runtime revision, and all six archive names.
Compare the archive SHA-256 with its unique entry in `SHA256SUMS.txt`.
Use `shasum -a 256 ARCHIVE` or `Get-FileHash -Algorithm SHA256 ARCHIVE`.

On Unix, inspect `tar -tvzf ARCHIVE`. Require one regular file named `sawyer`.
Extract it with `tar -xzf ARCHIVE` in the new directory.
On macOS, check the standalone executable with `codesign --verify --strict --check-notarization -R='notarized' ./sawyer`.
The installer also requires the Apple Developer ID Application chain. Do not disable Gatekeeper or remove quarantine.
On Windows, inspect the ZIP contents. Require only the regular file `sawyer.exe`.
Use `Expand-Archive -LiteralPath ARCHIVE -DestinationPath .\new` with a new destination.
Check the Authenticode signature and timestamp before execution:

```powershell
$s = Get-AuthenticodeSignature -LiteralPath .\new\sawyer.exe
if ($s.Status -ne 'Valid' -or !$s.TimeStamperCertificate) { throw 'Invalid signature or timestamp' }
if ([Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($s.SignerCertificate.RawData)) -ne $pin) { throw 'Wrong publisher' }
```

Run `./sawyer --version` or `.\new\sawyer.exe --version`. Expect `sawyer 1.2.3` for the example tag.
Keep this copy in a separate directory. Manual copies have no installer receipt.

## Package review only

Neither package is published by these commands. The generators require a new output directory and a stable tag.
They reuse checked release archives. They never repackage the executables.

On Apple silicon with support for Intel applications, stage the formula:

```sh
python3 -I -B installers/packages.py homebrew v1.2.3 brew-review
```

Review both architecture URLs and hashes. Inspect the formula before trusting a tap.
On Intel and Apple silicon, test two consecutive releases in an isolated local tap.
Run `brew audit`, install, `brew test`, upgrade, and uninstall. Check `sawyer --version` after each installation.
Do not advertise a tap until both tests pass.

On Windows x64, stage the portable ZIP manifest:

```powershell
python -I -B installers/packages.py winget v1.2.3 winget-review --publisher-sha256 $pin
winget validate --manifest winget-review
```

Review the publisher, version, archive hash, and `sawyer` alias.
In a disposable Windows profile, test installation, upgrade from the previous manifest, and removal.
Check the resolved command and version before and after upgrade.
For both channels, check that the standalone installer refuses to update the package.
Keep submission separate from review.
