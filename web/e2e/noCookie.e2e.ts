// No cookie without a use (card CONSENT-1), in a real browser with the real server and the real app
// gateway of scripts/e2e_browser.sh: a plain page, and an app with the browser script in the
// default mode, leave nothing in the browser. The press of "Report a problem" sets no cookie either,
// and the report page finds the records of that page. (An app with a server needs a sandbox, which this
// stack has not: crates/ruum-gateway/tests/no_cookie.rs runs support/serverApp.ts with a proxied app.)
import { execFileSync } from 'node:child_process'
import { expect, test } from '@playwright/test'
import { api, tenantOf, uniqueName } from './support/app.ts'
import { browserBehindEdge, kept } from './support/edge.ts'
import { readRun, storageStatePath } from './support/env.ts'
import { publishedApp, siteFolder } from './support/staticApp.ts'

const gatewayPort = process.env.RUUM_E2E_GATEWAY_PORT
const databaseUrl = process.env.RUUM_E2E_DATABASE_URL

test.use({ storageState: storageStatePath('ben') })

test('a public app leaves nothing in the browser until the visitor reports a problem', async ({ page }, info) => {
  test.skip(!gatewayPort || !databaseUrl, 'needs the app gateway of scripts/e2e_browser.sh')
  test.setTimeout(300_000)
  const { run } = readRun()
  const dir = siteFolder(info.outputPath(), `quiet-site-${run}-${Date.now().toString(36)}`, {
    'app.yaml': 'runtime: static\n',
    'index.html': '<!doctype html><title>Plain</title><h1>Plain</h1>\n',
    'recorded.html':
      '<!doctype html><title>Recorded</title><script src="/.ruum/v1/script.js"></script><h1>Recorded</h1>' +
      '<button onclick="setTimeout(() => { throw new Error(\'quiet \' + 1) })">Fail</button>\n',
    'own.html': '<!doctype html><title>Own</title><script>document.cookie = "own=1; Secure"</script><h1>Own</h1>\n',
  })
  const name = uniqueName('Quiet', run)
  const appId = await publishedApp(page, dir, name, 4)
  const tenant = tenantOf(page)
  const origin = `https://${new URL(await page.getByRole('textbox', { name: 'Address' }).inputValue()).hostname}`
  // The platform admin's approval, as in reportGateway.e2e.ts.
  const sql = `update tenant_app_settings set public_apps_approved_at = now(), public_apps_approved_by = 'e2e noCookie' where tenant_id = '${tenant}'`
  const steps = ['begin', "set local ruum.system = 'on'", sql, 'commit'].flatMap((c) => ['-c', c])
  expect(execFileSync('psql', [databaseUrl ?? '', '-v', 'ON_ERROR_STOP=1', ...steps], { encoding: 'utf8' })).toContain('UPDATE 1')
  const settings = await api(page, 'PATCH', `/v1/apps/${appId}/settings`, {
    tenant,
    body: { access: 'public', report_widget: { enabled: true } },
  })
  expect(settings.status, JSON.stringify(settings.body)).toBe(200)

  const edge = await browserBehindEdge(Number(gatewayPort), 'ruumapps.localhost', info.outputPath('edge'))
  try {
    const context = await edge.browser.newContext()
    const visitor = await context.newPage()
    await expect
      .poll(async () => (await visitor.goto(`${origin}/`))?.url(), { timeout: 30_000 })
      .toBe(`${origin}/`)
    await expect(visitor.getByRole('heading', { name: 'Plain' })).toBeVisible()
    expect(await kept(visitor)).toEqual([])

    await visitor.goto(`${origin}/recorded.html`)
    for (let i = 0; i < 2; i++) {
      const sent = visitor.waitForResponse(`${origin}/.ruum/v1/telemetry`)
      await visitor.getByRole('button', { name: 'Fail' }).click()
      // 503 where the stack's telemetry store does not answer (CI starts no Loki).
      expect([202, 503]).toContain((await sent).status())
    }
    expect(await kept(visitor)).toEqual([])

    // The control: the check sees a cookie.
    const other = await edge.browser.newContext()
    const own = await other.newPage()
    await own.goto(`${origin}/own.html`)
    expect(await kept(own)).toEqual(['cookie own'])
    await other.close()

    // The press and the handoff set no cookie: the window carries the reference to the page.
    const handoffs: string[] = []
    const names: string[] = []
    const previews: number[] = []
    context.on('response', (r) => {
      if (r.url().endsWith('/.ruum-report/v1/preview')) previews.push(r.status())
      if (!r.url().startsWith(origin)) return
      if (r.url().includes('/reports/handoff')) handoffs.push(r.url())
      void r.headersArray().then((all) => {
        for (const h of all) if (h.name.toLowerCase() === 'set-cookie') names.push(h.value.split(';')[0].replace(/=.+/, '=...'))
      })
    })
    const opened = visitor.waitForEvent('popup')
    await visitor.getByRole('button', { name: 'Report a problem' }).click()
    const report = await opened
    await expect(report.getByRole('heading', { name: `Report a problem with ${name}`, level: 1 })).toBeVisible({ timeout: 30_000 })
    expect(handoffs).toHaveLength(1)
    expect(handoffs[0]).toMatch(/&page=[A-Za-z0-9_-]{40,600}$/)
    // The two errors of this page are what the report offers.
    await expect.poll(() => previews.length, { timeout: 30_000 }).toBeGreaterThan(0)
    if (previews[0] === 200) await expect(report.getByText(/Ruum found 2 records of your visit/)).toBeVisible()
    else expect(previews[0]).toBeGreaterThanOrEqual(500)
    expect(names).toEqual([])
    expect(await kept(visitor)).toEqual([])
  } finally {
    await edge.close()
  }

  // Ben's plan has room for three apps, and other specs make theirs.
  const trashed = await api(page, 'POST', `/v1/nodes/${appId}/trash`, { tenant })
  expect(trashed.status, JSON.stringify(trashed.body)).toBeLessThan(300)
  const purged = await api(page, 'DELETE', `/v1/nodes/${appId}`, { tenant })
  expect(purged.status, JSON.stringify(purged.body)).toBeLessThan(300)
})
