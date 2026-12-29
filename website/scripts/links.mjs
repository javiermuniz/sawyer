import assert from 'node:assert/strict'
import { existsSync, readFileSync, readdirSync } from 'node:fs'
import { load } from 'cheerio'
import { beta } from './beta.mjs'
import { bootstrap, windowsSetup } from './installers.mjs'
import { source } from './release.mjs'

const pages = new Map()
for (const file of readdirSync('dist', { recursive: true })) {
  if (file.endsWith('.html'))
    pages.set('/' + file.replace(/index\.html$/, ''), load(readFileSync(`dist/${file}`)))
}
const license = pages.get('/docs/project/license/')
assert.match(license('main').text(), /AGPL-3\.0-only/)
assert.equal(license('main pre').text().trim(), readFileSync('../LICENSE', 'utf8').replaceAll('\r\n', '\n').trim())
const origin = 'https://sawyer.build'
const mode = process.env.SITE_MODE ?? 'public'
const preview = mode !== 'stable'
const sourceLinks = new Set([source, `${source}/blob/main/CHANGELOG.md`, `${source}/security/advisories/new`])
if (mode === 'public') {
  for (const url of [beta.notes, beta.review, beta.sums, beta.manifest, beta.code, beta.notices, beta.sbom,
    `${source}/tree/${beta.commit}`, `${source}/releases`, ...beta.files.map(file => file.url)]) {
    sourceLinks.add(url)
  }
  const downloads = pages.get('/download/')
  for (const file of beta.files) {
    assert(downloads(`a[href="${file.url}"]`).closest('li').text().includes(file.sha))
  }
  for (const url of [beta.code, beta.notices, beta.sbom]) assert.equal(downloads(`a[href="${url}"]`).length, 1)
}
if (preview) {
  assert(pages.get('/install/')('main').text().includes(`git clone ${source}.git\ncd sawyer`))
  assert.equal(pages.get('/docs/project/security/')(`a[href="${source}/security/advisories/new"]`).length, 1)
}
for (const path of ['/testing/', '/docs/rehearsal/']) assert.equal(pages.has(path), mode === 'preview')
if (mode === 'public') {
  for (const file of readdirSync('dist', { recursive: true, withFileTypes: true })) {
    if (file.isDirectory()) continue
    assert(file.isFile(), `Unexpected entry: ${file.name}`)
    const publicFile = ['notices.txt', 'install.sh', 'setup.ps1', 'sawyer.png'].includes(file.name) && file.parentPath === 'dist'
    assert(publicFile || /^(?:_headers|[\w.-]+\.(?:html|css|js|svg|xml|json|wasm|pagefind|pf_[a-z]+))$/.test(file.name), `Unexpected public asset: ${file.name}`)
    const body = readFileSync(`${file.parentPath}/${file.name}`, 'utf8')
    assert(!/\/testing\/|\/docs\/rehearsal\/|Preview checklist|sawyer:preview:/i.test(body), `Internal content in ${file.name}`)
  }
}
const card = readFileSync('dist/sawyer.png')
assert.equal(card.subarray(0, 8).toString('hex'), '89504e470d0a1a0a')
assert.equal(card.readUInt32BE(16), 1200)
assert.equal(card.readUInt32BE(20), 630)
for (const route of ['/', '/benchmarks/', '/download/', '/install/', '/changelog/']) {
  const page = pages.get(route)
  assert.equal(page('meta[property="og:image"]').attr('content'), origin + '/sawyer.png')
  assert.equal(page('meta[property="og:url"]').attr('content'), origin + route)
  assert.equal(page('meta[name="twitter:image"]').attr('content'), origin + '/sawyer.png')
  assert.equal(page('meta[name="robots"]').attr('content'), preview ? 'noindex,nofollow' : undefined)
}
for (const [path, $] of pages) {
  if (path === '/404.html') continue
  assert.equal($('meta[property="og:image"]').attr('content'), origin + '/sawyer.png', path)
  assert.equal($('meta[property="og:image:width"]').attr('content'), '1200', path)
  assert.equal($('meta[property="og:image:height"]').attr('content'), '630', path)
  const alt = $('meta[property="og:image:alt"]').attr('content') ?? ''
  assert(alt.length > 0 && !/empty cart/i.test(alt), `${path}: stale og:image:alt`)
  assert.equal($('meta[name="twitter:card"]').attr('content'), 'summary_large_image', path)
  assert.equal($('meta[name="twitter:image"]').attr('content'), origin + '/sawyer.png', path)
  assert(($('meta[property="og:description"]').attr('content') ?? '').length > 0, `${path}: missing og:description`)
}
const { release } = JSON.parse(readFileSync('.generated/site.json'))
assert.equal(readFileSync('dist/install.sh', 'utf8'), bootstrap(preview ? beta : release))
assert.equal(readFileSync('dist/setup.ps1', 'utf8'), windowsSetup(preview ? beta : release))
for (const script of ['manage.sh', 'install.ps1']) assert.equal(existsSync(`dist/${script}`), !preview)
for (const [path, $] of pages) {
  if (path !== '/404.html') assert.equal($('link[rel="canonical"]').attr('href'), origin + path)
  for (const node of $('[href],[src]')) {
    if (path === '/404.html' && node.attribs.rel === 'canonical') continue
    const href = node.attribs.href ?? node.attribs.src
    const url = new URL(href, origin + path)
    assert.equal(url.protocol, 'https:', href)
    if (preview && url.hostname === 'github.com' && /^\/javiermuniz\/sawyer(?:\/|$)/i.test(url.pathname)) {
      assert(sourceLinks.has(url.href), `${path}: unavailable ${href}`)
    }
    if (url.origin !== origin) continue
    if (preview) assert(!/^\/(?:install\.ps1|manage\.sh)$/i.test(url.pathname), `${path}: forbidden ${href}`)
    const target = pages.get(url.pathname)
    assert(target || existsSync('dist' + url.pathname), `${path}: missing ${href}`)
    if (url.hash) {
      const id = decodeURIComponent(url.hash.slice(1))
      assert(
        target?.('[id]')
          .toArray()
          .some((el) => el.attribs.id === id),
        `${path}: missing ${href}`,
      )
    }
  }
}
// Cloudflare can add an analytics script to HTML without this directive.
const globalHeaders = readFileSync('dist/_headers', 'utf8').split(/\r?\n\//)[0]
assert.match(globalHeaders, /^\/\*\r?\n/)
assert.match(globalHeaders, /^\s*Cache-Control: .*\bno-transform\b/im)
assert(existsSync('dist/pagefind/pagefind.js'))
assert.equal(pages.get('/')('footer a[href="/notices.txt"]').length, 1)
const notices = readFileSync('dist/notices.txt', 'utf8')
for (const name of ['astro', '@astrojs/starlight', 'expressive-code', 'shiki', 'pagefind', '@pagefind/default-ui']) {
  assert(notices.includes(`\n${name}@`), `Missing notice: ${name}`)
}
assert(notices.includes('Copyright (c) Microsoft Corporation'))
console.log(`Checked canonical URLs, local links, assets and fragments on ${pages.size} pages.`)
