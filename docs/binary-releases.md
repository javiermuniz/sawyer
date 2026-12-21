# Sawyer binaries

The Release workflow builds six archives from one commit on the first-parent history of `main`.
The source commit selects the CLI version and the locked runtime revision.
The workflow revision supplies the packaging scripts.

Do not change old releases or move tags.
The public steps below describe prerequisites. They do not indicate enrollment or approval.

## License and source

Sawyer uses [GNU AGPL version 3 only](../LICENSE). Before distributing any binary, provide the license, copyright notices and applicable third-party notices. Provide the exact Corresponding Source under section 6. Include the scripts needed to build and install the executable. For downloads, offer equivalent source access alongside the binary at no additional charge. Check these obligations separately for each distribution channel, including bundled copies. A checksum or SBOM does not replace source access.

## Distribution contract

The manifest keeps schema 1 and ACP v1. It records the actual repository, tag, source commit, runtime commit, CLI version and six filenames.
The targets are Apple Silicon, Intel macOS, x86-64 Windows MSVC, x86-64 GNU Linux and static musl Linux for x86-64 and ARM64.
Keep `sawyer-<target>.tar.gz` on Unix and `sawyer-<target>.zip` on Windows.
Each archive contains only `sawyer` or `sawyer.exe` at its root.
GNU Linux requires at most glibc 2.35. The musl programs must not require a dynamic loader or shared libraries.

Development builds contain `manifest.json`, `SHA256SUMS.txt` and six archives.
Public stable and beta releases add `source.tar.gz`, `sawyer.cdx.json` and `NOTICES.txt` outside the executable archives.
Both checksum lists cover exactly six archives. GitHub attestations cover all eleven public files, including the source archive. Check immutable status, channel and all digests after publication.
Before changing the manifest format, test both inventories with existing consumers.

## Check the live stable installers

After the stable website deployment succeeds, run **Production installer checks** from `main` in GitHub Actions. The workflow needs the `website-dist` artifact from the latest successful deployment. It compares each live script with the deployed bytes before execution. It checks both Mac architectures and Windows x64 on disposable runners. The Windows test uses a standard user. Each test checks the installed version and refuses replacement.

If a digest differs, stop and review the deployment. If the artifact expired, repeat the reviewed deployment before another check. The workflow does not deploy, sign or call a model.

## First signed beta

`v0.2.0-beta.1` is a prerelease. It must never become the latest stable release. It uses the same source requirements as stable releases. The source archive contains the tagged checkout and locked Cargo sources. It has a separate attestation. Only the six executable archives belong in `SHA256SUMS.txt`.

Use the [beta installation instructions](https://github.com/javiermuniz/sawyer/blob/main/.github/scripts/beta.md) only after publication. The stable installers reject the beta. Do not publish a development build as a substitute.

For this tag only, the sole maintainer must approve each protected job. Require that account for `beta-apple-signing`, `beta-windows-signing`, `beta-provenance`, and `beta-release`. Disable administrator bypass. Limit each environment to the exact tag. The stable environments remain separate.

1. On a trusted machine, review `.github/scripts/configure_beta.py` from the approved checkout. Run `python3 -I .github/scripts/configure_beta.py apple` with the Apple credentials described below. Enter local file paths for the PKCS#12 and App Store Connect files. Enter the password only at the GitHub CLI prompt.
2. For Windows, use a dedicated Azure identity with the signing role on the approved certificate profile only. Use issuer `https://token.actions.githubusercontent.com` and audience `api://AzureADTokenExchange`. Use `beta-windows-signing` in the immutable subject described under Windows enrollment. Run `python3 -I .github/scripts/configure_beta.py windows`. Enter the exact publisher subject, not a display name. No Azure password is required.
3. Check the main push CI, the release rehearsal, and the protected environments. Check that `gh api repos/javiermuniz/sawyer/immutable-releases --jq .enabled` returns `true`. The workflow token has no administrative access to this setting.
4. Set `PUBLIC_BETA_COMMIT` to the approved full SHA only. Keep `PUBLIC_RELEASE_COMMIT` unset. Permit only the release operator to create the exact tag. Keep update and deletion blocked. Push the tag at that SHA.
5. Check the workflow source before approving signing and provenance. Before approving publication, check the candidate inventory, signatures, source, and attestations. Record the Windows signer certificate SHA-256 from the checked candidate. Share it separately with testers.
6. Check the immutable prerelease, its downloads, and the absence of a new stable release. Clear `PUBLIC_BETA_COMMIT` after publication or cancellation.

## Development builds

Select a main commit that passed CI. Run this command from the Sawyer repository:

```sh
gh workflow run release.yml --ref main -f revision=<full-main-sha>
```

By default, this uploads only workflow artifacts. The `candidate` artifact contains the complete distribution.
For a non-beta workspace version, add `-f publish=true` to publish a development prerelease.
The prerelease name is `dev-<full-main-sha>`. It does not replace the latest stable release.

## Repository controls

1. Protect `main`. Require review for workflows, scripts, manifests and lockfiles. Restrict Actions to reviewed revisions.
2. Create tag rules for `v*` and `dev-*`. Restrict creation to the release operator and the required development automation respectively.
   Prohibit updates and deletion. Do not grant a general bypass. Test the rules with a disposable repository first.
3. Enable immutable releases in repository settings before publication. Check that the setting applies to new releases. Existing releases do not change.
4. Restrict `stable-release`, `apple-signing`, `windows-signing` and `provenance` to the same single version tag. Do not use wildcards.
   Require `javiermuniz` to approve only `stable-release`. Signing and provenance run automatically. Disable administrator bypass in all four environments.
   Keep signing credentials in their separate environments. Restrict `development-release` to `main`. Keep the beta controls separate.
5. Keep the public repository variable `PUBLIC_RELEASE_COMMIT` unset until enrollment, rules, dependency review and rehearsal are complete.
   Set it to one reviewed full SHA before the tag push. Clear it after publication or cancellation.
   This variable does not replace environment protection. GitHub can create an unprotected environment if its name does not exist.

Before creating the stable tag, review the workflow and signing scripts at the selected commit. Run `python3 -I .github/scripts/configure_beta.py check --stable vX.Y.Z` with the exact tag. This read-only check requires access to the repository environments. If it fails, stop.

Creating the protected tag authorizes signing and provenance after the build and evidence checks pass. Signed workflow artifacts can be accessible before publication. The single approval controls publication of the immutable GitHub release. Follow [candidate qualification](#candidate-qualification) before approving it.

The stable gate checks the latest `ci.yml` main push for that SHA in the same repository.
It requires all three OS jobs and the model replay in one successful attempt. A pull request or manual run does not qualify.
If a partial rerun omitted jobs, rerun all jobs. Wait for success before tagging `vX.Y.Z` at the workspace version.
Never tag an old workflow that lacks these controls.

## Apple enrollment

Start Apple Developer Program enrollment before scheduling a public release. Complete identity checks and accept current agreements.
Request a Developer ID Application certificate. Export its private key and certificate as a password-protected PKCS#12 file.
Create an App Store Connect team API key with notarization access. Keep the original files in the approved key store.

For stable enrollment, run `python3 -I .github/scripts/configure_beta.py apple --stable vX.Y.Z` with the exact tag from a trusted local terminal. The helper checks all four stable policies before accepting credentials. Without `--stable`, it selects the beta. Do not transfer signing keys through chat or issue trackers.

In `apple-signing`, set `DEVELOPER_ID_P12` and `NOTARY_P8` to single-line base64 secrets.
Set `P12_PASSWORD` as a secret. Set `APPLE_TEAM_ID`, `DEVELOPER_ID`, `NOTARY_KEY_ID` and `NOTARY_ISSUER` as environment variables.
Use the full `Developer ID Application: Name (TEAMID)` identity. Record rotation dates and revoke compromised credentials.

Each native runner signs with the hardened runtime and a secure timestamp. It submits a temporary ZIP and requires `Accepted`.
The workflow deletes its temporary keychain. It does not staple a standalone Mach-O file.
On clean Apple Silicon and Intel systems, download the candidate through a browser. Preserve quarantine.
Check `codesign --verify --strict --check-notarization -R='notarized' sawyer` and `codesign -dv --verbose=4 sawyer`.
Use [Apple's standalone code check](https://developer.apple.com/forums/thread/130379) instead of the `spctl` app assessment.
Check the team, timestamp and runtime flags. Test online Gatekeeper access, terminal startup and embedded JavaScript.
If Gatekeeper blocks execution, stop promotion. Do not remove quarantine.

## Windows enrollment

Check [Artifact Signing eligibility](https://learn.microsoft.com/azure/artifact-signing/) for the publisher type and region.
Complete public trust identity validation. Create a signing account and a public trust certificate profile.
Grant only `Artifact Signing Certificate Profile Signer` on that certificate profile. Configure GitHub OIDC with audience `api://AzureADTokenExchange`.
This repository uses immutable owner and repository IDs. Check both IDs before creating an exact federated credential:

```sh
gh api repos/javiermuniz/sawyer --jq '"repo:javiermuniz@\(.owner.id)/sawyer@\(.id):environment:beta-windows-signing"'
```

For stable releases, use `windows-signing` instead of `beta-windows-signing` in a separate credential. Do not store an Azure client secret.

In `windows-signing`, set `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID`, `SIGNING_ENDPOINT`, `SIGNING_ACCOUNT` and `SIGNING_PROFILE`.
Set `WINDOWS_PUBLISHER` to the exact certificate subject from the approved profile.
The job checks the Authenticode signature, timestamp and publisher before packaging.
On clean Windows, extract the downloaded ZIP. Check `Get-AuthenticodeSignature .\sawyer.exe | Format-List *` against the approved subject.
Test standalone execution and host launch. SmartScreen can warn about a new publisher or binary. Stop and investigate instead of bypassing the warning.

## Dependencies and release review

Run `python3 .github/scripts/evidence.py` in a clean source checkout. Install `cargo-audit` 0.23.0. Run `python3 .github/scripts/audit.py` against the current RustSec database.

The script runs `cargo audit` without exclusions. It checks the dependency graph for all targets. It requires exactly one crates.io `rmcp` 3.16.0 with only `client` and `transport-async-rw`.
Any other version, source or feature set blocks signing. Keep the SDK HTTP and OAuth features disabled.
The CycloneDX inventory covers all Cargo workspace packages and targets, including test dependencies. It is not a linked-code analysis.
Review the lockfile, git revisions, advisories, license alternatives, nested native libraries, runtime and compiler redistribution terms.
Check QuickJS notices and continued source availability for MPL packages. Supply missing terms in `.github/scripts/notices/<crate>@<version>.txt`.
Review `NOTICES.txt` against the upstream sources. Generated text alone does not establish permission to redistribute.
Before approval, resolve missing obligations and review every new exception in `evidence.py`.
Enable Dependabot security updates in repository settings. Review the weekly Cargo, npm and GitHub Actions proposals in `.github/dependabot.yml`.
Require reviewed pull requests, full action pins and CI. Do not enable automatic merges.

## Candidate qualification

Run `python3 -m unittest discover -s .github/scripts` and `actionlint .github/workflows/release.yml`.
The workflow checks architecture, linkage, extracted versions, ACP initialization, a loopback model catalog, JavaScript execution, session replay and print mode.
Signing jobs never execute the candidate. Execution uses separate runners without signing credentials.

Before approving `stable-release`, download the `candidate` artifact. Test all six targets on clean machines.
Use independently checked executables from the candidate and the previous managed pin:

```sh
python3 .github/scripts/roundtrip.py /path/to/candidate/sawyer /path/to/previous/sawyer
```

The previous binary creates a temporary session. The candidate loads it. The previous binary loads it again.
Also test a copy of an existing session, interactive `--resume <id> -i`, a seeded prompt and host catalog routing.
Run live provider tests separately with trusted accounts. Do not supply provider credentials to this workflow.
Record the run ID, source, file digests, OS, architecture, pin, signature results and failures for each target.
If any check fails or times out, reject promotion. Keep the previous managed executable available for rollback.

## Publication and recovery

The publisher checks the tag source and stages a draft. It compares all server digests before publication.
If an upload fails, inspect the draft. Rerun only the failed publishing job with the same candidate.
The publisher uploads only missing files. A changed, extra or incomplete server asset stops publication.
If recovery requires a clean draft, obtain separate approval to discard only the unpublished draft. Keep the protected tag.
After publication, check GitHub's immutable status. Never replace assets. For corrections, release a new version or a new development commit.

For public stable downloads, use a known tag and independently trusted commit. Run these checks in a directory with only the release files:

```sh
set -e
repo=javiermuniz/sawyer
for file in SHA256SUMS.txt manifest.json sawyer.cdx.json NOTICES.txt sawyer-*.tar.gz sawyer-*.zip; do
  gh attestation verify "$file" --repo "$repo" --source-ref "refs/tags/$TAG" \
    --source-digest "$COMMIT" --signer-workflow "$repo/.github/workflows/release.yml"
done
sha256sum -c SHA256SUMS.txt
```

Check the repository, tag, commit, runtime, schema, protocol and exact filenames in `manifest.json` before extraction.
If a digest, signer, source or native signature differs, reject the download. A checksum from the same untrusted source cannot establish authenticity.
