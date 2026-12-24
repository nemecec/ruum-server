// The upload control of Files (card UX-1, docs/ux/design-system.md 4.0 rule R3) in a real
// browser against the mock API: "Upload" is one menu button, "Folder..." opens the folder picker,
// and a picked folder of 4 files lands as a folder. The name ends in `.visual.e2e.ts`, so it runs
// in the `visual` project (the mock UI, no server); it takes no screenshots.
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/upload-menu --project visual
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

test('Upload > Folder... uploads a folder of 4 files as a folder', async ({ page }, info) => {
  const dir = path.join(info.outputPath(), 'site-4')
  for (const [p, body] of Object.entries({
    'app.yaml': 'runtime: static\n',
    'index.html': '<h1>Hi</h1>',
    'assets/app.css': 'h1{}',
    'assets/app.js': 'console.log(1)',
  })) {
    fs.mkdirSync(path.dirname(path.join(dir, p)), { recursive: true })
    fs.writeFileSync(path.join(dir, p), body)
  }
  await page.goto(`${personal}/files`)
  await expect(page.getByRole('link', { name: 'Documents' })).toBeVisible()
  // One upload control, and no separate folder button.
  await expect(page.getByRole('button', { name: /upload/i })).toHaveCount(1)
  await page.getByRole('button', { name: 'Upload', exact: true }).click()
  const menu = page.getByRole('menu')
  await expect(menu.getByRole('menuitem')).toHaveText(['Files...', 'Folder...'])
  const chooser = page.waitForEvent('filechooser')
  await menu.getByRole('menuitem', { name: 'Folder...' }).click()
  await (await chooser).setFiles(dir)
  await expect(page.getByRole('status').filter({ hasText: 'Uploaded 4 files to site-4.' }).first()).toBeVisible({ timeout: 30_000 })
  await expect(page.getByRole('link', { name: 'site-4' })).toBeVisible()
  await page.getByRole('link', { name: 'site-4' }).click()
  await expect(page.getByRole('heading', { level: 1, name: 'site-4' })).toBeVisible()
  await expect(page.getByRole('link', { name: 'assets' })).toBeVisible()
})

test('a pointer click on the upload chevron lets the finished panel close after the pointer leaves', async ({ page }) => {
  await page.goto(`${personal}/files`)
  await page.getByLabel('Upload files', { exact: true }).setInputFiles({
    name: 'panel-focus.txt', mimeType: 'text/plain', buffer: Buffer.from('done'),
  })
  const panel = page.getByRole('region', { name: 'Uploads' })
  await panel.getByRole('button', { name: 'Hide details' }).click()
  await page.getByRole('heading', { name: 'Files', level: 1 }).hover()
  await expect(panel).toBeHidden({ timeout: 15_000 })
})

test('on the phone, Upload fills the row and holds New folder', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto(`${personal}/files`)
  await expect(page.getByRole('link', { name: 'Documents' })).toBeVisible()
  const upload = page.getByRole('button', { name: 'Upload', exact: true })
  await expect(page.getByRole('button', { name: 'New folder' })).toHaveCount(0)
  // The action bar is one row under the title: the button is about as wide as the main region.
  const main = await page.getByRole('main').boundingBox()
  const box = await upload.boundingBox()
  expect(box!.width).toBeGreaterThan(main!.width - 64)
  await upload.click()
  await page.getByRole('menu').getByRole('menuitem', { name: 'New folder' }).click()
  await expect(page.getByRole('dialog', { name: 'New folder' })).toBeVisible()
})
