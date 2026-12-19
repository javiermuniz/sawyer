import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'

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
