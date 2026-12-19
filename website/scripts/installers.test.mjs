import { test } from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { bundle } from './installers.mjs'

const load = (name) => readFileSync(`../installers/${name}`, 'utf8')

test('website wrappers need no adjacent Python modules', () => {
  const scripts = bundle(load)
  const help = execFileSync('sh', ['-s', '--', '--help'], { input: scripts['install.sh'], encoding: 'utf8' })
  assert.match(help, /install,update,rollback,remove/)
  const windows = scripts['install.ps1']
  assert(!windows.includes('PSScriptRoot'))
  const source = windows.split("@'\n")[1].split("\n'@")[0]
  const result = execFileSync('python3', ['-I', '-B', '-', '--help'], { input: source, encoding: 'utf8' })
  assert.equal(result, help)
  assert.throws(() => bundle((name) => name === 'install.py' ? '' : load(name)))
})
