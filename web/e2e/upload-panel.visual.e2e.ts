// The upload panel closes itself after a batch that went well (card UX-2, rule R6), also when the
// pointer rested on a row's Cancel button while the upload ran: the button goes away when the
// upload ends, the browser then sends no mouseleave to React, and the panel stayed for ever (bug
// of 2026-12-04). Real mouse moves in a real browser against the mock API. The name ends in
// `.visual.e2e.ts`, so it runs in the `visual` project (the mock UI, no server); no screenshots.
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/upload-panel --project visual
import crypto from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { expect, test } from '@playwright/test'

const personal = '/t/0190a000-0000-7000-8000-000000000001'

test.beforeEach(async ({ context }) => {
  // The mock sign-in (mock-auth.ts) sets the session cookie of the mock API.
  await context.addCookies([
    { name: 'ruum_mock_session', value: '1', domain: 'localhost', path: '/' },
    { name: 'ruum_csrf', value: 'visual-test', domain: 'localhost', path: '/' },
  ])
})

test('the upload panel closes itself after the pointer rested on Cancel during the upload', async ({ page }, info) => {
  // 3 MB: several chunks, so the upload runs long enough for the pointer to rest on Cancel.
  const file = path.join(info.outputPath(), 'big.bin')
  fs.mkdirSync(path.dirname(file), { recursive: true })
  fs.writeFileSync(file, crypto.randomBytes(3 * 1024 * 1024))
  await page.goto(`${personal}/files`)
  await expect(page.getByRole('link', { name: 'Documents' })).toBeVisible()
  await page.getByLabel('Upload files').setInputFiles(file)
  const panel = page.getByRole('region', { name: 'Uploads' })
  const cancel = panel.getByRole('button', { name: 'Cancel upload of big.bin' })
  await cancel.hover()
  await expect(page.getByRole('status').filter({ hasText: 'Uploaded big.bin.' }).first()).toBeVisible({ timeout: 60_000 })
  await expect(cancel).toHaveCount(0)
  // The pointer goes back to the file list: the panel closes 5 s later.
  await page.mouse.move(400, 300)
  await expect(panel).toHaveCount(0, { timeout: 8_000 })
})
