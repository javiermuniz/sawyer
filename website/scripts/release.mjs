import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'

// Add a reviewed certificate fingerprint for each stable tag after signing.
// Never reuse the beta certificate or infer the pin from the downloaded ZIP.
const windowsPublishers = new Map([
  ['v0.3.1', 'db0f1528d6dd71bc45d6667170575c72ce720331318b5df5742d15d2ed297a37'],
  ['v0.3.0', 'db0f1528d6dd71bc45d6667170575c72ce720331318b5df5742d15d2ed297a37'],
  ['v0.2.5', '022d39844315c2f090e5b1da27bc7d10e7b7de2995931162f2052366e16a819a'],
  ['v0.2.4', '7e567d3e1ccce473dba0774ba3f28e779f94ddaa17aee9da3e47d3ed368f7a97'],
  ['v0.2.3', '6e8dae04b97eb2f52a10be0acf2df80c54c7638c0e8c2a1de95c50443a6dbb11'],
  ['v0.2.2', '4cde557f8fc7985768b3a0b82079c5c5ce6b04246374654be83e7ddb2286b66e'],
  ['v0.2.1', '073eab67cdb8b7da85ac0f35a47b39f06214ae47dba1d5d2b3be925de34b47e3'],
  ['v0.2.0', '136bdabc343391f55c3d7db869377d692562be26ab99895d1bec04dfea8e2710'],
])

// GitHub recorded the default branch for this existing tag. Never resolve that branch.
export function checkReleaseTarget(release, commit) {
  if (release.tag_name === 'v0.2.0') {
    assert.equal(release.id, 490625475)
    assert.equal(release.immutable, true)
    assert.equal(commit, 'e7ee8369ffd31071104005f39bb5c845380f28b3')
    assert.equal(release.target_commitish, 'main')
    return
  }
  assert.equal(release.target_commitish, commit)
}

export const repository = 'javiermuniz/sawyer'
export const source = `https://github.com/${repository}`
export const platforms = {
  'aarch64-apple-darwin': 'macOS · Apple silicon',
  'x86_64-apple-darwin': 'macOS · Intel',
  'x86_64-pc-windows-msvc': 'Windows · x64',
  'x86_64-unknown-linux-gnu': 'Linux · x64 · glibc',
  'x86_64-unknown-linux-musl': 'Linux · x64 · musl',
  'aarch64-unknown-linux-musl': 'Linux · ARM64 · musl',
}
const manifest = 'manifest.json'
const sums = 'SHA256SUMS.txt'
const hash = (bytes) => 'sha256:' + createHash('sha256').update(bytes).digest('hex')

async function get(url, asset = false) {
  const options = { redirect: 'manual', signal: AbortSignal.timeout(15000) }
  let response = await fetch(url, options)
  if (asset && response.status === 302) {
    const location = new URL(response.headers.get('location'))
    assert.equal(location.origin, 'https://release-assets.githubusercontent.com')
    response = await fetch(location, options)
  }
  assert.equal(response.status, 200, `Cannot load ${url}: ${response.status}`)
  return Buffer.from(await response.arrayBuffer())
}

export async function stable(load = get) {
  const release = JSON.parse(await load(`https://api.github.com/repos/${repository}/releases/latest`))
  return stableFromMetadata(release, load)
}

export async function stableFromMetadata(release, load = get) {
  const tag = release.tag_name
  assert.equal(release.immutable, true)
  assert.equal(release.draft, false)
  assert.equal(release.prerelease, false)
  assert.match(tag, /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/)
  const notes = `${source}/releases/tag/${tag}`
  assert.equal(release.html_url, notes)
  const url = (name) => `${source}/releases/download/${tag}/${name}`
  function check(name, digest) {
    const matches = release.assets.filter((asset) => asset.name === name)
    assert.equal(matches.length, 1, `Expected one ${name}`)
    const [asset] = matches
    assert.equal(asset.state, 'uploaded')
    assert(asset.size > 0)
    assert.equal(asset.browser_download_url, url(name))
    assert.equal(asset.digest, digest)
  }
  const raw = await load(url(manifest), true)
  check(manifest, hash(raw))
  if (tag === 'v0.2.0') assert.equal(hash(raw), 'sha256:e65757252cc4a0c643b3343a2e40cb1a32ddee91d5b043b6156092cdeda1399d')
  const data = JSON.parse(raw)
  assert.equal(data.schema, 1)
  assert.equal(data.protocol_version, 1)
  assert.equal(data.repository, repository)
  assert.equal(data.release, tag)
  assert.equal(`v${data.version}`, tag)
  for (const revision of [data.commit, data.runtime_commit]) assert.match(revision, /^[a-f0-9]{40}$/)
  checkReleaseTarget(release, data.commit)
  assert.deepEqual(Object.keys(data.assets).sort(), Object.keys(platforms).sort())
  const text = await load(url(sums), true)
  check(sums, hash(text))
  const lines = text.toString().trimEnd().split(/\r?\n/)
  assert.equal(lines.length, Object.keys(platforms).length)
  const files = Object.entries(platforms).map(([target, label]) => {
    const name = `sawyer-${target}.${target.includes('windows') ? 'zip' : 'tar.gz'}`
    assert.equal(data.assets[target], name)
    const sha = lines.find((line) => line.slice(64) === `  ${name}`)?.slice(0, 64)
    assert.match(sha, /^[a-f0-9]{64}$/)
    check(name, `sha256:${sha}`)
    return { name, label, sha, url: url(name) }
  })
  const evidence = ['source.tar.gz', 'NOTICES.txt', 'sawyer.cdx.json']
  assert.equal(release.assets.length, files.length + evidence.length + 2)
  for (const name of evidence) {
    const digest = release.assets.find(asset => asset.name === name)?.digest
    assert.match(digest, /^sha256:[a-f0-9]{64}$/)
    check(name, digest)
  }
  return { tag, notes, files, publisher: windowsPublishers.get(tag), manifest: url(manifest), sums: url(sums),
    code: url('source.tar.gz'), notices: url('NOTICES.txt'), sbom: url('sawyer.cdx.json'),
    commit: data.commit, runtimeCommit: data.runtime_commit }
}

export function releaseMetadata(release) {
  assert.match(release.tag, /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/)
  assert.match(release.commit, /^[a-f0-9]{40}$/)
  assert.match(release.runtimeCommit, /^[a-f0-9]{40}$/)
  assert.match(release.publisher, /^[a-f0-9]{64}$/, 'Review the Windows signing certificate for this release')
  assert.equal(release.files.length, Object.keys(platforms).length)
  const assets = {}
  for (const target of Object.keys(platforms)) {
    const name = `sawyer-${target}.${target.includes('windows') ? 'zip' : 'tar.gz'}`
    const matches = release.files.filter((file) => file.name === name)
    assert.equal(matches.length, 1, `Missing or duplicate ${target}`)
    assert.match(matches[0].sha, /^[a-f0-9]{64}$/)
    assets[target] = { name, sha256: matches[0].sha }
  }
  return {
    schema: 1,
    repository,
    tag: release.tag,
    version: release.tag.slice(1),
    commit: release.commit,
    runtimeCommit: release.runtimeCommit,
    notesUrl: release.notes,
    windowsPublisherSha256: release.publisher,
    assets,
  }
}
