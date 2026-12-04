// The reload notice (design 12.7, decision 42; card APP-1) in a real browser against the mock UI:
// when /version.json names another release than the one in the tab, the tab shows "A new version
// of Ruum is ready" with Reload; the same release shows nothing; the next page change loads the new
// release by itself. The name ends in `.visual.e2e.ts`, so it runs in the `visual` project (no
// server).
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/reload --project visual
import { expect, test, type Page } from '@playwright/test'

const personal = '/t/0190a000-0000-7000-8000-000000000001'
const notice = 'A new version of Ruum is ready.'

test.beforeEach(async ({ context }) => {
  await context.addCookies([
    { name: 'ruum_mock_session', value: '1', domain: 'localhost', path: '/' },
    { name: 'ruum_csrf', value: 'visual-test', domain: 'localhost', path: '/' },
  ])
})

/** The tab comes back into view: the notice checks the live version. */
async function checkNow(page: Page) {
  const answered = page.waitForResponse((r) => new URL(r.url()).pathname === '/version.json')
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await answered
}

async function open(page: Page) {
  await page.goto(`${personal}/files`)
  await expect(page.getByRole('heading', { level: 1 })).toBeVisible()
}

test('the same release shows no notice', async ({ page }) => {
  await open(page)
  await checkNow(page)
  // The answer was read; give the page a moment to show a notice if it (wrongly) would.
  await page.waitForTimeout(300)
  await expect(page.getByText(notice)).toHaveCount(0)
})

test('a new release shows the notice, and Reload loads it', async ({ page }) => {
  await open(page)
  await page.route('**/version.json', (route) => route.fulfill({ json: { version: 'a-newer-release' } }))
  await checkNow(page)
  const banner = page.getByRole('status').filter({ hasText: notice })
  await expect(banner).toBeVisible()
  // After the reload the tab runs the build that the edge serves: no notice.
  await page.unroute('**/version.json')
  await Promise.all([page.waitForEvent('load'), banner.getByRole('button', { name: 'Reload' }).click()])
  await expect(page.getByRole('heading', { level: 1 })).toBeVisible()
  await expect(page.getByText(notice)).toHaveCount(0)
})

test('the next page change loads the new release by itself', async ({ page }) => {
  await open(page)
  await page.route('**/version.json', (route) => route.fulfill({ json: { version: 'a-newer-release' } }))
  await checkNow(page)
  await expect(page.getByText(notice)).toBeVisible()
  // A mark that only this page load has: a full load of the next page drops it.
  await page.evaluate(() => {
    ;(window as unknown as { ruumMark?: number }).ruumMark = 1
  })
  await page.unroute('**/version.json')
  await Promise.all([page.waitForEvent('load'), page.getByRole('link', { name: 'Apps' }).first().click()])
  await expect(page).toHaveURL(/\/apps$/)
  expect(await page.evaluate(() => (window as unknown as { ruumMark?: number }).ruumMark)).toBeUndefined()
  await expect(page.getByText(notice)).toHaveCount(0)
})
