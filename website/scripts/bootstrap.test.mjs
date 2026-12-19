import assert from 'node:assert/strict'
import { test } from 'node:test'
import { createHash } from 'node:crypto'
import { execFileSync, spawnSync } from 'node:child_process'
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { beta } from './beta.mjs'
import { bootstrap, windowsSetup } from './installers.mjs'

test('Windows quick install requires a unique archive and an independent signer pin', () => {
  const script = windowsSetup(beta)
  const zip = beta.files.find(file => file.name.endsWith('.zip'))
  for (const text of [zip.sha, beta.publisher, beta.tag.slice(1), 'sawyer-beta.exe',
    'Get-AuthenticodeSignature', 'TimeStamperCertificate', 'Get-FileHash']) assert(script.includes(text))
  assert(!/Invoke-Expression|ExecutionPolicy|Unblock-File|gh auth|git fetch|python/i.test(script))
  assert.throws(() => windowsSetup({ ...beta }))
  const stable = { tag: 'v1.2.3', files: beta.files, publisher: '1'.repeat(64) }
  assert(!windowsSetup(stable).includes('sawyer-beta.exe'))
  for (const change of [{ publisher: undefined }, { publisher: 'xyz' }, { files: [zip, zip] },
    { files: [] }, { files: [{ ...zip, sha: 'bad' }] }, { tag: 'dev-test' }]) {
    assert.throws(() => windowsSetup({ ...stable, ...change }))
  }
})

test('bootstrap accepts only the pinned beta or stable versions', () => {
  const script = bootstrap(beta)
  assert(!script.includes('@VERSION@'))
  for (const file of beta.files.filter(file => file.name.endsWith('.tar.gz'))) assert(script.includes(file.sha))
  assert.throws(() => bootstrap({ ...beta }))
  assert.throws(() => bootstrap({ ...beta, tag: 'dev-test' }))
  assert.throws(() => bootstrap({ ...beta, tag: 'v1.0.0', files: [] }))
  assert.throws(() => bootstrap({ ...beta, tag: 'v1.0.0', files: beta.files.map(file => ({ ...file, sha: 'bad' })) }))
})

const linux = process.platform === 'linux' && process.getuid() !== 0
function fixture(t) {
  const root = mkdtempSync('/tmp/sawyer quick ')
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const home = join(root, 'private home')
  const bin = join(home, '.local/bin')
  mkdirSync(home, { mode: 0o700 })
  const tool = (name, body) => writeFileSync(join(root, name), `#!/bin/sh\nset -eu\n${body}\n`, { mode: 0o700 })
  tool('sawyer', 'echo sawyer 1.2.3')
  const archive = join(root, 'test.tar.gz')
  execFileSync('tar', ['-czf', archive, '-C', root, 'sawyer'])
  const sha = createHash('sha256').update(readFileSync(archive)).digest('hex')
  const script = bootstrap({ tag: 'v1.2.3', files: beta.files.map(file => ({ ...file, sha })) })
  tool('curl', `while [ "$1" != --output ]; do shift; done
printf '%s' "$3" > "$HOME/url"
cp "$HOME/../test.tar.gz" "$2"`)
  const run = (input = script) => spawnSync('bash', [], { input, encoding: 'utf8', env: { HOME: home, PATH: `${root}:/usr/bin:/bin` } })
  return { home, bin, dest: join(bin, 'sawyer'), run, tool, archive, script }
}

for (const [arch, libc, target] of [['x86_64', '2.35', 'x86_64-unknown-linux-gnu'],
  ['x86_64', '2.34', 'x86_64-unknown-linux-musl'], ['aarch64', '2.39', 'aarch64-unknown-linux-musl']]) {
  test(`pipe selects ${target} and never replaces a copy`, { skip: !linux }, t => {
    const { home, dest, run, tool } = fixture(t)
    tool('uname', `if [ "$1" = -m ]; then echo ${arch}; else echo Linux; fi`)
    tool('getconf', `echo glibc ${libc}`)
    const result = run()
    assert.equal(result.status, 0, result.stderr)
    assert.equal(readFileSync(join(home, 'url'), 'utf8'), `https://github.com/javiermuniz/sawyer/releases/download/v1.2.3/sawyer-${target}.tar.gz`)
    assert.equal(execFileSync(dest, ['--version'], { encoding: 'utf8' }), 'sawyer 1.2.3\n')
    assert.match(run().stderr, /Will not replace/)
  })
}

test('partial scripts and modified downloads cannot install', { skip: !linux }, t => {
  const { home, bin, dest, archive, script, run } = fixture(t)
  assert.notEqual(run(script.slice(0, script.lastIndexOf(')'))).status, 0)
  assert(!existsSync(join(home, 'url')))
  writeFileSync(archive, 'wrong archive')
  assert.match(run().stderr, /checksum mismatch/)
  assert(!existsSync(dest))
  assert(!existsSync(join(bin, '.sawyer-install.lock')))
})

test('refuse unsafe parents, symlinks, managed receipts and concurrent installations', { skip: !linux }, t => {
  const { home, bin, run } = fixture(t)
  chmodSync(home, 0o777)
  assert.match(run().stderr, /Untrusted directory/)
  chmodSync(home, 0o700)
  symlinkSync(home, join(home, '.local'))
  assert.match(run().stderr, /Not a safe directory/)
  rmSync(join(home, '.local'))
  mkdirSync(bin, { recursive: true, mode: 0o700 })
  for (const file of ['sawyer', '.sawyer-install.json', '.sawyer-install.lock']) {
    symlinkSync('missing', join(bin, file))
    assert.notEqual(run().status, 0)
    rmSync(join(bin, file))
  }
  assert(!existsSync(join(home, 'url')))
})
