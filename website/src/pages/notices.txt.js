import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'

// Only include reviewed website components. Never copy a package directory into dist.
const packages = [
  'astro', '@astrojs/starlight', 'astro-expressive-code', 'expressive-code',
  '@expressive-code/core', '@expressive-code/plugin-frames', '@expressive-code/plugin-shiki',
  '@expressive-code/plugin-text-markers', 'shiki', '@shikijs/core', '@shikijs/langs', '@shikijs/themes',
  'pagefind', '@pagefind/default-ui',
]

export async function GET() {
  const { packages: lock } = JSON.parse(await readFile('package-lock.json', 'utf8'))
  const notices = new Map()
  for (const name of packages) {
    const root = `node_modules/${name}`
    const pkg = JSON.parse(await readFile(`${root}/package.json`, 'utf8'))
    assert.equal(pkg.name, name)
    assert.equal(pkg.version, lock[root].version)
    assert.equal(pkg.license, 'MIT', `Review the license of ${name}`)
    // The UI package has no separate license file. It ships with the same Pagefind release.
    if (name === '@pagefind/default-ui') assert.equal(pkg.version, lock['node_modules/pagefind'].version)
    const files = name === 'pagefind' || name === '@pagefind/default-ui'
      ? ['node_modules/pagefind/LICENSE/LICENSE', 'node_modules/pagefind/LICENSE/LICENSE-vscode-ripgrep']
      : [`${root}/LICENSE`]
    const text = (await Promise.all(files.map(async (file) => {
      const license = await readFile(file, 'utf8')
      assert.match(license, /Permission is hereby granted/)
      return license.trim()
    }))).join('\n\n')
    if (!notices.has(text)) notices.set(text, [])
    notices.get(text).push(`${name}@${pkg.version}`)
  }
  const sections = Array.from(notices, ([text, names]) => `${names.join('\n')}\n\n${text}`)
  return new Response(`Sawyer website — third-party notices\n\n${sections.join('\n\n')}\n`, {
    headers: { 'Content-Type': 'text/plain; charset=utf-8' },
  })
}
