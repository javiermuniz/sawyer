// Exercise the documented command with a loopback provider and no user settings.
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { execFile } from 'node:child_process'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { promisify } from 'node:util'
import { runInNewContext } from 'node:vm'

const binary = process.argv[2] ? resolve(process.argv[2]) : 'sawyer'
const page = await readFile(new URL('../src/content/docs/docs/index.md', import.meta.url), 'utf8')
const snippet = page.match(/```js\n([\s\S]+?)\n```/)[1]
const prompt = 'Fix the empty cart. Show only the diff.'
const args = ['--no-tools', '-p', '@total.js']
assert(page.includes(`sawyer ${args.join(' ')} "${prompt}"`))
const patch =
  ' const total = items =>\n-  items.reduce((a, b) => a + b)\n+  items.reduce((a, b) => a + b, 0)'
const readme = await readFile(new URL('../../README.md', import.meta.url), 'utf8')
assert(readme.includes(snippet))
assert(readme.includes(`sawyer ${args.join(' ')} "${prompt}"`))
assert(readme.includes(patch))
let request
const server = createServer(async (req, res) => {
  let body = ''
  for await (const chunk of req) body += chunk
  request = JSON.parse(body)
  res.writeHead(200, { 'content-type': 'text/event-stream' })
  const event = {
    choices: [{ index: 0, delta: { role: 'assistant', content: patch }, finish_reason: 'stop' }],
  }
  res.end(`data: ${JSON.stringify(event)}\n\ndata: [DONE]\n\n`)
})
const cwd = await mkdtemp(join(tmpdir(), 'sawyer-demo-'))
try {
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve))
  const providerProfile = {
    api: 'openai-completions',
    baseUrl: `http://127.0.0.1:${server.address().port}/v1`,
    model: 'local-model',
    contextWindow: 32768,
    maxTokens: 4096,
  }
  await writeFile(join(cwd, 'settings.json'), JSON.stringify({ providerProfile }))
  await writeFile(join(cwd, 'total.js'), snippet)
  const run = promisify(execFile)(binary, [...args, prompt], {
    cwd,
    timeout: 10000,
    env: {
      HOME: cwd, USERPROFILE: cwd, SAWYER_CONFIG_DIR: cwd, PATH: process.env.PATH,
      SystemRoot: process.env.SystemRoot, TEMP: cwd, TMP: cwd,
    },
  })
  run.child.stdin.end()
  const { stdout } = await run
  const messages = request.messages.map((message) => message.content).join('\n')
  assert(messages.includes(snippet) && messages.includes(prompt))
  assert(!request.tools?.length)
  assert.equal(stdout.trimEnd(), patch)
  // Execute only the checked example and the local reference fix, never model output.
  const original = runInNewContext(`${snippet}\ntotal`)
  assert.throws(() => original([]), /empty array/)
  console.log('Offline demo · fixed loopback reply · no external provider')
  console.log('Before: empty cart throws TypeError')
  console.log(stdout)
  const corrected = runInNewContext(`${snippet.replace('a + b)', 'a + b, 0)')}\ntotal`)
  for (const [items, expected] of [[[], 0], [[4], 4], [[4, 6], 10]]) {
    assert.equal(corrected(items), expected)
    console.log(`Reference fix: total(${JSON.stringify(items)}) = ${expected} · passed`)
  }
} finally {
  server.close()
  await rm(cwd, { recursive: true, force: true })
}
