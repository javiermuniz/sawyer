import assert from 'node:assert/strict'
import { platforms, repository, source } from './release.mjs'

// These digests are from the checked, immutable prerelease. Never select a beta via /latest.
const tag = 'v0.2.0-beta.1'
const commit = 'ed1cac6aab20d5b1560b2b5bc678956f3eb8cdfc'
const installer = '60b57cb8b183ea4fb68603c21fc1ef846349d386'
const digests = {
  'sawyer-aarch64-apple-darwin.tar.gz': '22075a23f74dcff3e9e8945d96ae07ce3235cc230c943d2018468594c2052938',
  'sawyer-x86_64-apple-darwin.tar.gz': '91544acfcd7b4835275d382f66d51b7359b09a9a3558041cc16f382f75c6ed9b',
  'sawyer-x86_64-pc-windows-msvc.zip': '63cf9649d753c108598a31cc208d25f1ac28ff701bdabf492a26e2c36236bcdf',
  'sawyer-x86_64-unknown-linux-gnu.tar.gz': 'a299656728c35923017c934cd052813daf4939b28a479781a77312ce517a7e84',
  'sawyer-x86_64-unknown-linux-musl.tar.gz': '2db79e885642db97b5a88f3837f7e2481193cbb685f4a5652049ca73c302840c',
  'sawyer-aarch64-unknown-linux-musl.tar.gz': '6938aa061fbe44f9c6bb87f36f776ffa7b3ca1bda05cde760f525d83bcd9d9db',
  'manifest.json': 'db2985dc667cda3dc00223e2266a61b222a037aa7d9024aa6c6d4d44d9aeb2b9',
  'SHA256SUMS.txt': '32c723cc334e010ca5e99f56da991fb4485840f47576faaaea86ca26e1d133cb',
  'source.tar.gz': '2a1312e1aadb12245d26e8ee126ff5f88f01f75298cfaa0cb784fd02f63905a2',
  'NOTICES.txt': '43b9d09e7d6025a9bcc83b8dfcc6dfb8e2a1705742749fcaec4214f99c9c4eca',
  'sawyer.cdx.json': 'f8f740f8fc5a4aa7b59620fab0a77ee8545d4ed564d3440c345e3ff31100282f',
}
const url = name => `${source}/releases/download/${tag}/${name}`
export const beta = {
  tag, commit, installer,
  notes: `${source}/releases/tag/${tag}`,
  review: `${source}/tree/${installer}/installers`,
  publisher: '3290445c10c23e3a11f6c6c9325e46d635074e5973a7567f58e0995466c8c461',
  manifest: url('manifest.json'), sums: url('SHA256SUMS.txt'),
  code: url('source.tar.gz'), notices: url('NOTICES.txt'), sbom: url('sawyer.cdx.json'),
  files: Object.entries(platforms).map(([target, label]) => {
    const name = `sawyer-${target}.${target.includes('windows') ? 'zip' : 'tar.gz'}`
    assert.match(digests[name], /^[a-f0-9]{64}$/)
    return { name, label, sha: digests[name], url: url(name) }
  }),
}

export function checkBeta(release) {
  assert.equal(release.tag_name, tag)
  assert.equal(release.html_url, beta.notes)
  assert.equal(release.target_commitish, commit)
  assert.equal(release.immutable, true)
  assert.equal(release.prerelease, true)
  assert.equal(release.draft, false)
  assert.deepEqual(release.assets.map(asset => asset.name).sort(), Object.keys(digests).sort())
  for (const asset of release.assets) {
    assert.equal(asset.browser_download_url, url(asset.name))
    assert.equal(asset.state, 'uploaded')
    assert.equal(asset.digest, `sha256:${digests[asset.name]}`)
  }
}

if (import.meta.main) {
  const response = await fetch(`https://api.github.com/repos/${repository}/releases/tags/${tag}`, {
    redirect: 'error', signal: AbortSignal.timeout(15000),
  })
  assert.equal(response.status, 200)
  checkBeta(await response.json())
  console.log(`Checked all ${Object.keys(digests).length} assets for ${tag}.`)
}
