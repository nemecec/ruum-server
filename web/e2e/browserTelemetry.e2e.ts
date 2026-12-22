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
import { expect, test } from '@playwright/test'

interface CapturedBeacon {
  contentType: string
  raw: string
  bodyBytes: number
  events: Array<{
    kind: string
    at: string
    route?: string
    message?: string
    stack?: string
    fields?: Record<string, unknown>
    web_vital?: { name: string; value: number }
  }>
}

interface FixtureOptions {
  mode: 'privacy' | 'full'
  widget: boolean
  widgetPosition?: string
  reportUrl?: string
}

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
  close: () => Promise<void>
}> {
  const built = fs.readFileSync(builtScriptPath, 'utf8')
  const beacons: CapturedBeacon[] = []
  const cfg = JSON.stringify({
    mode: opts.mode,
    widget: opts.widget,
    widgetPosition: opts.widgetPosition ?? 'bottom_right',
    reportUrl: opts.reportUrl ?? 'https://ruum.localhost/report',
  })
  const wrapped = `(function(){var __RUUM_CFG__=${cfg};\n${built}})();\n`

  const html = `<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <title>Fixture app</title>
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
        const parsed = JSON.parse(raw) as { events: CapturedBeacon['events'] }
        beacons.push({
          contentType: String(req.headers['content-type'] ?? ''),
          raw,
          bodyBytes: buf.length,
          events: parsed.events ?? [],
        })
        res.writeHead(202)
        res.end()
      })
      return
    }
    if (pathname === '/api/broken') {
      res.writeHead(500, { 'Content-Type': 'application/json' })
      res.end(JSON.stringify({ detail: 'secret-response-body-never-collected' }))
      return
    }
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' })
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
        close: () => new Promise<void>((done) => server.close(() => done())),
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

    // Script sets no cookies of its own.
    expect(await page.context().cookies()).toHaveLength(0)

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
    reportUrl: 'https://ruum.localhost/report',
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
    const click = allEvents.find((e) => e.kind === 'breadcrumb')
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
