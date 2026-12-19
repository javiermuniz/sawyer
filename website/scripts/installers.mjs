import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'

import { platforms } from './release.mjs'
import { beta } from './beta.mjs'

export function windowsSetup(release) {
  const preview = release === beta
  if (!preview) assert.match(release.tag, /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/)
  assert.match(release.publisher, /^[a-f0-9]{64}$/, 'Review the Windows signing certificate for this release')
  const files = release.files.filter(file => file.name === 'sawyer-x86_64-pc-windows-msvc.zip')
  assert.equal(files.length, 1)
  assert.match(files[0].sha, /^[a-f0-9]{64}$/)
  const script = readFileSync(new URL('../../installers/bootstrap.ps1', import.meta.url), 'utf8')
    .replace('@VERSION@', release.tag.slice(1))
    .replace('@ARCHIVE@', files[0].sha)
    .replace('@PUBLISHER@', release.publisher)
    .replace('@EXECUTABLE@', preview ? 'sawyer-beta.exe' : 'sawyer.exe')
  assert(!/@[A-Z]+@/.test(script))
  return script
}

export function bootstrap(release) {
  if (release !== beta) assert.match(release.tag, /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/)
  assert.equal(release.files.length, Object.keys(platforms).length)
  let script = readFileSync(new URL('../../installers/bootstrap.sh', import.meta.url), 'utf8')
  script = script.replace('@VERSION@', release.tag.slice(1))
  for (const target of Object.keys(platforms)) {
    if (target.includes('windows')) continue
    const matches = release.files.filter(file => file.name === `sawyer-${target}.tar.gz`)
    assert.equal(matches.length, 1, `Missing or duplicate ${target}`)
    assert.match(matches[0].sha, /^[a-f0-9]{64}$/)
    const marker = `@${target}@`
    assert.equal(script.split(marker).length, 2)
    script = script.replace(marker, matches[0].sha)
  }
  assert(!/@[a-zA-Z0-9_-]+@/.test(script))
  return script
}

// Keep Python readable in both wrappers. No remote imports or encoded payloads.
export function bundle(load) {
  const logic = load('install.py')
  const source = load('release.py')
  const imports = `sys.path.insert(0, str(Path(__file__).resolve().parent))
import release
from release import require`
  assert(logic.includes(imports), 'Installer imports changed')
  const code = logic.replace(imports, () => `${source}\nrelease = sys.modules[__name__]`)
  assert(!code.includes('SAWYER_PYTHON') && !code.includes("\n'@"))
  const shell = `#!/bin/sh\nset -eu\numask 077\nexec python3 -I -B - "$@" <<'SAWYER_PYTHON'\n${code}\nSAWYER_PYTHON\n`
  const wrapper = load('install.ps1')
  const invocation = "& python -I -B (Join-Path $PSScriptRoot 'install.py') @params"
  assert(wrapper.includes(invocation), 'PowerShell invocation changed')
  const windows = wrapper.replace(invocation, () => `@'\n${code}\n'@ | & python -I -B - @params`)
  return { 'install.sh': shell, 'install.ps1': windows }
}

export function fromRelease({ commit, tag }) {
  const git = (...args) => execFileSync('git', args, { encoding: 'utf8' })
  assert.equal(git('rev-parse', `refs/tags/${tag}^{commit}`).trim(), commit)
  return bundle((name) => {
    const text = git('show', `${commit}:installers/${name}`)
    assert.equal(text, readFileSync(`../installers/${name}`, 'utf8'), 'Review installer changes before deployment')
    return text
  })
}
