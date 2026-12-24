// Browser script privacy and widget checks in real Chromium (card G-2).
//
// Runs the checked-in built browser script (crates/ruum-gateway/browser/dist/script.js) on a
// local fixture app server so Chromium executes real error handlers, console.error,
// unhandledrejection, fetch, form inputs, clicks, the report widget button, and
// navigator.sendBeacon to /.ruum/v1/telemetry.
import fs from 'node:fs'
import http from 'node:http'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import AxeBuilder from '@axe-core/playwright'
import { expect, test, type Page } from '@playwright/test'

interface CapturedBeacon {
  contentType: string
  raw: string
  bodyBytes: number
  page?: string
  traces?: string[]
  agreed?: boolean
  events: Array<{
    kind: string
    at: string
    route?: string
    message?: string
    stack?: string
    fields?: Record<string, unknown>
    web_vital?: { name: string; value: number }
    trace_id?: string
  }>
}

interface FixtureOptions {
  mode: 'privacy' | 'full'
  widget: boolean
  widgetPosition?: string
  /** The full mode asks the visitor first, as in a live app. */
  ask?: boolean
  /** The `lang` of the page. */
  lang?: string
  /** More of the page's head. */
  head?: string
}

const TRACE = `${'ab'.repeat(16)}.6a5b4c3d.AAAAAAAAAAAAAAAAAAAAAA`

const here = path.dirname(fileURLToPath(import.meta.url))
const builtScriptPath = path.resolve(
  here,
  '../../crates/ruum-gateway/browser/dist/script.js',
)
const srcScriptPath = path.resolve(
  here,
  '../../crates/ruum-gateway/browser/src/script.js',
)

function startFixture(opts: FixtureOptions): Promise<{
  url: string
  beacons: CapturedBeacon[]
  presses: URLSearchParams[]
  close: () => Promise<void>
}> {
  const built = fs.readFileSync(builtScriptPath, 'utf8')
  const beacons: CapturedBeacon[] = []
  const presses: URLSearchParams[] = []
  const cfg = JSON.stringify({
    mode: opts.mode,
    widget: opts.widget,
    widgetPosition: opts.widgetPosition ?? 'bottom_right',
    ask: opts.ask ?? false,
  })
  const wrapped = `(function(){var __RUUM_CFG__=${cfg};\n${built}})();\n`

  const html = `<!doctype html>
<html lang="${opts.lang ?? 'en'}">
<head>
  <meta charset="utf-8">
  <title>Fixture app</title>
  ${opts.head ?? ''}
  <script src="/.ruum/v1/script.js"></script>
</head>
<body>
  <h1>Fixture</h1>
  <form>
    <input id="email" type="text" value="">
    <input id="secret" type="password" value="">
    <button id="save" type="button">Save order</button>
  </form>
  <button id="boom" type="button">Trigger error</button>
  <button id="reject" type="button">Trigger rejection</button>
  <button id="logerr" type="button">Trigger console error</button>
  <button id="badfetch" type="button">Trigger failed fetch</button>
  <script>
    document.getElementById('boom').addEventListener('click', function () {
      setTimeout(function () {
        throw new Error('Failed on ' + window.location.href + ' from 203.0.113.7');
      }, 0);
    });
    document.getElementById('reject').addEventListener('click', function () {
      Promise.reject(new Error('Rejected at https://app.test/items?token=rej-secret#h'));
    });
    document.getElementById('logerr').addEventListener('click', function () {
      console.error('Console failure /path?secret_c=1', { secretObj: 'must-not-serialize' });
    });
    document.getElementById('badfetch').addEventListener('click', function () {
      fetch('/api/broken?api_key=fetch-secret-q#frag', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ secretBody: 'super-secret-req-body' }),
      }).catch(function () {});
    });
  </script>
</body>
</html>`

  const server = http.createServer((req, res) => {
    const reqUrl = req.url ?? '/'
    const pathname = reqUrl.split('?')[0] ?? '/'
    if (pathname === '/.ruum/v1/script.js') {
      res.writeHead(200, { 'Content-Type': 'text/javascript; charset=utf-8' })
      res.end(wrapped)
      return
    }
    if (pathname === '/.ruum/v1/telemetry' && req.method === 'POST') {
      const chunks: Buffer[] = []
      req.on('data', (c: Buffer) => chunks.push(c))
      req.on('end', () => {
        const buf = Buffer.concat(chunks)
        const raw = buf.toString('utf8')
        const parsed = JSON.parse(raw) as CapturedBeacon
        beacons.push({
          contentType: String(req.headers['content-type'] ?? ''),
          raw,
          bodyBytes: buf.length,
          page: parsed.page,
          traces: parsed.traces,
          agreed: parsed.agreed,
          events: parsed.events ?? [],
        })
        res.writeHead(202)
        res.end()
      })
      return
    }
    if (pathname === '/.ruum/v1/reports/open' && req.method === 'POST') {
      let body = ''
      req.on('data', (c: Buffer) => (body += c.toString()))
      req.on('end', () => {
        presses.push(new URLSearchParams(body))
        res.writeHead(200, { 'Content-Type': 'text/html' })
        res.end('<h1>The report page</h1>')
      })
      return
    }
    if (pathname === '/api/broken') {
      res.writeHead(500, { 'Content-Type': 'application/json' })
      res.end(JSON.stringify({ detail: 'secret-response-body-never-collected' }))
      return
    }
    // The gateway puts the proof of the request's trace here.
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Server-Timing': `app;dur=3, ruum;desc="${TRACE}"` })
    res.end(html)
  })

  return new Promise((resolve, reject) => {
    server.on('error', reject)
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address()
      if (!addr || typeof addr === 'string') {
        reject(new Error('unexpected server address'))
        return
      }
      resolve({
        url: `http://127.0.0.1:${addr.port}`,
        beacons,
        presses,
        // The browser can hold a spare connection open; close() alone would wait for it until the
        // test's timeout.
        close: () =>
          new Promise<void>((done) => {
            server.close(() => done())
            server.closeAllConnections()
          }),
      })
    })
  })
}

test('built browser script matches browser/src/script.js', () => {
  const src = fs.readFileSync(srcScriptPath, 'utf8').replace(/\r\n/g, '\n')
  const built = fs.readFileSync(builtScriptPath, 'utf8')
  const banner =
    '// Built from crates/ruum-gateway/browser/src/script.js by build.mjs. Do not edit by hand.\n'
  expect(built).toBe(banner + src)
})

const NOTHING = { cookies: [], local: 0, session: 0, databases: 0, caches: 0, workers: 0 }

/** Everything that the page's origin keeps in the browser. */
async function stored(page: Page) {
  const cookies = await page.context().cookies()
  const rest = await page.evaluate(async () => ({
    local: localStorage.length,
    session: sessionStorage.length,
    databases: (await indexedDB.databases()).length,
    // `caches` and workers exist on secure origins only (127.0.0.1 is one).
    caches: (await caches.keys()).length,
    workers: (await navigator.serviceWorker.getRegistrations()).length,
  }))
  return { cookies: cookies.map((c) => c.name), ...rest }
}

test('a page has a code of its own in its memory, which ends with the page', async ({ page }) => {
  const fixture = await startFixture({ mode: 'privacy', widget: true })
  try {
    for (let i = 0; i < 2; i++) {
      await page.goto(`${fixture.url}/page`)
      for (const id of ['#boom', '#logerr']) {
        const before = fixture.beacons.length
        await page.click(id)
        await expect.poll(() => fixture.beacons.length, { timeout: 10_000 }).toBeGreaterThan(before)
      }
    }
    const codes = fixture.beacons.map((b) => b.page ?? '')
    for (const c of codes) expect(c).toMatch(/^[A-Za-z0-9_-]{43}$/)
    // One code for each load, the same for all batches of it.
    expect(new Set(codes).size).toBe(2)
    expect(fixture.beacons.at(-1)?.traces).toEqual([TRACE])
    const logged = fixture.beacons.flatMap((b) => b.events).filter((e) => e.kind === 'console_error')
    expect(logged.map((e) => e.trace_id)).toEqual(['ab'.repeat(16), 'ab'.repeat(16)])
    expect(await stored(page)).toEqual(NOTHING)
    // The app's code does not find it in the page.
    const code = codes.at(-1) ?? ''
    expect(await page.content()).not.toContain(code)

    // The press opens a window and gives the code in the body, not in the address.
    const opened = page.waitForEvent('popup')
    await page.getByRole('button', { name: 'Report a problem' }).click()
    const popup = await opened
    await expect(popup.getByRole('heading', { name: 'The report page' })).toBeVisible()
    expect(new URL(popup.url()).pathname + new URL(popup.url()).search).toBe('/.ruum/v1/reports/open')
    expect(await popup.evaluate(() => window.opener)).toBeNull()
    expect(fixture.presses.map((p) => p.get('page'))).toEqual([code])
    expect(fixture.presses[0].get('traces')?.split(' ')).toContain(TRACE)
  } finally {
    await fixture.close()
  }
})

const QUESTION = {
  en: { title: 'May this app record how you use it?', yes: 'Yes', no: 'No', on: 'Recording is on. Change' },
  et: { title: 'Kas see rakendus võib salvestada, kuidas sa seda kasutad?', yes: 'Jah', no: 'Ei', on: 'Salvestamine on sees. Muuda' },
}

const clicks = (b: CapturedBeacon[]) => b.flatMap((x) => x.events).filter((e) => e.kind === 'breadcrumb' || e.kind === 'failed_request')

for (const lang of ['en', 'et'] as const) {
  test(`the question of the full mode is accessible and its answers are equal (${lang})`, async ({ page }) => {
    const fixture = await startFixture({ mode: 'full', ask: true, widget: true, lang })
    const text = QUESTION[lang]
    try {
      for (const viewport of [
        { width: 1280, height: 800 },
        { width: 320, height: 480 },
      ]) {
        await page.setViewportSize(viewport)
        await page.goto(fixture.url)
        const box = page.getByRole('region', { name: text.title })
        await expect(box).toBeVisible()
        await expect(page.locator('[data-ruum-recording]')).toHaveAttribute('lang', lang)
        await expect(page.getByRole('status')).toHaveText(text.title)
        const axe = await new AxeBuilder({ page })
          .include('[data-ruum-recording]')
          .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'])
          .analyze()
        expect(axe.violations.map((v) => v.id)).toEqual([])
        // Yes and No look the same and have the same size.
        const looks = await box.getByRole('button').evaluateAll((all) =>
          all.map((b) => {
            const { width, height } = b.getBoundingClientRect()
            const s = getComputedStyle(b)
            return [Math.round(width), Math.round(height), s.color, s.backgroundColor, s.border, s.font].join('|')
          }),
        )
        expect(looks).toHaveLength(2)
        expect(looks[0]).toBe(looks[1])
        // The whole question fits, or scrolls inside itself.
        const at = await box.boundingBox()
        expect(at!.y).toBeGreaterThanOrEqual(0)
        expect(at!.x + at!.width).toBeLessThanOrEqual(viewport.width)
      }
      // It takes no focus, and the keyboard comes to it first.
      expect(await page.evaluate(() => document.activeElement?.tagName)).toBe('BODY')
      await page.keyboard.press('Tab')
      await expect(page.getByRole('button', { name: text.yes, exact: true })).toBeFocused()
      await page.keyboard.press('Tab')
      await expect(page.getByRole('button', { name: text.no, exact: true })).toBeFocused()
      await page.keyboard.press('Shift+Tab')
      await page.keyboard.press('Enter')
      await expect(page.getByRole('button', { name: text.on })).toBeFocused()
    } finally {
      await fixture.close()
    }
  })
}

test('nothing more is recorded before a yes, and a yes can be taken back', async ({ page }) => {
  const fixture = await startFixture({ mode: 'full', ask: true, widget: false })
  const text = QUESTION.en
  const press = () => Promise.all([page.waitForResponse('**/api/broken?**'), page.click('#badfetch')])
  const error = async () => {
    const errors = () => fixture.beacons.flatMap((b) => b.events).filter((e) => e.kind === 'error').length
    const before = errors()
    await page.click('#boom')
    await expect.poll(errors, { timeout: 10_000 }).toBeGreaterThan(before)
  }
  try {
    await page.goto(fixture.url)
    await expect(page.getByRole('region', { name: text.title })).toBeVisible()
    await press()
    await error()
    expect(clicks(fixture.beacons)).toEqual([])
    expect(await stored(page), 'before an answer').toEqual(NOTHING)

    // No: nothing more, and the next page does not ask again.
    await page.getByRole('button', { name: text.no, exact: true }).click()
    await expect(page.getByRole('region', { name: text.title })).toHaveCount(0)
    await page.goto(`${fixture.url}/next`)
    await press()
    await error()
    await expect(page.locator('[data-ruum-recording]')).toHaveCount(0)
    expect(clicks(fixture.beacons)).toEqual([])
    expect(fixture.beacons.some((b) => b.agreed)).toBe(false)
    // Only the answer stays, until the tab closes.
    expect(await page.evaluate(() => ({ ...sessionStorage }))).toEqual({ 'ruum.recording': 'no' })
    expect(await stored(page)).toEqual({ ...NOTHING, session: 1 })

    // Yes: recorded from now on, also on the next page.
    await page.evaluate(() => sessionStorage.clear())
    await page.reload()
    await page.getByRole('button', { name: text.yes, exact: true }).click()
    await page.goto(`${fixture.url}/more`)
    await expect(page.getByRole('button', { name: text.on })).toBeVisible()
    await press()
    await error()
    expect(clicks(fixture.beacons).map((e) => e.kind)).toEqual(expect.arrayContaining(['breadcrumb', 'failed_request']))
    expect(fixture.beacons.at(-1)?.agreed).toBe(true)
    expect(await page.evaluate(() => ({ ...sessionStorage }))).toEqual({ 'ruum.recording': 'yes' })

    // Taken back: one press opens the question again.
    await page.getByRole('button', { name: text.on }).click()
    await page.getByRole('button', { name: text.no, exact: true }).click()
    const before = clicks(fixture.beacons).length
    await press()
    await error()
    expect(clicks(fixture.beacons).length).toBe(before)
    expect(fixture.beacons.at(-1)?.agreed).toBeUndefined()
  } finally {
    await fixture.close()
  }
})

test("an app with a dialog of its own passes its answer, and Ruum asks and stores nothing", async ({ page }) => {
  const fixture = await startFixture({
    mode: 'full',
    ask: true,
    widget: false,
    head: '<meta name="ruum-recording" content="app">',
  })
  try {
    await page.goto(fixture.url)
    await page.waitForLoadState('networkidle')
    await expect(page.locator('[data-ruum-recording]')).toHaveCount(0)
    const call = (yes: boolean) =>
      page.evaluate((yes) => (window as unknown as { ruum: { recording(yes: boolean): void } }).ruum.recording(yes), yes)
    const save = async (sent: number) => {
      await page.click('#save')
      await page.waitForTimeout(2_500)
      expect(clicks(fixture.beacons)).toHaveLength(sent)
    }
    await save(0)
    // The open page, then the click.
    await call(true)
    await save(2)
    await call(false)
    await save(2)
    await expect(page.locator('[data-ruum-recording]')).toHaveCount(0)
    expect(await stored(page)).toEqual(NOTHING)
  } finally {
    await fixture.close()
  }
})

test('privacy mode strips query strings, fragments, IPs, form values, bodies and sets no cookies', async ({
  page,
}) => {
  const fixture = await startFixture({ mode: 'privacy', widget: false })
  try {
    await page.goto(
      `${fixture.url}/plants/7?secret_token=abc123&email=kati@example.test#frag-secret`,
    )
    // Widget is hidden when disabled.
    await expect(page.locator('[data-ruum-report-widget="1"]')).toHaveCount(0)

    // Type sensitive values into form inputs and trigger errors + failing fetch.
    await page.fill('#email', 'private-form-email@example.test')
    await page.fill('#secret', 'hunter2-form-password')
    await page.click('#save')
    await page.click('#boom')
    await page.click('#reject')
    await page.click('#logerr')
    await page.click('#badfetch')

    // Trigger pagehide flush by navigating away.
    await page.goto('about:blank')

    await expect
      .poll(() => fixture.beacons.flatMap((b) => b.events).length, {
        timeout: 10_000,
      })
      .toBeGreaterThanOrEqual(3)

    // Script sets no cookies of its own and keeps nothing in the browser.
    await page.goto(fixture.url)
    expect(await stored(page)).toEqual(NOTHING)

    const allEvents = fixture.beacons.flatMap((b) => b.events)
    const kinds = new Set(allEvents.map((e) => e.kind))
    expect(kinds.has('error')).toBe(true)
    expect(kinds.has('unhandled_rejection')).toBe(true)
    expect(kinds.has('console_error')).toBe(true)
    // Privacy mode never sends breadcrumbs or failed_request details.
    expect(kinds.has('breadcrumb')).toBe(false)
    expect(kinds.has('failed_request')).toBe(false)

    for (const b of fixture.beacons) {
      expect(b.contentType.toLowerCase()).toContain('text/plain')
      expect(b.bodyBytes).toBeLessThanOrEqual(65_536)
      for (const forbidden of [
        'secret_token',
        'abc123',
        'kati@example.test',
        'frag-secret',
        '203.0.113.7',
        'private-form-email@example.test',
        'hunter2-form-password',
        'rej-secret',
        'secret_c',
        'must-not-serialize',
        'fetch-secret-q',
        'super-secret-req-body',
        'secret-response-body-never-collected',
      ]) {
        expect(b.raw).not.toContain(forbidden)
      }
      for (const ev of b.events) {
        if (ev.route !== undefined) {
          expect(ev.route).toBe('/plants/7')
        }
      }
    }
  } finally {
    await fixture.close()
  }
})

test('full mode adds breadcrumbs and failed request details without bodies, queries or form values', async ({
  page,
}) => {
  const fixture = await startFixture({
    mode: 'full',
    widget: true,
    widgetPosition: 'bottom_left',
  })
  try {
    await page.goto(`${fixture.url}/orders?secret_q=full123#frag`)

    // Report widget button is rendered when enabled and opens a top-level window.
    const widgetHost = page.locator('[data-ruum-report-widget="1"]')
    await expect(widgetHost).toHaveCount(1)
    const widgetBtn = widgetHost.getByRole('button', { name: 'Report a problem' })
    await expect(widgetBtn).toBeVisible()

    // Form input values must never leak even in full mode.
    await page.fill('#email', 'full-mode-secret-input@example.test')
    await page.fill('#secret', 'full-mode-password')
    await page.click('#save')
    await page.click('#badfetch')
    await page.waitForTimeout(300)
    await page.goto('about:blank')

    await expect
      .poll(() => fixture.beacons.flatMap((b) => b.events).length, {
        timeout: 10_000,
      })
      .toBeGreaterThanOrEqual(2)

    const allEvents = fixture.beacons.flatMap((b) => b.events)
    expect(allEvents.some((e) => e.kind === 'breadcrumb')).toBe(true)
    expect(allEvents.some((e) => e.kind === 'failed_request')).toBe(true)
    // The label and the address are fields, never part of the text (review T-5, PV-3).
    // The page that is open when the recording starts comes first (CONSENT-1), without its query.
    const crumbs = allEvents.filter((e) => e.kind === 'breadcrumb')
    expect(crumbs[0]).toMatchObject({ template: 'navigate {route}', fields: { route: '/orders' } })
    const click = crumbs[1]
    expect(click).toMatchObject({ template: 'click button {label}', fields: { label: 'Save order' } })
    expect(click).not.toHaveProperty('message')
    const failed = allEvents.find((e) => e.kind === 'failed_request')
    expect(failed).toMatchObject({ template: expect.stringMatching(/^POST \{url\} -> \w+$/) })
    expect(failed).not.toHaveProperty('message')

    for (const b of fixture.beacons) {
      for (const forbidden of [
        'secret_q',
        'full123',
        'frag',
        'full-mode-secret-input@example.test',
        'full-mode-password',
        'fetch-secret-q',
        'super-secret-req-body',
        'secret-response-body-never-collected',
      ]) {
        expect(b.raw).not.toContain(forbidden)
      }
    }
  } finally {
    await fixture.close()
  }
})
