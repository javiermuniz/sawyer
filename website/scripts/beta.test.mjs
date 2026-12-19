import { test } from 'node:test'
import assert from 'node:assert/strict'
import { beta, checkBeta } from './beta.mjs'

function fixture() {
  const evidence = [
    [beta.code, '2a1312e1aadb12245d26e8ee126ff5f88f01f75298cfaa0cb784fd02f63905a2'],
    [beta.notices, '43b9d09e7d6025a9bcc83b8dfcc6dfb8e2a1705742749fcaec4214f99c9c4eca'],
    [beta.sbom, 'f8f740f8fc5a4aa7b59620fab0a77ee8545d4ed564d3440c345e3ff31100282f'],
    [beta.manifest, 'db2985dc667cda3dc00223e2266a61b222a037aa7d9024aa6c6d4d44d9aeb2b9'],
    [beta.sums, '32c723cc334e010ca5e99f56da991fb4485840f47576faaaea86ca26e1d133cb'],
  ]
  return {
    tag_name: 'v0.2.0-beta.1', target_commitish: beta.commit, html_url: beta.notes,
    draft: false, immutable: true, prerelease: true,
    assets: [...evidence, ...beta.files.map(file => [file.url, file.sha])].map(([url, sha]) => ({
      name: url.split('/').pop(), browser_download_url: url, digest: `sha256:${sha}`, state: 'uploaded',
    })),
  }
}

test('the public beta has six archives and five evidence files', () => {
  const release = fixture()
  assert.equal(release.assets.length, 11)
  checkBeta(release)
  for (const change of [{ draft: true }, { immutable: false }, { prerelease: false },
    { tag_name: 'v0.2.0' }, { target_commitish: 'main' }, { assets: release.assets.slice(1) }]) {
    assert.throws(() => checkBeta({ ...release, ...change }))
  }
})

test('reject changed downloads, including the corresponding source', () => {
  for (const key of ['browser_download_url', 'digest', 'state', 'name']) {
    const release = fixture()
    release.assets[0][key] = 'changed'
    assert.throws(() => checkBeta(release))
  }
})
