// The browser's side of `a_server_app_leaves_nothing_in_a_real_browser` in
// crates/ruum-gateway/tests/no_cookie.rs, which starts the gateway and the app behind it.
//   node e2e/support/serverApp.ts <gateway port> <apps domain> <app host>
import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { browserBehindEdge, kept } from './edge.ts'

const [port, domain, host] = process.argv.slice(2)
const work = fs.mkdtempSync(path.join(os.tmpdir(), 'ruum-server-app-'))
const edge = await browserBehindEdge(Number(port), domain, work)
try {
  const page = await edge.browser.newPage()
  const answer = await page.goto(`https://${host}/`)
  assert.equal(answer?.status(), 200)
  // The app is behind the proxy: its answer has the proof of the trace.
  assert.match(answer?.headers()['server-timing'] ?? '', /^ruum;desc="[0-9a-f]{32}\./)
  const sent = page.waitForResponse('**/.ruum/v1/telemetry')
  await page.getByRole('button', { name: 'Fail' }).click()
  assert.equal((await sent).status(), 202)
  assert.deepEqual(await kept(page), [])
  // The control: the check sees a cookie of this origin.
  await page.evaluate(() => {
    document.cookie = 'own=1; Secure'
  })
  assert.deepEqual(await kept(page), ['cookie own'])
} finally {
  await edge.close()
  fs.rmSync(work, { recursive: true, force: true })
}
