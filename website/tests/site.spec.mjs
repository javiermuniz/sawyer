import { test, expect } from '@playwright/test'
import AxeBuilder from '@axe-core/playwright'
import { readFileSync } from 'node:fs'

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
    'providers', 'terminal', 'integrations', 'maintenance', 'architecture', 'cli', 'settings',
    'project/distribution', 'project/trust', 'project/privacy', 'project/security',
    'project/contributing', 'project/conduct', 'project/governance', 'project/license',
  ]
  for (const route of [
    '/',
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

test('desktop transcript and quickstart agree', async ({ page }) => {
  await page.goto('/')
  const transcript = await page.locator('pre').innerText()
  const command = transcript.split('$ ')[2].split('\n')[0]
  expect(command).toContain('sawyer --no-tools -p @total.js')
  await page.getByText('Try this task').click()
  await expect(page.locator('main')).toContainText(command)
})

test('public preview excludes internal routes and download assets', async ({ page, request }) => {
  test.skip(mode !== 'public')
  for (const route of ['/testing/', '/docs/rehearsal/', '/install.sh', '/install.ps1']) {
    expect((await request.get(route)).status(), route).toBe(404)
  }
  await page.goto('/')
  await expect(page.getByText(/Open-source preview/)).toBeVisible()
  await expect(page.getByRole('link', { name: /GitHub/ })).toHaveAttribute('href', 'https://github.com/javiermuniz/sawyer')
  await page.getByRole('link', { name: 'Build from source' }).click()
  await expect(page.locator('main')).toContainText('git clone https://github.com/javiermuniz/sawyer.git')
  await expect(page.locator('main')).toContainText('AGPL-3.0-only')
  await page.getByRole('link', { name: 'Run the offline demo' }).click()
  await expect(page).toHaveURL(/\/docs\/#offline-demo$/)
  await expect(page.locator('main')).toContainText('node website/scripts/demo.mjs')
  await expect(page.locator('a[href="/testing/"], a[href="/docs/rehearsal/"]')).toHaveCount(0)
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
