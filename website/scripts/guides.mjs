import assert from 'node:assert/strict'
import { mkdir, readFile, readdir, writeFile } from 'node:fs/promises'
import { posix } from 'node:path'

// Only these documents belong on the site. Never copy a directory of private notes.
const guides = new Map([
  ['docs/installation.md', 'distribution'],
  ['docs/privacy.md', 'privacy'],
  ['docs/tool-trust.md', 'trust'],
  ['SECURITY.md', 'security'],
  ['ROADMAP.md', 'roadmap'],
  ['CONTRIBUTING.md', 'contributing'],
  ['CODE_OF_CONDUCT.md', 'conduct'],
  ['GOVERNANCE.md', 'governance'],
  ['LICENSE', 'license'],
])
const links = new Map([
  ...Array.from(guides, ([file, slug]) => [file, `/docs/project/${slug}/`]),
  ['README.md#build-the-development-preview', '/install/'],
  ['CHANGELOG.md', '/changelog/'],
  ['docs/ACP.md', '/docs/integrations/#acp-editors'],
  ['specs/agent-runtime/README.md', '/docs/architecture/#formal-specifications'],
])

export async function generateGuides(release) {
  const dir = 'src/content/docs/docs/project'
  await mkdir(dir, { recursive: true })
  const names = new Set(Array.from(guides.values(), (slug) => `${slug}.md`))
  for (const name of await readdir(dir)) assert(names.has(name), `Unexpected guide: ${name}`)
  for (const [file, slug] of guides) {
    const source = (await readFile(`../${file}`, 'utf8')).replaceAll('\r\n', '\n').trim()
    if (file === 'LICENSE') {
      const notice = 'Copyright (c) 2026 Sawyer Contributors. Sawyer uses GNU AGPL version 3 only (`AGPL-3.0-only`).'
      const text = source.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;')
      await writeFile(`${dir}/${slug}.md`, `---\ntitle: Sawyer license\n---\n\n${notice}\n\n<pre style="white-space:pre-wrap;overflow-wrap:anywhere">${text}</pre>\n`)
      continue
    }
    const title = source.match(/^# (.+)\n/)?.[1]
    assert(title, `Missing title: ${file}`)
    const content = source.slice(title.length + 2).trimStart()
    let body = content.replace(/\[([^\]]+)\]\(([^)]+)\)/g, (match, label, target) => {
      if (target.startsWith('https://')) return match
      const route = links.get(posix.join(posix.dirname(file), target))
      assert(route, `Map the documentation link in ${file}: ${target}`)
      return `[${label}](${route})`
    })
    if (slug === 'distribution') {
      assert(body.includes('## Before installation'))
      body = body.slice(body.indexOf('## Before installation'))
      const notice = release.installer
        ? 'Use the [one-command installer](/install/) for the beta. The managed installer commands below reject prereleases.'
        : `Use [downloads](/download/) for ${release.tag}. Replace the example tag with the selected version.`
      body = notice + '\n\n' + body
    }
    await writeFile(`${dir}/${slug}.md`, `---\ntitle: ${JSON.stringify(title)}\n---\n\n${body}\n`)
  }
}
