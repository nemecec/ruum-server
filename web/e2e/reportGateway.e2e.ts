// The report handoff through the real app gateway (backlog T-241, card REPORT-4): no route of the
// gateway is intercepted here. scripts/e2e_browser.sh starts ruum-gateway next to the server; app
// hosts are http://<app>.<tenant>.ruumapps.localhost:<gateway port> (Chromium resolves
// *.localhost), and Vite forwards /.ruum-report/* of the web UI's origin to the gateway with the
// Host kept, as Caddy does on the laptop stack and on staging.
//
// Ben publishes a static app in his own space and makes it public (the platform admin's approval
// is written straight into the stack's database, as the admin console would). A visitor without
// an account then reports a problem: /report?app_origin=<app> sets the SameSite=Strict state
// cookie with document.cookie, the app origin's handoff (the gateway) sends a one-time code back
// to /report/callback, the page redeems it at the gateway (the Origin check), the gateway clears
// the state cookie and sets the report session, and the report goes to the core and gives a
// receipt that the real server resolves.
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { expect, test, type Page, type Request } from '@playwright/test'
import { readRun, storageStatePath } from './support/env.ts'
import { api, tenantOf, toast, uniqueName } from './support/app.ts'

const gatewayPort = process.env.RUUM_E2E_GATEWAY_PORT
const databaseUrl = process.env.RUUM_E2E_DATABASE_URL

test.use({ storageState: storageStatePath('ben') })

function siteFolder(root: string, name: string, files: Record<string, string>): string {
  const dir = path.join(root, name)
  for (const [p, body] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(dir, p)), { recursive: true })
    fs.writeFileSync(path.join(dir, p), body)
  }
  return dir
}

/** Uploads the folder, makes an app of it and publishes version 1; returns the app's node ID. */
async function publishedApp(page: Page, dir: string, name: string): Promise<string> {
  const folder = path.basename(dir)
  await page.goto('/')
  await expect(page.getByRole('heading', { name: 'Files', level: 1 })).toBeVisible()
  await page.getByLabel('Upload a folder').setInputFiles(dir)
  await expect(toast(page, `Uploaded 2 files to ${folder}.`)).toBeVisible({
    timeout: 60_000,
  })
  await page.mouse.move(0, 0)
  await expect(page.getByRole('region', { name: 'Uploads' })).toHaveCount(0, {
    timeout: 15_000,
  })

  await page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Apps' }).click()
  await expect(page.getByRole('heading', { name: 'Apps', level: 1 })).toBeVisible()
  await page.getByRole('button', { name: 'New app' }).first().click()
  const d = page.getByRole('dialog', { name: 'New app' })
  await d.getByRole('radio', { name: folder, exact: true }).click()
  await d.getByRole('button', { name: `Use “${folder}”` }).click()
  await d.getByLabel('App name').fill(name)
  await d.getByRole('button', { name: 'Make the app' }).click()

  await expect(page.getByRole('heading', { name: /^Preview of /, level: 1 })).toBeVisible()
  const ready = page.getByRole('status').getByText(/^Ready to try/)
  const failed = page.getByRole('status').getByText(/^Failed at step/)
  await expect(ready.or(failed)).toBeVisible({ timeout: 120_000 })
  expect(await failed.isVisible(), 'the preview failed').toBe(false)
  await page.getByRole('button', { name: 'Publish', exact: true }).click()
  await page
    .getByRole('dialog', { name: /^Publish Preview of .*\?$/ })
    .getByRole('button', { name: 'Publish', exact: true })
    .click()
  await expect(toast(page, `${name} is live! Version 1.`)).toBeVisible({
    timeout: 60_000,
  })
  await page.getByRole('navigation', { name: 'Breadcrumbs' }).getByRole('link', { name }).click()
  await expect(page.getByRole('heading', { name, level: 1 })).toBeVisible()
  const m = /\/apps\/([0-9a-f-]{36})/.exec(page.url())
  if (!m) throw new Error(`no app ID in ${page.url()}`)
  return m[1]
}

test('a report through the real gateway: state cookie, Origin check, cookie clearing, receipt', async ({
  page,
  browser,
  request,
}, info) => {
  test.skip(!gatewayPort || !databaseUrl, 'needs the app gateway of scripts/e2e_browser.sh')
  test.setTimeout(300_000)
  const { run } = readRun()
  const web = new URL(info.project.use.baseURL ?? 'http://localhost:5182').origin

  // Ben's public static app.
  const marker = `Plants ${run}`
  const dir = siteFolder(info.outputPath(), `report-site-${run}-${Date.now().toString(36)}`, {
    'app.yaml': 'runtime: static\n',
    'index.html': `<!doctype html><title>${marker}</title><h1>${marker}</h1>\n`,
  })
  const name = uniqueName('Reported plants', run)
  const appId = await publishedApp(page, dir, name)
  const tenant = tenantOf(page)
  const address = await page.getByRole('textbox', { name: 'Address' }).inputValue()
  const appOrigin = `http://${new URL(address).hostname}:${gatewayPort}`
  expect(new URL(appOrigin).hostname).toMatch(/\.ruumapps\.localhost$/)
  // The platform admin's approval of public apps for Ben's space (decision 22), written as the
  // admin console writes it; then Ben makes the app public.
  // The table has row-level security: the platform's own cross-tenant writes run as `ruum.system`.
  const approved = execFileSync(
    'psql',
    [
      databaseUrl ?? '',
      '-v',
      'ON_ERROR_STOP=1',
      '-c',
      'begin',
      '-c',
      "set local ruum.system = 'on'",
      '-c',
      `update tenant_app_settings set public_apps_approved_at = now(), ` +
        `public_apps_approved_by = 'e2e reportGateway (backlog T-241)' where tenant_id = '${tenant}'`,
      '-c',
      'commit',
    ],
    { encoding: 'utf8' },
  )
  expect(approved).toContain('UPDATE 1')
  const settings = await api(page, 'PATCH', `/v1/apps/${appId}/settings`, {
    tenant,
    body: { access: 'public' },
  })
  expect(settings.status, JSON.stringify(settings.body)).toBe(200)
  // The gateway takes the change within a few seconds; then it serves the app to anyone.
  await expect
    .poll(async () => (await request.get(`${appOrigin}/`, { maxRedirects: 0 })).status(), { timeout: 30_000 })
    .toBe(200)

  // A visitor without an account.
  const context = await browser.newContext({
    storageState: { cookies: [], origins: [] },
  })
  const visitor = await context.newPage()
  const app = await visitor.goto(`${appOrigin}/`)
  expect(app?.status()).toBe(200)
  await expect(visitor.getByRole('heading', { name: marker, level: 1 })).toBeVisible()

  // The handoff: the page sets the state cookie and opens the app origin's handoff, which the
  // gateway answers with a one-time code for /report/callback.
  const handoffs: { status: number; location: string }[] = []
  visitor.on('response', (r) => {
    if (r.url().startsWith(`${appOrigin}/.ruum/v1/reports/handoff?state=`)) {
      handoffs.push({
        status: r.status(),
        location: r.headers()['location'] ?? '',
      })
    }
  })
  const previews: { status: number; json: boolean }[] = []
  visitor.on('response', (r) => {
    if (r.url() === `${web}/.ruum-report/v1/preview`) {
      previews.push({ status: r.status(), json: (r.headers()['content-type'] ?? '').startsWith('application/json') })
    }
  })
  const redeems: Request[] = []
  visitor.on('request', (r) => {
    if (r.url() === `${web}/.ruum-report/v1/session`) redeems.push(r)
  })
  await visitor.goto(`/report?app_origin=${encodeURIComponent(appOrigin)}`)
  await expect(
    visitor.getByRole('heading', {
      name: `Report a problem with ${name}`,
      level: 1,
    }),
  ).toBeVisible({
    timeout: 30_000,
  })
  expect(handoffs).toHaveLength(1)
  expect(handoffs[0].status).toBe(302)
  const callback = new URL(handoffs[0].location)
  expect(callback.origin + callback.pathname).toBe(`${web}/report/callback`)
  const code = callback.searchParams.get('code') ?? ''
  const state = callback.searchParams.get('state') ?? ''
  expect(code).not.toBe('')
  // The redeem carried the state cookie that the page set (SameSite=Strict, same origin).
  // (`allHeaders`: the Cookie header that the browser's network stack added.)
  const stateCookies = await Promise.all(
    redeems.map(
      async (r) => /__Host-ruum_report_state=([A-Za-z0-9_-]+)/.exec((await r.allHeaders())['cookie'] ?? '')?.[1],
    ),
  )
  expect(stateCookies).toEqual([state])
  // The code and state leave the address at once.
  expect(new URL(visitor.url()).search).toBe('')
  // The gateway cleared the state cookie and set the report session (HttpOnly, Strict).
  const cookies = await context.cookies(web)
  expect(cookies.find((c) => c.name === '__Host-ruum_report_state')).toBeUndefined()
  const session = cookies.find((c) => c.name === '__Host-ruum_report')
  expect(session?.httpOnly).toBe(true)
  expect(session?.sameSite).toBe('Strict')
  expect(session?.secure).toBe(true)
  // The visit cookie stays on the app origin; nothing of the app origin reaches the platform's.
  expect((await context.cookies(appOrigin)).some((c) => c.name === '__Host-ruum_visit')).toBe(true)

  // The code is spent, and another origin is refused before any code is looked at.
  const replay = await context.request.post(`${web}/.ruum-report/v1/session`, {
    headers: { Origin: web, Cookie: `__Host-ruum_report_state=${state}` },
    data: { code, state },
  })
  expect(replay.status()).toBe(400)
  const foreign = await context.request.post(`${web}/.ruum-report/v1/session`, {
    headers: { Origin: appOrigin },
    data: { code, state },
  })
  expect(foreign.status()).toBe(403)
  expect(((await foreign.json()) as { error: { code: string } }).error.code).toBe('permission_denied')

  // The report goes to the core through the gateway and gives a receipt.
  const description = `The list of plants is empty ${run}`
  await visitor.getByLabel('What were you doing, and what went wrong?').fill(description)
  const send = visitor.getByRole('button', { name: 'Send report' })
  // The preview goes through the gateway with the report session and its CSRF token. It reads the
  // visit's records in the stack's telemetry store; where that store does not answer (CI starts
  // no Loki), the gateway passes the core's failure on as a JSON error, and the visitor sends the
  // report without the records.
  await expect.poll(() => previews.length, { timeout: 30_000 }).toBeGreaterThan(0)
  expect(previews[0].json).toBe(true)
  if (previews[0].status === 200) {
    await expect(send).toBeEnabled({ timeout: 30_000 })
  } else {
    expect(previews[0].status).toBeGreaterThanOrEqual(500)
    await expect(send).toBeDisabled()
    await visitor.getByRole('button', { name: 'Remove records of this visit' }).click()
    await expect(send).toBeEnabled()
  }
  const filed = visitor.waitForResponse((r) => r.url() === `${web}/.ruum-report/v1/reports`)
  await send.click()
  expect((await filed).status()).toBe(201)
  await expect(
    visitor.getByRole('heading', {
      name: 'Thanks, your report is in',
      level: 1,
    }),
  ).toBeVisible()
  await visitor.getByRole('link', { name: 'Open status link' }).click()
  await expect(visitor.getByRole('heading', { name: /^Your report: /, level: 1 })).toBeVisible()
  await expect.poll(() => new URL(visitor.url()).hash).toBe('')
  await context.close()

  // Ben sees the report issue of his app.
  const issues = await api<{ items: unknown[] }>(page, 'GET', `/v1/issues?app_id=${appId}&source=report`, { tenant })
  expect(issues.status, JSON.stringify(issues.body)).toBe(200)
  expect(issues.body.items).toHaveLength(1)
})
