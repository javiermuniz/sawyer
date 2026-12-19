import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { test } from 'node:test'
import { beta } from './beta.mjs'
import { cliHelp } from './cli-help.mjs'

test('beta reference is the published --help, not a prompt for a newer command', () => {
  const help = cliHelp(beta, () => assert.fail('the beta should work in a shallow checkout'))
  const digest = createHash('sha256').update(`${help}\n`).digest('hex')
  assert.equal(digest, 'd75b02d2b4a9b33b878a6d69806c2981ab1ff0b3deee2188aa597a47ad07df89')
  assert.doesNotMatch(help, /sawyer (doctor|update|uninstall)\b/)
})

test('stable reference comes from the release commit even on a newer checkout', () => {
  const release = { commit: 'a'.repeat(40) }
  const text = cliHelp(release, commit => {
    assert.equal(commit, release.commit)
    return ['const HELP: &str = "\\', 'USAGE:', '    sawyer --direct-provider \\"example\\"', '";'].join('\r\n')
  })
  assert.equal(text, 'USAGE:\n    sawyer --direct-provider "example"')
  assert.throws(() => cliHelp(release, () => ''))
  assert.throws(() => cliHelp({ commit: 'main' }))
})
