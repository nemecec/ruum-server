// The Ruum admin console tells spaces apart (card ADMIN-2, backlog P-151) in a real browser
// against the mock API: two personal spaces named "Ada Lovelace" differ by the owner's email, the
// app address and the space ID, whose copy button copies the whole ID. At desktop and phone width,
// light and dark, with axe. The name ends in `.visual.e2e.ts`, so it runs in the `visual` project
// (the mock UI, no server). It compares no snapshots; with RUUM_E2E_SHOTS=<folder> it saves
// screenshots there (the card's screenshots for the reviewer).
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/platform --project visual
import path from 'node:path'
import AxeBuilder from '@axe-core/playwright'
import { expect, test, type Page } from '@playwright/test'

const personal = '/t/0190a000-0000-7000-8000-000000000001'
// The second "Ada Lovelace" of the mock console (src/mocks/platform.ts).
const otherAda = '0190a000-0000-7000-8000-00000000a9e2'

const variants = [
  { name: 'desktop-light', viewport: { width: 1280, height: 800 }, colorScheme: 'light' as const },
  { name: 'desktop-dark', viewport: { width: 1280, height: 800 }, colorScheme: 'dark' as const },
  { name: 'phone-light', viewport: { width: 390, height: 844 }, colorScheme: 'light' as const },
]

test.beforeEach(async ({ context }) => {
  // The mock sign-in (mock-auth.ts) sets the session cookie of the mock API.
  await context.addCookies([
    { name: 'ruum_mock_session', value: '1', domain: 'localhost', path: '/' },
    { name: 'ruum_csrf', value: 'visual-test', domain: 'localhost', path: '/' },
  ])
})

async function axe(page: Page, screen: string) {
  const result = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze()
  const bad = result.violations
    .filter((v) => v.impact === 'serious' || v.impact === 'critical')
    .map((v) => `${v.id} (${v.impact}): ${v.help} - ${v.nodes.map((n) => n.target.join(' ')).slice(0, 3).join(', ')}`)
  expect(bad, `axe on ${screen}`).toEqual([])
}

async function shot(page: Page, name: string) {
  const dir = process.env.RUUM_E2E_SHOTS
  if (dir) await page.screenshot({ path: path.join(dir, `platform-${name}.png`), fullPage: true })
}

for (const v of variants) {
  test(`two spaces named alike differ in the console (${v.name})`, async ({ page }) => {
    await page.setViewportSize(v.viewport)
    await page.emulateMedia({ colorScheme: v.colorScheme })
    await page.goto(`${personal}/platform?mockPlatformAdmin=1`)
    const table = page.getByRole('table', { name: 'All spaces' })
    await expect(table).toBeVisible()
    const adas = table.getByRole('rowheader', { name: /^Ada Lovelace/ })
    await expect(adas).toHaveCount(2)
    await expect(adas.nth(0)).toContainText('ada@example.com')
    await expect(adas.nth(1)).toContainText('ada.lovelace@example.org')
    // The page fits the phone: no sideways scroll of the page itself.
    const scrolls = await page.evaluate(() => document.documentElement.scrollWidth > document.documentElement.clientWidth + 1)
    expect(scrolls).toBe(false)
    await axe(page, `platform ${v.name}`)
    await shot(page, v.name)
  })
}

test('the copy button copies the whole space ID', async ({ page, context }) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write'])
  await page.goto(`${personal}/platform?mockPlatformAdmin=1`)
  const table = page.getByRole('table', { name: 'All spaces' })
  const row = table.getByRole('row').filter({ hasText: 'ada.lovelace@example.org' })
  await expect(row.getByText('…0000a9e2', { exact: true })).toBeVisible()
  await row.getByRole('button', { name: 'Copy the ID of Ada Lovelace' }).click()
  await expect(page.getByRole('status').filter({ hasText: `Copied: ${otherAda}` }).first()).toBeVisible()
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(otherAda)
})

test.describe('Estonian', () => {
  // The language follows the browser while the person has chosen none (the mock's default).
  test.use({ locale: 'et-EE' })

  test('the console names the kind apart from the plain name', async ({ page }) => {
    await page.goto(`${personal}/platform?mockPlatformAdmin=1`)
    const table = page.getByRole('table', { name: 'Kõik ruumid' })
    await expect(table).toBeVisible()
    const jaan = table.getByRole('row').filter({ hasText: 'Jaan Kask (e-post kinnitamata)' })
    await expect(jaan.getByText('Isiklik ruum · Jaan Kask (e-post kinnitamata)')).toBeVisible()
    await axe(page, 'platform et')
    await shot(page, 'desktop-et')
  })
})
