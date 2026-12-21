# Sawyer website

This directory builds static HTML for `https://sawyer.build`. The site has no account, backend, analytics or remote fonts.
Starlight indexes the built pages with Pagefind. Search requires JavaScript. Installation and the terminal example do not.

## Website notices

The build generates `/notices.txt` from the installed packages in `src/pages/notices.txt.js`. It checks the versions against `package-lock.json`. When website dependencies change, review the list and check nested attribution requirements. The file does not cover the Sawyer executable.

## Local checks

Use Node.js 24 and npm from `website/`. Install dependencies before you go offline.

```sh
npm ci --ignore-scripts
npm test
ASTRO_TELEMETRY_DISABLED=1 npm run build
npm run preview -- --host 127.0.0.1 --port 4321
```

Open `http://127.0.0.1:4321/` for the homepage and `/docs/` for search. For a remote terminal, forward port 4321 over a private connection. Keep the server bound to loopback.

The default `SITE_MODE=public` uses no release service. It uses a pinned inventory to generate the links and `/install.sh`.
The CLI reference must match the download. The beta uses `scripts/beta-help.txt` from the checked beta executable. Compare its output with `sawyer --help` and the tagged source before changing the fixture. Stable builds read `crates/cli/src/args.rs` from the release commit, not the website checkout.
Edit Markdown in `src/content/docs/docs/`. The build generates `cli.md`, `settings.md` and `project/`. Edit the original files listed in `scripts/guides.mjs` instead.
The build checks local links, anchors, canonical URLs and assets. Check external links separately before deployment.

Stop the preview before the browser tests. These tests start a separate server on loopback.

```sh
npx playwright install --with-deps chromium --only-shell
npm run ui
```

To use an existing Chromium executable, set `CHROMIUM_PATH`. Check the layout at desktop size and at 320 pixels.
Use Tab and Enter to follow the installation link without JavaScript. Check search, focus, contrast and the terminal transcript with a screen reader.

Run `node scripts/demo.mjs ../target/debug/sawyer` with the candidate path. If you omit the path, the script uses `sawyer` on PATH.
This optional check sends the documented task to a loopback fixture in a temporary directory. It checks the file attachment and tool selection.
The response is a fixed example, not a benchmark. The website workflow does not install Sawyer.

## Public beta build

Use a clean, reviewed checkout without deployment credentials. Run these commands from `website/`:

```sh
SITE_MODE=public npm run build
SITE_MODE=public npm run ui
```

This mode uses the pinned beta inventory in `scripts/beta.mjs`. Before deployment, run `node scripts/beta.mjs` with Node 24.2 or later to check the immutable GitHub prerelease. The offline build links to GitHub for binaries. It generates a first-install script from `installers/bootstrap.sh` with pinned SHA-256 values. It omits managed stable scripts, the checklist and the rehearsal guide. Check the artifact inventory and scan it for secrets before deployment.

## Stable candidate

After publication, dispatch **Website checks** on a reviewed main revision with `mode: stable`.
Alternatively, run `SITE_MODE=stable npm run build` from this directory.
Local builds request the latest published release from the public GitHub API without credentials.
For stable deployment, a separate step reads the same metadata with the workflow's read-only GitHub token.
The build receives only a file path in `SAWYER_RELEASE_METADATA`. The download check requests fresh metadata through GitHub CLI.
It accepts only a stable version, schema 1, protocol 1, the public repository and six known targets.
It compares `SHA256SUMS.txt` with GitHub asset digests. It also checks the manifest and checksum file digests.
It never mirrors archives. This check does not replace signature or provenance checks.

GitHub recorded `main` as the target for `v0.2.0`. The site checks its immutable release ID, manifest digest and exact commit instead of resolving the branch. Other releases must name the commit directly. The installer build also checks the Git tag. The deployment checks provenance for every asset.

Review the complete `installers/` directory before dispatch. Stable builds check the release tag, manifest revision, and installer source against the checkout.
They generate `/install.sh` and `/setup.ps1` with stable pins. Before promotion, check the Windows certificate against the signing record. Add its SHA-256 under the exact tag in `windowsPublishers` in `scripts/release.mjs`. Never copy a pin from an earlier version. Without a reviewed pin, the stable site build fails. They also assemble `/manage.sh` and `/install.ps1` with readable Python helpers. They fail on any source mismatch.

Before deploying either mode, run `node scripts/check-downloads.mjs` on the reviewed build with an authenticated GitHub CLI. It checks the immutable release, downloaded bytes and workflow provenance. Stop if any check fails. Users of the quick installer need no GitHub account.
Do not upload a preview as a stable candidate. If validation fails, correct the release or build inputs before another dispatch.
The Website checks workflow has no deployment credentials. Never deploy artifacts from pull requests.
Fork checks use no production secrets. Inspect untrusted artifacts in isolated browser origins, never on the production domain.

## Production deployment

`.github/workflows/website-deploy.yml` deploys `https://sawyer.build` to Cloudflare Workers Static Assets.
It runs only on pushes to `main` for website paths and on manual `workflow_dispatch` runs on `main`.
It never runs on pull requests or forks.
Pushes and manual dispatches default to `stable`. For an intentional rollback to the pinned beta, dispatch `public` manually. Local builds and PR previews still default to the offline beta fixture.

The `verify` job runs without deployment secrets.
It runs `npm ci --ignore-scripts`, `npm test`, `npm run build`, `npm run ui`, and `node scripts/check-downloads.mjs`.
If all checks pass, it uploads `website/dist` as the `website-dist` workflow artifact.

The `deploy` job runs after `verify` passes.
It targets the `website-production` environment, which allows only protected branches.
Configure `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID` as secrets in the `website-production` environment.
The job downloads `website-dist` into `website/dist` and checks both Cloudflare secrets before deployment.
It runs `npx --yes wrangler@4.176.0 deploy` in `website/` with `wrangler.jsonc`.
Do not add `wrangler` to `website/package.json` or `package-lock.json`, because that changes `/notices.txt`.
After deployment, the job runs `curl -fsSI https://sawyer.build/` to check HTTP 200 and the `Content-Security-Policy` header.

## Launch checklist for a separate deployment review

1. Check ownership of `sawyer.build` and its DNS zone. Prefer Cloudflare Workers Static Assets if the owner permits it.
2. Otherwise check domain ownership for GitHub Pages. Arrange equivalent headers separately because Pages does not apply `_headers`.
3. Test the exact `dist/` artifact on an isolated origin. Check `_headers`, Pagefind, script content types and cache settings.
4. Check the certificate, HTTP to HTTPS redirects and the `www` redirect to the apex. Preserve paths and queries.
5. Check public source links, version links, checksums and installer bytes against the reviewed revision.
6. Save the previous good artifact and revision before promotion. If checks fail after promotion, restore that artifact and repeat the checks.

Neither workflow manages DNS or installs Sawyer.
For Cloudflare, use `wrangler.jsonc` as a static assets template only. Disable the public development subdomain. Provision the approved zone separately.
Deploy only the exact reviewed artifact for the approved mode and domain. Keep the previous deployment active if any check fails.
