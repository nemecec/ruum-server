// Where a page belongs, and what is left of it when the server fails (card UXWALK2, rows O2, O3, O4,
// O6 and O7), on a phone and on a desktop, against the mock API. The name ends in `.visual.e2e.ts`,
// so it runs in the `visual` project; it takes no screenshots.
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/places --project visual
import { expect, test, type Page } from '@playwright/test'

const id = (s: string) => `0190a000-0000-7000-8000-000000000${s}`
const personal = `/t/${id('001')}`
const team = `/t/${id('002')}`
const guest = `/t/${id('003')}`
const documents = id('201')
const sizes = { phone: { width: 360, height: 740 }, desktop: { width: 1280, height: 800 } }

test.beforeEach(async ({ context }) => {
  await context.addCookies([
    { name: 'ruum_mock_session', value: '1', domain: 'localhost', path: '/' },
    { name: 'ruum_csrf', value: 'visual-test', domain: 'localhost', path: '/' },
  ])
})

type Down = { __down?: string; __status?: number }

/** From the next page load, the calls whose path matches `pattern` fail, until `up()`. */
async function down(page: Page, pattern: string, status = 500) {
  await page.addInitScript(
    ([p, s]) => {
      const w = window as unknown as Down
      w.__down = p
      w.__status = s
      const wrap =
        (f: typeof fetch): typeof fetch =>
        async (input, init) => {
          const url = new URL(input instanceof Request ? input.url : String(input), location.href)
          const res = await f(input, init)
          if (!w.__down || !url.pathname.startsWith('/v1/') || !new RegExp(w.__down).test(url.pathname)) return res
          const code = w.__status === 404 ? 'not_found' : 'internal'
          return Response.json({ error: { code, message: 'Down.' } }, { status: w.__status })
        }
      // The mock API sets `window.fetch` when it starts: wrap what it sets.
      let current = wrap(window.fetch.bind(window))
      Object.defineProperty(window, 'fetch', { configurable: true, get: () => current, set: (f: typeof fetch) => (current = wrap(f)) })
    },
    [pattern, status] as const,
  )
}

const up = (page: Page) =>
  page.evaluate(() => {
    ;(window as unknown as Down).__down = ''
  })

const crumbs = (page: Page) => page.getByRole('navigation', { name: 'Breadcrumbs' })
const title = (page: Page) => page.locator('main h1')

/** The marked items of the navigation, as a person sees them (on the phone in the open menu). */
async function marked(page: Page, name: string) {
  const menu = page.getByRole('button', { name: 'Menu', exact: true })
  if (await menu.isVisible()) await menu.click()
  const current = page.getByRole('navigation', { name: 'Main' }).locator('[aria-current=page]')
  await expect(current).toHaveText([name])
  await expect(current).toBeVisible()
}

/** One error note with one "Try again", in the window; the page is not wider than the window. */
async function oneNote(page: Page) {
  await expect(page.locator('main [role=alert]')).toHaveCount(1)
  // A second failed call would show its note by now.
  await page.waitForTimeout(600)
  await expect(page.locator('main [role=alert]')).toHaveCount(1)
  const retry = page.getByRole('main').getByRole('button', { name: 'Try again' })
  await expect(retry).toHaveCount(1)
  await expect(retry).toBeInViewport()
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth)).toBe(true)
  return retry
}

for (const [size, viewport] of Object.entries(sizes)) {
  test.describe(size, () => {
    test.use({ viewport })

    test('O2: a file on its own page goes back to its folder', async ({ page }) => {
      await page.goto(`${personal}/item/${id('204')}`)
      await expect(title(page)).toHaveCount(1)
      await expect(title(page)).toHaveText((await crumbs(page).locator('[aria-current=page]').textContent())!)
      await marked(page, 'Files')
      await crumbs(page).getByRole('link', { name: 'Documents' }).click()
      await expect(page).toHaveURL(new RegExp(`/files/${documents}$`))
      await expect(title(page)).toHaveText('Documents')
    })

    test('O2: a file whose folder is closed goes back to "Shared with me"', async ({ page }) => {
      await down(page, `/nodes/${id('20a')}$`, 404)
      await page.goto(`${guest}/item/${id('20c')}`)
      await expect(title(page)).toHaveText('gears.txt')
      const back = crumbs(page).getByRole('link')
      await expect(back).toHaveText(['Shared with me'])
      await expect(page.locator('main')).not.toContainText('Engine drawings')
      await marked(page, 'Shared with me')
      await back.click()
      await expect(page).toHaveURL(new RegExp('/shared$'))
    })

    test('O3: the versions panel closes with the X, and the focus is in the row', async ({ page }) => {
      await page.goto(`${personal}/files`)
      const row = page.locator('main .ui-table tbody tr').filter({ hasText: 'notes.md' })
      await row.getByRole('button', { name: 'notes.md', exact: true }).click()
      const panel = page.locator('aside')
      const x = panel.getByRole('button', { name: 'Close details' })
      const inDetails = (await x.boundingBox())!
      await panel.locator('button[aria-haspopup=menu]').click()
      await page.getByRole('menuitem', { name: 'Versions' }).click()
      await expect(panel.getByRole('heading', { level: 2 })).toContainText('Versions')
      await expect(panel.getByRole('button', { name: 'Back to details' })).toBeVisible()
      // The same place at the right edge as in the details.
      const inVersions = (await x.boundingBox())!
      expect(Math.abs(inVersions.x - inDetails.x)).toBeLessThanOrEqual(1)
      await x.click()
      await expect(panel).toHaveCount(0)
      await page.waitForTimeout(150)
      expect(await row.evaluate((el) => el.contains(document.activeElement))).toBe(true)
    })

    for (const [name, path, place] of [
      ['a database', `${personal}/databases/${id('601')}`, 'Files'],
      ['an issue of an app', `${team}/issues/${id('f11')}`, 'Apps'],
    ]) {
      test(`O4: the navigation marks ${place} for ${name}`, async ({ page }) => {
        await page.goto(path)
        await expect(crumbs(page).getByRole('link', { name: place, exact: true })).toBeVisible()
        await marked(page, place)
      })
    }

    test('O6: an app that fails keeps its way back and its title', async ({ page }) => {
      await down(page, '/deployments$')
      await page.goto(`${team}/apps/${id('e04')}`)
      const retry = await oneNote(page)
      await expect(crumbs(page).getByRole('link', { name: 'Apps' })).toBeVisible()
      await expect(title(page)).toHaveText('Garden planner')
      await up(page)
      await retry.click()
      await expect(page.getByRole('navigation', { name: 'App pages' })).toBeVisible()
      await expect(page.locator('main [role=alert]')).toHaveCount(0)
    })

    test('O6: a database that fails keeps its folders and its title', async ({ page }) => {
      await down(page, '/v1/databases/')
      await page.goto(`${personal}/databases/${id('601')}`)
      const retry = await oneNote(page)
      await expect(crumbs(page).getByRole('link')).toHaveText(['Files', 'Documents'])
      await expect(title(page)).toHaveText('garden')
      await up(page)
      await retry.click()
      await expect(page.getByRole('navigation', { name: 'Database sections' })).toBeVisible()
    })

    test('O6: a folder that fails keeps the way back and the title', async ({ page }) => {
      await down(page, `/nodes/${documents}$`)
      await page.goto(`${personal}/files`)
      await page.getByRole('main').getByRole('link', { name: 'Documents' }).click()
      const retry = await oneNote(page)
      await expect(crumbs(page).getByRole('link')).toHaveText(['Files'])
      await expect(title(page)).toHaveText('Documents')
      await up(page)
      await retry.click()
      await expect(page.getByRole('main').getByRole('button', { name: 'Upload' })).toBeVisible()
    })

    test('O6: an issue that fails keeps the way back', async ({ page }) => {
      await down(page, '/v1/issues/')
      await page.goto(`${team}/issues/${id('f11')}`)
      const retry = await oneNote(page)
      await expect(crumbs(page).getByRole('link', { name: 'Issues' })).toBeVisible()
      await up(page)
      await retry.click()
      await expect(title(page)).toBeVisible()
    })

    test('O7: the apps page shows one note when the server fails', async ({ page }) => {
      await down(page, '/v1/(search|trash)$')
      await page.goto(`${team}/apps`)
      const retry = await oneNote(page)
      await expect(title(page)).toHaveText('Apps')
      await up(page)
      await retry.click()
      await expect(page.getByRole('link', { name: 'Garden planner' })).toBeVisible()
      await expect(page.locator('main [role=alert]')).toHaveCount(0)
    })
  })
}
