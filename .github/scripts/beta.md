## Sawyer 0.2.0-beta.1

This is a test release. It does not replace a stable installation. Use a disposable project. Sawyer can run commands and edit files with your permissions.

Use the [corrected installer](https://github.com/javiermuniz/sawyer/blob/d7cc4c638f214a5ac415c140866e0fcd4001d1d7/installers/beta.py). It uses the GitHub CLI repository format and checks notarization for standalone macOS executables. The binaries and their source still come from `v0.2.0-beta.1`.

Start in a trusted directory without a `sawyer-beta-src` subdirectory. If a command fails, stop.

### macOS and Linux

Use Git, Python 3.11 or later, and a current GitHub CLI with `gh release verify-asset` and `gh attestation verify`. Sign in to GitHub before installation.

```sh
mkdir sawyer-beta-src && cd sawyer-beta-src
git init -q
git fetch --depth 1 https://github.com/javiermuniz/sawyer.git d7cc4c638f214a5ac415c140866e0fcd4001d1d7
git checkout --detach d7cc4c638f214a5ac415c140866e0fcd4001d1d7
python3 -I installers/beta.py
export SAWYER_CONFIG_DIR="$HOME/.sawyer-beta"
export SAWYER_SESSION_DIR="$SAWYER_CONFIG_DIR/sessions"
"$HOME/.local/bin/sawyer-beta" --version
```

The installer selects the native archive. On Apple Silicon, run Terminal natively and check that `uname -m` prints `arm64`. If Gatekeeper blocks the executable, stop. Do not remove quarantine.

### Windows x64

Use Python 3.11 or later, PowerShell 7, Git, and a current GitHub CLI. Sign in to GitHub before installation. Get the approved certificate SHA-256 fingerprint separately from the maintainer. Never derive the expected fingerprint from the download.

```powershell
New-Item -ItemType Directory sawyer-beta-src -ErrorAction Stop | Out-Null
Set-Location sawyer-beta-src
git init -q
git fetch --depth 1 https://github.com/javiermuniz/sawyer.git d7cc4c638f214a5ac415c140866e0fcd4001d1d7
git checkout --detach d7cc4c638f214a5ac415c140866e0fcd4001d1d7
$env:SAWYER_BETA_PUBLISHER_SHA256 = Read-Host 'Approved certificate SHA-256'
py -3 -I installers/beta.py --publisher-sha256 $env:SAWYER_BETA_PUBLISHER_SHA256
$env:SAWYER_CONFIG_DIR = "$HOME\.sawyer-beta"
$env:SAWYER_SESSION_DIR = "$env:SAWYER_CONFIG_DIR\sessions"
& "$env:LOCALAPPDATA\Sawyer\bin\sawyer-beta.exe" --version
```

### First test

Expect `sawyer 0.2.0-beta.1`. Keep both variables set in the test shell. Change to a trusted sample project. Run the installed executable with `login`, then `--list-models`. Review [provider billing](https://sawyer.build/docs/providers/) before sending a prompt. Start with `-i --tools read,grep,find,ls`.

To remove the beta, sign out with `logout` and remove only the installed `sawyer-beta` or `sawyer-beta.exe` file. The beta configuration and sessions remain separate. The installer does not edit `PATH`.

### Downloads and source

The six archives cover Apple Silicon, Intel macOS, Windows x64, Linux x64 with glibc 2.35 or later, and static Linux x64 and ARM64. The installer checks release assets, checksums, workflow provenance, and applicable native signatures.

`source.tar.gz` contains the exact Sawyer source, license, build scripts, and locked Cargo sources. Extract it and run `cargo build --release --frozen --bin sawyer` from `sawyer/` with the pinned Rust toolchain and native build tools. See `NOTICES.txt` and `sawyer.cdx.json` for dependency information.
