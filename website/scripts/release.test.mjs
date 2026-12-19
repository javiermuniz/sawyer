import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { platforms, repository, source, stable } from './release.mjs'

function fixture(change = () => {}) {
  const tag = 'v1.2.3'
  const assets = Object.fromEntries(
    Object.keys(platforms).map((target) => [
      target,
      `sawyer-${target}.${target.includes('windows') ? 'zip' : 'tar.gz'}`,
    ]),
  )
  const manifest = {
    schema: 1,
    protocol_version: 1,
    repository,
    release: tag,
    version: '1.2.3',
    assets,
    commit: 'a'.repeat(40),
    runtime_commit: 'b'.repeat(40),
  }
  const files = Object.values(assets)
  const sums = files.map((name) => `${'a'.repeat(64)}  ${name}\n`)
  const base = `${source}/releases/download/${tag}/`
  const release = {
    tag_name: tag,
    target_commitish: manifest.commit,
    immutable: true,
    draft: false,
    prerelease: false,
    html_url: `${source}/releases/tag/${tag}`,
    assets: [],
  }
  const asset = (name, digest) => ({
    name,
    state: 'uploaded',
    size: 1,
    digest,
    browser_download_url: base + name,
  })
  release.assets = [...files, 'source.tar.gz', 'NOTICES.txt', 'sawyer.cdx.json'].map((name) => asset(name, `sha256:${'a'.repeat(64)}`))
  change(release, manifest, sums)
  const responses = new Map()
  for (const [name, data] of [
    ['manifest.json', JSON.stringify(manifest)],
    ['SHA256SUMS.txt', sums.join('')],
  ]) {
    responses.set(base + name, data)
    release.assets.push(asset(name, 'sha256:' + createHash('sha256').update(data).digest('hex')))
  }
  responses.set(`https://api.github.com/repos/${repository}/releases/latest`, JSON.stringify(release))
  return (url) => Buffer.from(responses.get(url))
}

test('stable public release has six checked downloads', async () => {
  const result = await stable(fixture())
  assert.equal(result.files.length, 6)
  assert.equal(result.tag, 'v1.2.3')
  assert(result.code.endsWith('/source.tar.gz'))
  assert(result.sbom.endsWith('/sawyer.cdx.json'))
  assert(result.notices.endsWith('/NOTICES.txt'))
})
for (const [name, change] of Object.entries({
  mutable: (r) => (r.immutable = false),
  commit: (r) => (r.target_commitish = 'main'),
  source: (r) => (r.assets = r.assets.filter(file => file.name !== 'source.tar.gz')),
  sbom: (r) => (r.assets.at(-1).digest = 'bad'),
  extra: (r) => r.assets.push({ name: 'unreviewed' }),
  draft: (r) => (r.draft = true),
  prerelease: (r) => (r.prerelease = true),
  tag: (r) => (r.tag_name = 'dev-abc'),
  origin: (r) => (r.assets[0].browser_download_url = 'https://example.com/archive'),
  missing: (r) => r.assets.pop(),
  duplicate: (r) => r.assets.push(r.assets[0]),
  digest: (r) => (r.assets[1].digest = 'sha256:' + 'b'.repeat(64)),
  upload: (r) => (r.assets[1].state = 'starter'),
  schema: (_, m) => (m.schema = 2),
  repository: (_, m) => (m.repository = 'other/sawyer'),
  version: (_, m) => (m.version = '1.2.1'),
  revision: (_, m) => (m.commit = 'main'),
  filename: (_, m) => (m.assets[Object.keys(platforms)[0]] = '../file'),
  checksums: (_, _m, lines) => (lines[0] = lines[1]),
}))
  test(`reject ${name}`, async () => assert.rejects(stable(fixture(change))))
