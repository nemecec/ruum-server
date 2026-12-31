// The menu of a table row (`Menu` in a `Table`, docs/ux/design-system.md 4.4) in a real browser
// against the mock API: every item can be seen and clicked, also in the last row and in a low
// window. A table scrolls sideways, so it cuts what stands in it and leaves it. The name ends in
// `.visual.e2e.ts`, so it runs in the `visual` project; it takes no screenshots.
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/row-menu --project visual
import { expect, test, type Page } from '@playwright/test'

const personal = '/t/0190a000-0000-7000-8000-000000000001'

test.beforeEach(async ({ context }) => {
  await context.addCookies([
    { name: 'ruum_mock_session', value: '1', domain: 'localhost', path: '/' },
    { name: 'ruum_csrf', value: 'visual-test', domain: 'localhost', path: '/' },
  ])
})

/** Opens the menu of the last row and checks that the point in the middle of each item is the item. */
async function openLastRowMenu(page: Page) {
  await page.goto(`${personal}/files`)
  await expect(page.getByRole('link', { name: 'Documents' })).toBeVisible()
  const button = page.getByRole('row').last().locator('button[aria-haspopup="menu"]').last()
  await button.scrollIntoViewIfNeeded()
  await button.click()
  const items = page.getByRole('menu').getByRole('menuitem')
  await expect(items.first()).toBeVisible()
  expect(await items.count()).toBeGreaterThan(1)
  for (const item of await items.all()) {
    const seen = await item.evaluate((el) => {
      const b = el.getBoundingClientRect()
      return el.contains(document.elementFromPoint(b.left + b.width / 2, b.top + b.height / 2))
    })
    expect(seen, (await item.textContent()) ?? '').toBe(true)
  }
  return { button: (await button.boundingBox())!, menu: (await page.getByRole('menu').boundingBox())! }
}

test('the menu of the last row is not cut by the table', async ({ page }) => {
  const { button, menu } = await openLastRowMenu(page)
  expect(menu.y).toBeGreaterThanOrEqual(button.y + button.height)
  await page.keyboard.press('Escape')
  await expect(page.getByRole('menu')).toHaveCount(0)
})

test('without room below, the menu of the last row stands above its button', async ({ page }) => {
  await page.goto(`${personal}/files`)
  await expect(page.getByRole('link', { name: 'Documents' })).toBeVisible()
  const last = (await page.getByRole('row').last().boundingBox())!
  await page.setViewportSize({ width: 1280, height: Math.ceil(last.y + last.height + 20) })
  const { button, menu } = await openLastRowMenu(page)
  expect(menu.y + menu.height).toBeLessThanOrEqual(button.y)
  expect(menu.y).toBeGreaterThanOrEqual(0)
})
