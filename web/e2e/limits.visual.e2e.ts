// The workspace build limit in a real browser against the mock UI (card LIM-1): a preview whose
// space builds as many apps as it may at once waits, says so in its summary line and under the
// step "Building" (no failure, no technical details), and builds when a slot is free. The mock
// makes a folder with the file `queued.build` wait for three steps, as ruum-core writes it; with
// `?mockStepMs` each step takes that long, so the waiting state stays on screen. The name ends in
// `.visual.e2e.ts`, so it runs in the `visual` project (no server).
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/limits --project visual
import fs from 'node:fs'
import path from 'node:path'
import { expect, test } from '@playwright/test'

const team = '/t/0190a000-0000-7000-8000-000000000002'

test.beforeEach(async ({ context }) => {
  await context.addCookies([
    { name: 'ruum_mock_session', value: '1', domain: 'localhost', path: '/' },
    { name: 'ruum_csrf', value: 'visual-test', domain: 'localhost', path: '/' },
  ])
})

test('a preview waits for a free build slot of its space, then builds (card LIM-1)', async ({ page }, info) => {
  test.setTimeout(120_000)
  const folder = 'queued-server'
  const dir = path.join(info.outputPath(), folder)
  fs.mkdirSync(dir, { recursive: true })
  for (const [name, body] of Object.entries({
    'app.yaml': 'runtime: node22\nstart: node server.js\n',
    'package.json': '{ "name": "queued", "private": true }\n',
    'server.js': "require('http').createServer((q, r) => r.end('ok')).listen(process.env.PORT)\n",
    'queued.build': 'the mock waits for a build slot\n',
  })) {
    fs.writeFileSync(path.join(dir, name), body)
  }
  await page.goto(`${team}/files?mockStepMs=1500`)
  await expect(page.getByRole('heading', { level: 1 })).toBeVisible()
  await page.getByLabel('Upload a folder').setInputFiles(dir)
  await expect(page.getByText(`Uploaded 4 files to ${folder}.`).first()).toBeVisible({ timeout: 30_000 })

  await page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Apps' }).click()
  await expect(page.getByRole('heading', { name: 'Apps', level: 1 })).toBeVisible()
  await page.getByRole('button', { name: 'New app' }).first().click()
  const d = page.getByRole('dialog', { name: 'New app' })
  await d.getByRole('radio', { name: folder, exact: true }).click()
  await d.getByRole('button', { name: `Use “${folder}”` }).click()
  await d.getByLabel('App name').fill('Queued server')
  await d.getByRole('button', { name: 'Make the app' }).click()

  // The preview waits: the summary line says so, and the step "Building" says why.
  const summary = page.getByRole('status').filter({ hasText: 'Waiting for a free build slot' })
  await expect(summary).toBeVisible({ timeout: 30_000 })
  const steps = page.getByRole('list', { name: 'Steps' })
  const building = steps.getByRole('listitem').filter({ hasText: 'Building' })
  await expect(building).toHaveAttribute('aria-current', 'step')
  await expect(building.getByText('This space builds 1 app at a time. This build starts when another one has finished.')).toBeVisible()
  await expect(page.getByText('Technical details')).toHaveCount(0)
  await expect(page.getByText(/^Failed at step/)).toHaveCount(0)

  // A slot is free: it builds, the waiting text goes, and the preview ends ready.
  await expect(page.getByRole('status').getByText(/^Ready to try/)).toBeVisible({ timeout: 60_000 })
  await expect(page.getByText('This space builds 1 app at a time.', { exact: false })).toHaveCount(0)
})
