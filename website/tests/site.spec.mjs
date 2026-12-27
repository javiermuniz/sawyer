import { test, expect } from '@playwright/test'
import AxeBuilder from '@axe-core/playwright'
import { readFileSync } from 'node:fs'
import { createHash } from 'node:crypto'

const mode = process.env.SITE_MODE ?? 'public'

test('keyboard route to installation without JavaScript', async ({ browser }) => {
  const page = await browser.newPage({ javaScriptEnabled: false, viewport: { width: 320, height: 720 } })
  await page.goto('/')
  await page.keyboard.press('Tab')
  await expect(page.getByText('Skip to content')).toBeFocused()
  await page.keyboard.press('Enter')
  await page.keyboard.press('Tab')
  await expect(page.locator('main .button')).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page).toHaveURL(/\/install\/$/)
  await expect(page.locator('main')).toContainText('Windows')
  await page.getByText('Run your first task').click()
  await expect(page.locator('h1')).toHaveText('Quickstart')
  await page.close()
})

test('mobile layout and accessibility', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 720 })
  const docs = [
    'providers', 'faq', 'terminal', 'integrations', 'maintenance', 'architecture', 'cli', 'settings',
    'project/roadmap',
    'project/distribution', 'project/trust', 'project/privacy', 'project/security',
    'project/contributing', 'project/conduct', 'project/governance', 'project/license',
  ]
  for (const route of [
    '/',
    '/benchmarks/',
    '/install/',
    '/download/',
    '/changelog/',
    ...(mode === 'preview' ? ['/testing/', '/docs/rehearsal/'] : []),
    '/docs/',
    ...docs.map((id) => `/docs/${id}/`),
  ]) {
    await page.goto(route)
    expect(await page.evaluate(() => document.documentElement.scrollWidth), route).toBeLessThanOrEqual(
      320,
    )
    const tablesFit = await page.locator('main table').evaluateAll(tables =>
      tables.every(table => table.scrollWidth <= table.clientWidth),
    )
    expect(tablesFit, `Table overflow: ${route}`).toBe(true)
    const report = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21aa']).analyze()
    expect(
      report.violations.map((v) => [v.id, v.nodes.map((n) => n.target)]),
      route,
    ).toEqual([])
  }
})

test('terminal showcase switches views and links to terminal docs', async ({ page }) => {
  await page.goto('/')
  await expect(page.locator('#panel-session')).toBeVisible()
  await expect(page.locator('#panel-session')).toContainText('crates/billing/src/retry.rs')
  await page.getByRole('tab', { name: 'Context' }).click()
  await expect(page.locator('#panel-context')).toBeVisible()
  await expect(page.locator('#panel-context')).toContainText('context 12%/200k used')
  await page.getByText('Explore interactive mode').click()
  await expect(page).toHaveURL(/\/docs\/terminal\/$/)
})

test('public beta excludes internal routes and stable scripts', async ({ page, request }) => {
  test.skip(mode !== 'public')
  for (const route of ['/testing/', '/docs/rehearsal/', '/manage.sh', '/install.ps1']) {
    expect((await request.get(route)).status(), route).toBe(404)
  }
  await page.goto('/')
  await expect(page.getByText(/Open-source beta/)).toBeVisible()
  await expect(page.getByRole('link', { name: /GitHub/ })).toHaveAttribute('href', 'https://github.com/javiermuniz/sawyer')
  await page.getByRole('link', { name: /Install the beta/ }).click()
  await expect(page.locator('main')).toContainText('git clone https://github.com/javiermuniz/sawyer.git')
  await expect(page.locator('main')).toContainText('AGPL-3.0-only')
  await page.getByRole('link', { name: 'Run the offline demo' }).click()
  await expect(page).toHaveURL(/\/docs\/#offline-demo$/)
  await expect(page.locator('main')).toContainText('node website/scripts/demo.mjs')
  await expect(page.locator('a[href="/testing/"], a[href="/docs/rehearsal/"]')).toHaveCount(0)
})

test('the CLI guide matches the downloadable release', async ({ page }) => {
  const { release } = JSON.parse(readFileSync('.generated/site.json', 'utf8'))
  await page.goto('/docs/cli/')
  const main = page.getByRole('main')
  await expect(main).toContainText(release.tag)
  await expect(main).toContainText('sawyer auth status')
  if (mode === 'public') await expect(main).not.toContainText(/sawyer (doctor|update|uninstall)\b/)
})

test('one-command installation, login and first prompt', async ({ page, context, request }) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write'])
  const line = 'curl -fsSL https://sawyer.build/install.sh | bash'
  const script = await request.get('/install.sh')
  expect(script.status()).toBe(200)
  expect(await script.text()).toBe(readFileSync('dist/install.sh', 'utf8'))
  for (const route of ['/', '/install/']) {
    await page.goto(route)
    const commands = page.locator('.command').first()
    await expect(commands.locator('code')).toHaveText(line)
    await commands.getByRole('button', { name: 'Copy' }).click()
    await expect(commands.getByRole('button')).toHaveText('Copied')
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(line)
  }
  const unix = page.locator('#mac-linux')
  await expect(unix).not.toContainText(/git (fetch|checkout)|gh auth|SAWYER_CONFIG_DIR/)
  for (const cmd of ['sawyer login chatgpt personal', 'sawyer login openrouter work --browser', 'sawyer --no-tools --no-context-files --no-skills -p']) {
    await expect(unix).toContainText(cmd)
  }
  await page.locator('#windows summary').click()
  const setup = await request.get('/setup.ps1')
  expect(setup.status()).toBe(200)
  expect(await setup.text()).toBe(readFileSync('dist/setup.ps1', 'utf8'))
  const hash = createHash('sha256').update(await setup.body()).digest('hex')
  const windows = page.locator('#windows .command').first()
  await expect(windows).toContainText(hash)
  await expect(windows).toContainText('Invoke-WebRequest https://sawyer.build/setup.ps1')
  await windows.getByRole('button', { name: 'Copy' }).click()
  expect(await page.evaluate(() => navigator.clipboard.readText())).toContain(hash)
  const { release } = JSON.parse(readFileSync('.generated/site.json', 'utf8'))
  if (mode === 'stable') {
    await expect(page.locator('meta[name="robots"][content*="noindex"]')).toHaveCount(0)
    for (const route of ['/manage.sh', '/install.ps1']) expect((await request.get(route)).status()).toBe(200)
    expect(await setup.text()).toContain(release.publisher)
    expect(await setup.text()).not.toContain('sawyer-beta.exe')
  }
  await page.goto('/download/')
  await expect(page.locator(`li a[href*="/releases/download/${release.tag}/sawyer-"]`)).toHaveCount(6)
  await expect(page.getByRole('link', { name: 'Corresponding Source' })).toHaveAttribute('href', /\/source.tar.gz$/)
})

test('documentation is readable in dark mode', async ({ page }) => {
  await page.emulateMedia({ colorScheme: 'dark' })
  await page.goto('/docs/project/privacy/')
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  await page.getByRole('main').getByRole('link', { name: 'security policy', exact: true }).click()
  await expect(page).toHaveURL(/\/docs\/project\/security\/$/)
  const report = await new AxeBuilder({ page }).withTags(['wcag2aa']).analyze()
  expect(report.violations.map(v => v.id)).toEqual([])
})

test('theme picker stays synchronized between home and docs', async ({ page }) => {
  await page.emulateMedia({ colorScheme: 'light' })
  await page.goto('/')
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'light')
  const homeSelect = page.locator('sawyer-theme-select select')
  await expect(homeSelect).toHaveValue('auto')

  await homeSelect.selectOption('dark')
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  const darkReport = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21aa']).analyze()
  expect(darkReport.violations.map(v => [v.id, v.nodes.map(n => n.target)])).toEqual([])

  await page.goto('/docs/')
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  const docsSelect = page.locator('starlight-theme-select select').first()
  await expect(docsSelect).toHaveValue('dark')

  await docsSelect.selectOption('light')
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'light')
  await page.goto('/')
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'light')
  await expect(homeSelect).toHaveValue('light')

  await homeSelect.selectOption('auto')
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'light')
  await page.emulateMedia({ colorScheme: 'dark' })
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
})

test('benchmark note is discoverable and accessible in dark mode', async ({ page }) => {
  await page.emulateMedia({ colorScheme: 'dark' })
  await page.goto('/')
  await page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Benchmarks' }).click()
  await expect(page).toHaveURL(/\/benchmarks\/$/)
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  await expect(page.locator('main')).toContainText('159 / 175')
  await expect(page.locator('main')).toContainText('161 / 175')
  await expect(page.locator('main')).toContainText('160 / 175')
  const report = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21aa']).analyze()
  expect(report.violations.map(v => [v.id, v.nodes.map(n => n.target)])).toEqual([])
})

test('Pagefind works under the staged content policy', async ({ page }) => {
  const csp = readFileSync('dist/_headers', 'utf8').match(/Content-Security-Policy: (.+)/)[1]
  await page.route('**/docs/**', async (route) => {
    if (!route.request().isNavigationRequest()) return route.continue()
    const response = await route.fetch()
    await route.fulfill({ response, headers: { ...response.headers(), 'content-security-policy': csp } })
  })
  await page.goto('/docs/')
  await page.getByRole('button', { name: /Search/ }).click()
  await page.getByRole('textbox', { name: 'Search' }).fill('OpenRouter')
  await page.getByRole('dialog').locator('a[href*="/docs/providers/"]').first().click()
  await expect(page).toHaveURL(/\/docs\/providers\//)
})
