import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { beta, checkBeta } from './beta.mjs'
import { bootstrap, windowsSetup } from './installers.mjs'
import { repository, stable } from './release.mjs'

// Run on a trusted publishing machine, never inside the downloaded script.
const gh = (...args) => execFileSync('gh', args, {
  env: { ...process.env, GH_HOST: 'github.com', GH_PROMPT_DISABLED: '1' },
  encoding: 'utf8', timeout: 180000,
})
const release = process.env.SITE_MODE === 'stable' ? await stable() : beta
const { tag, commit, files } = release
const api = path => JSON.parse(gh('api', '--hostname', 'github.com', `repos/${repository}/${path}`))
if (release === beta) checkBeta(api(`releases/tags/${tag}`))
assert.equal(api(`commits/${tag}`).sha, commit)
assert.equal(readFileSync('dist/install.sh', 'utf8'), bootstrap(release))
assert.equal(readFileSync('dist/setup.ps1', 'utf8'), windowsSetup(release))
const folder = mkdtempSync(join(tmpdir(), 'sawyer-downloads-'))
try {
  for (const { name, sha } of files) {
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
