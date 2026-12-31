import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { beta, checkBeta } from './beta.mjs'
import { bootstrap, windowsSetup } from './installers.mjs'
import { checkReleaseTarget, releaseMetadata, repository, stableFromMetadata } from './release.mjs'

// Run on a trusted publishing machine, never inside the downloaded script.
const gh = (...args) => execFileSync('gh', args, {
  env: { ...process.env, GH_HOST: 'github.com', GH_PROMPT_DISABLED: '1' },
  encoding: 'utf8', timeout: 180000,
})
const api = path => JSON.parse(gh('api', '--hostname', 'github.com', `repos/${repository}/${path}`))
const release = process.env.SITE_MODE === 'stable' ? await stableFromMetadata(api('releases/latest')) : beta
const { tag, commit, files } = release
const metadata = api(`releases/tags/${tag}`)
if (release === beta) checkBeta(metadata)
assert.equal(metadata.tag_name, tag)
assert.equal(metadata.immutable, true)
assert.equal(metadata.draft, false)
assert.equal(metadata.prerelease, release === beta)
checkReleaseTarget(metadata, commit)
const evidence = ['manifest.json', 'SHA256SUMS.txt', 'source.tar.gz', 'NOTICES.txt', 'sawyer.cdx.json'].map(name => {
  const matches = metadata.assets.filter(asset => asset.name === name)
  assert.equal(matches.length, 1)
  assert.equal(matches[0].state, 'uploaded')
  assert.match(matches[0].digest, /^sha256:[a-f0-9]{64}$/)
  return { name, sha: matches[0].digest.slice(7) }
})
assert.equal(metadata.assets.length, files.length + evidence.length)
assert.equal(api(`commits/${tag}`).sha, commit)
assert.equal(readFileSync('dist/install.sh', 'utf8'), bootstrap(release))
assert.equal(readFileSync('dist/setup.ps1', 'utf8'), windowsSetup(release))
if (process.env.SITE_MODE === 'stable') {
  assert.equal(readFileSync('dist/release.json', 'utf8'), JSON.stringify(releaseMetadata(release), null, 2) + '\n')
}
const folder = mkdtempSync(join(tmpdir(), 'sawyer-downloads-'))
try {
  for (const { name, sha } of [...files, ...evidence]) {
    const path = join(folder, name)
    gh('release', 'download', tag, '-R', repository, '--pattern', name, '--dir', folder)
    assert.equal(createHash('sha256').update(readFileSync(path)).digest('hex'), sha)
    gh('release', 'verify-asset', tag, path, '-R', repository)
    gh('attestation', 'verify', path, '--repo', repository, '--source-ref', `refs/tags/${tag}`,
      '--source-digest', commit, '--signer-workflow', `${repository}/.github/workflows/release.yml`,
      '--deny-self-hosted-runners')
    console.log(`Checked ${tag} ${name}`)
  }
} finally {
  rmSync(folder, { recursive: true, force: true })
}
