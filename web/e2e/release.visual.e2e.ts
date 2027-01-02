// The banner after the automatic rollback looked at a publish (card U-W3C), in a real browser
// against the mock UI: Ruum went back, suggests it, or could not do it. In English and Estonian, on a
// phone of 360 px and on a desktop, with the keyboard alone. `?mockRelease=` sets the state
// (src/mocks/release.ts). The name ends in `.visual.e2e.ts`, so it runs in the `visual` project (no
// server); it takes no screenshots.
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/release --project visual
import AxeBuilder from '@axe-core/playwright'
import { expect, test, type Page } from '@playwright/test'

const app = '/t/0190a000-0000-7000-8000-000000000002/apps/0190a000-0000-7000-8000-000000000e04'

test.beforeEach(async ({ context }) => {
  await context.addCookies([
    { name: 'ruum_mock_session', value: '1', domain: 'localhost', path: '/' },
    { name: 'ruum_csrf', value: 'visual-test', domain: 'localhost', path: '/' },
  ])
})

/** Nothing is beside the window, and axe finds no serious fault, on a phone and on a desktop. */
async function fits(page: Page) {
  for (const viewport of [{ width: 360, height: 740 }, { width: 1280, height: 800 }]) {
    await page.setViewportSize(viewport)
    await expect.poll(() => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)).toBeLessThanOrEqual(1)
    const outside = await page.locator('main :is(button, a[href], input):visible').evaluateAll((all) =>
      all.flatMap((el) => {
        const b = el.getBoundingClientRect()
        return !el.closest('.ui-tabs') && (b.left < -1 || b.right > window.innerWidth + 1) ? [el.textContent ?? ''] : []
      }),
    )
    expect(outside).toEqual([])
    const axe = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze()
    expect(axe.violations.filter((v) => v.impact === 'serious' || v.impact === 'critical').map((v) => `${v.id}: ${v.help}`)).toEqual([])
  }
}

const states = [
  { state: 'rolled_back', en: /^Ruum went back to version 2/, et: /^Ruum läks ise tagasi versioonile 2/, button: 'Publish version 4 again' },
  { state: 'suggested', en: 'Version 4 has problems.', et: 'Versiooniga 4 on probleeme.', button: 'Go back to version 2' },
  { state: 'migration_blocked', en: 'Version 4 has problems.', et: 'Versiooniga 4 on probleeme.', button: 'Go back to version 2' },
  { state: 'rollback_blocked', en: 'Version 4 has problems.', et: 'Versiooniga 4 on probleeme.', button: null },
]

for (const s of states) {
  test(`${s.state}: the Overview says it, and everything fits`, async ({ page }) => {
    await page.goto(`${app}?mockRelease=${s.state}`)
    const banner = page.getByRole('region', { name: s.en })
    await expect(banner).toBeVisible()
    await expect(banner.getByRole('link', { name: 'See the issue' })).toBeVisible()
    if (s.button) await expect(banner.getByRole('button')).toHaveText(s.button)
    else await expect(banner.getByRole('button')).toHaveCount(0)
    await fits(page)
  })
}

test.describe('Estonian', () => {
  test.use({ locale: 'et-EE' })
  for (const s of states) {
    test(`${s.state}: the banner is in Estonian and fits`, async ({ page }) => {
      await page.goto(`${app}?mockRelease=${s.state}`)
      const banner = page.getByRole('region', { name: s.et })
      await expect(banner).toBeVisible()
      await expect(banner.getByRole('link', { name: 'Vaata teemat' })).toBeVisible()
      await fits(page)
    })
  }
})

test('a person goes back with the keyboard alone, across a change of the tables', async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 740 })
  await page.goto(`${app}?mockRelease=migration_blocked`)
  const back = page.getByRole('button', { name: 'Go back to version 2' })
  await expect(back).toBeVisible()
  // The button can be reached with Tab, and it shows the focus.
  for (let i = 0; i < 40 && !(await back.evaluate((el) => el === document.activeElement)); i++) await page.keyboard.press('Tab')
  await expect(back).toBeFocused()
  expect(await back.evaluate((el) => parseFloat(getComputedStyle(el).outlineWidth))).toBeGreaterThanOrEqual(2)

  await page.keyboard.press('Enter')
  const dialog = page.getByRole('dialog', { name: 'Go back to Version 2?' })
  await expect(dialog.getByText(/^Tables changed since that version\./)).toBeVisible()
  // Escape changes nothing and gives the focus back.
  await page.keyboard.press('Escape')
  await expect(dialog).toHaveCount(0)
  await expect(back).toBeFocused()

  await page.keyboard.press('Enter')
  const confirm = dialog.getByRole('button', { name: 'Go back anyway' })
  await expect(confirm).toBeEnabled()
  for (let i = 0; i < 10 && !(await confirm.evaluate((el) => el === document.activeElement)); i++) await page.keyboard.press('Tab')
  await page.keyboard.press('Enter')
  await expect(page.getByText('Version 2 is live again.')).toBeVisible()
  await expect(page.getByText('Version 4 has problems.')).toHaveCount(0)
  // The button with the focus is gone: the focus stays in the page (src/ui/shell/keepFocus.ts).
  await expect.poll(() => page.evaluate(() => document.activeElement !== document.body && Boolean(document.activeElement?.closest('main')))).toBe(true)
})
