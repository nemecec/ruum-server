// What a person needs is in view and can be reached (card UXWALK): measured in a real browser
// against the mock API, with ordinary names and with 200-character names without a space. The name
// ends in `.visual.e2e.ts`, so it runs in the `visual` project; it takes no screenshots.
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/fits --project visual
import { expect, test, type Page } from '@playwright/test'

const id = (s: string) => `0190a000-0000-7000-8000-000000000${s}`
const personal = `/t/${id('001')}`
const team = `/t/${id('002')}`
const guest = `/t/${id('003')}`
const app = `${team}/apps/${id('e04')}`

const pages: Record<string, string> = {
  files: `${personal}/files`,
  folder: `${personal}/files/${id('201')}`,
  details: `${personal}/files?node=${id('203')}`,
  versions: `${personal}/files?node=${id('203')}&panel=versions`,
  item: `${personal}/item/${id('203')}`,
  shared: `${personal}/shared`,
  'guest files': `${guest}/files`,
  trash: `${personal}/trash`,
  search: `${personal}/search?q=plan`,
  agents: `${personal}/agents`,
  agent: `${personal}/agents/${id('301')}`,
  'database access': `${personal}/databases/${id('601')}/access`,
  account: `${personal}/account`,
  members: `${team}/admin/members`,
  invitations: `${personal}/admin/invitations`,
  activity: `${team}/admin/audit`,
  apps: `${team}/apps`,
  app,
  'app versions': `${app}/versions`,
  'app settings': `${app}/settings`,
  preview: `${app}/versions/${id('613')}`,
  database: `${personal}/databases/${id('601')}`,
  branch: `${personal}/databases/${id('602')}`,
  issues: `${team}/issues`,
  issue: `${team}/issues/${id('f11')}`,
}

const sizes = { phone: { width: 360, height: 740 }, tablet: { width: 768, height: 1024 }, desktop: { width: 1280, height: 800 } }

test.beforeEach(async ({ context }) => {
  await context.addCookies([
    { name: 'ruum_mock_session', value: '1', domain: 'localhost', path: '/' },
    { name: 'ruum_csrf', value: 'visual-test', domain: 'localhost', path: '/' },
  ])
})

/** Every name and email address in the answers of the mock API becomes as long as it may be. */
async function longNames(page: Page) {
  await page.addInitScript(() => {
    const long = 'Pikknimi' + 'abcdefghij'.repeat(19) + 'zz'
    const names = new Set(['name', 'display_name', 'title', 'tenant_name', 'label', 'on_behalf_of_display_name', 'app_name'])
    const walk = (v: unknown, key: string): unknown => {
      if (Array.isArray(v)) return v.map((x) => walk(x, key))
      if (v && typeof v === 'object') return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, walk(x, k)]))
      if (typeof v !== 'string' || !v) return v
      // A lower-case word is a value of the API ("start", "guest"), not a name.
      if (names.has(key) && !(key === 'name' && /^[a-z_]+$/.test(v))) return long
      if (key === 'email') return `${'a'.repeat(64)}@${'longdomain'.repeat(6)}.example.com`
      return v
    }
    const wrap =
      (f: typeof fetch): typeof fetch =>
      async (input, init) => {
        const res = await f(input, init)
        const url = new URL(input instanceof Request ? input.url : String(input), location.href)
        if (!url.pathname.startsWith('/v1/') || !res.headers.get('content-type')?.includes('json')) return res
        return new Response(JSON.stringify(walk(await res.json(), '')), { status: res.status, headers: res.headers })
      }
    // The mock API sets `window.fetch` when it starts: wrap what it sets.
    let current = wrap(window.fetch.bind(window))
    Object.defineProperty(window, 'fetch', { configurable: true, get: () => current, set: (f: typeof fetch) => (current = wrap(f)) })
  })
}

async function show(page: Page, path: string) {
  await page.goto(path)
  // The item page has only the h2 of its details panel.
  await expect(page.locator('main :is(h1, h2)').first()).toBeVisible()
  await page.waitForLoadState('networkidle')
  await expect(page.locator('.ui-skeleton, .ui-loading')).toHaveCount(0)
}

/** What does not fit: a page wider than the window, or a button or link beside it or cut by its table. */
function misfits(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = []
    const width = document.documentElement.clientWidth
    if (document.documentElement.scrollWidth > width + 1) out.push(`the page is ${document.documentElement.scrollWidth} px wide`)
    for (const el of Array.from(document.querySelectorAll<HTMLElement>('#root :is(button, a[href], input, select, textarea)'))) {
      const box = el.getBoundingClientRect()
      const style = getComputedStyle(el)
      if (box.width < 2 || style.visibility === 'hidden' || el.classList.contains('ui-skip')) continue
      // The tabs scroll sideways; the current one is in view (a test of its own).
      if (el.closest('.ui-tabs')) continue
      const table = el.closest('.ui-table-wrap')
      const right = table ? table.getBoundingClientRect().right : width
      if (box.right > right + 1 || box.left < -1) out.push((el.getAttribute('aria-label') ?? el.textContent ?? el.tagName).slice(0, 60))
    }
    return out
  })
}

async function fitsAtEachSize(page: Page, path: string) {
  await show(page, path)
  for (const [size, viewport] of Object.entries(sizes)) {
    await page.setViewportSize(viewport)
    // The tables look at their place and then draw again.
    await expect.poll(() => misfits(page), { message: size, timeout: 3000 }).toEqual([])
  }
}

for (const [name, path] of Object.entries(pages)) {
  test(`${name}: nothing is beside the window`, async ({ page }) => {
    await fitsAtEachSize(page, path)
  })
  test(`${name}: long names push nothing out of the window`, async ({ page }) => {
    await longNames(page)
    await fitsAtEachSize(page, path)
  })
}

/** Opens the menu of `button` and checks that each item is in the window and not covered. */
async function menuInView(page: Page, button: ReturnType<Page['locator']>) {
  await button.scrollIntoViewIfNeeded()
  await button.click()
  const items = page.getByRole('menu').locator('[role^=menuitem]')
  await expect(items.first()).toBeVisible()
  const bad = await items.evaluateAll((all) =>
    all.flatMap((el) => {
      const b = el.getBoundingClientRect()
      const inside = b.left >= 0 && b.top >= 0 && b.right <= window.innerWidth && b.bottom <= window.innerHeight
      const seen = el.contains(document.elementFromPoint(b.left + b.width / 2, b.top + b.height / 2))
      return inside && seen ? [] : [el.textContent ?? '']
    }),
  )
  expect(bad).toEqual([])
  await page.keyboard.press('Escape')
  await expect(page.getByRole('menu')).toHaveCount(0)
  await expect(button).toBeFocused()
}

test.describe('menus in a low window', () => {
  const low = [
    { width: sizes.phone.width, height: 560 },
    { width: sizes.desktop.width, height: 560 },
  ]
  for (const [name, path] of Object.entries(pages)) {
    test(`${name}: every item of the first and the last menu is in the window`, async ({ page }) => {
      for (const viewport of low) {
        await page.setViewportSize(viewport)
        await show(page, path)
        // Not under the details sheet of the phone (`inert`).
        const buttons = page.locator('main button[aria-haspopup="menu"]:visible:not([inert] *)')
        if ((await buttons.count()) === 0) continue
        await menuInView(page, buttons.first())
        await menuInView(page, buttons.last())
      }
    })
  }

  test('share dialog: the role menu of the last person is in the window', async ({ page }) => {
    for (const viewport of low) {
      await page.setViewportSize(viewport)
      await show(page, pages.details)
      await page.getByRole('button', { name: 'Share', exact: true }).click()
      const buttons = page.locator('dialog[open] button[aria-haspopup="menu"]:visible')
      await expect(buttons.first()).toBeVisible()
      await menuInView(page, buttons.last())
    }
  })
})

test.describe('phone', () => {
  test.use({ viewport: sizes.phone })

  test('the current tab is in view on load', async ({ page }) => {
    for (const path of [`${app}/settings`, `${team}/admin/audit`]) {
      await show(page, path)
      const tab = page.locator('.ui-tabs [aria-current=page]')
      // Sideways only: the strip covers the last pixel of the tab's height with its own line.
      const hidden = () =>
        tab.evaluate((el) => {
          const box = el.getBoundingClientRect()
          const strip = el.closest('ul')!.getBoundingClientRect()
          return Math.max(strip.left - box.left, box.right - strip.right, box.right - window.innerWidth, 0)
        })
      await expect.poll(hidden).toBeLessThanOrEqual(1)
    }
  })

  test('the action bar stands under the title and aligns to the start', async ({ page }) => {
    await show(page, pages.app)
    const title = (await page.locator('h1').boundingBox())!
    const action = (await page.locator('.ui-toolbar:has(h1) .ui-actions > *').first().boundingBox())!
    expect(Math.abs(action.x - title.x)).toBeLessThanOrEqual(1)
  })
})

test('a sentence in a note stays one paragraph', async ({ page }) => {
  await show(page, pages.branch)
  const note = page.locator('.ui-note-body').filter({ hasText: 'Branch of' })
  // The name of the person stands on the line of the words before it, not under them.
  const lines = await note.evaluate((el) => {
    const text = document.createRange()
    text.selectNodeContents(el.firstChild!)
    const first = Array.from(text.getClientRects()).at(-1)!
    const who = el.querySelector('*')!.getClientRects()[0]
    return Math.abs(first.bottom - who.bottom)
  })
  expect(lines).toBeLessThan(8)
})

test('the focus ring of a tab is not cut by the strip', async ({ page }) => {
  await show(page, `${team}/admin/members`)
  const tab = page.locator('.ui-tabs a').first()
  await tab.focus()
  await page.keyboard.press('Shift+Tab')
  await page.keyboard.press('Tab')
  await expect(tab).toBeFocused()
  const cut = await tab.evaluate((el) => {
    const style = getComputedStyle(el)
    const ring = parseFloat(style.outlineWidth) + parseFloat(style.outlineOffset)
    const box = el.getBoundingClientRect()
    const strip = el.closest('ul')!.getBoundingClientRect()
    return { width: parseFloat(style.outlineWidth), top: strip.top - (box.top - ring), left: strip.left - (box.left - ring) }
  })
  expect(cut.width).toBeGreaterThanOrEqual(2)
  expect(cut.top).toBeLessThanOrEqual(0.5)
  expect(cut.left).toBeLessThanOrEqual(0.5)
})

test('long names keep every button of a dialog in the window', async ({ page }) => {
  await page.setViewportSize(sizes.phone)
  await longNames(page)
  await show(page, pages.folder)
  await page.locator('main .ui-table button[aria-haspopup="menu"]').first().click()
  await page.getByRole('menuitem', { name: 'Move', exact: true }).click()
  const buttons = page.locator('dialog[open] button:visible')
  await expect(page.locator('dialog[open]').getByRole('button', { name: /^Move to/ })).toBeVisible()
  const bad = await buttons.evaluateAll((all) =>
    all.flatMap((el) => {
      const b = el.getBoundingClientRect()
      return b.left < 0 || b.right > window.innerWidth ? [el.textContent ?? ''] : []
    }),
  )
  expect(bad).toEqual([])
})
