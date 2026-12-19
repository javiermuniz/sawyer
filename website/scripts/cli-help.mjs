import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import { beta } from './beta.mjs'

function readArgs(commit) {
  return execFileSync('git', ['show', `${commit}:crates/cli/src/args.rs`], { encoding: 'utf8' })
}

export function cliHelp(release, load = readArgs) {
  if (release === beta) {
    return readFileSync(new URL('./beta-help.txt', import.meta.url), 'utf8').replaceAll('\r\n', '\n').trimEnd()
  }
  assert.match(release.commit, /^[a-f0-9]{40}$/)
  const args = load(release.commit).replaceAll('\r\n', '\n')
  const help = args.match(/const HELP: &str = "\\\n([\s\S]+?)\n";/)?.[1]
  assert(help?.includes('USAGE:') && help.includes('--direct-provider'), 'CLI help format changed')
  return help.replaceAll('\\"', '"')
}
