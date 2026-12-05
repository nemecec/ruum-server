// A new version of an existing app from another folder (card APP-2), against the real server: both
// ways in make a preview of the same app from another folder, and the app keeps its name and address.
// As Ben, in his own space: apps in the trash count towards the plan's app limit (free plan: 3), and
// apps.e2e.ts and folders.e2e.ts already make Ann's three.
//
// - "Update an app from this folder..." in a folder's row menu: pick the app, review, make the preview;
// - "Use another folder..." on the app page: pick the folder, review, make the preview;
// - the version lists say which folder each preview came from.
import fs from 'node:fs'
import path from 'node:path'
import { expect, test, type Page } from '@playwright/test'
import { readRun, storageStatePath } from './support/env.ts'
import { toast } from './support/app.ts'

test.use({ storageState: storageStatePath('ben') })

/** Writes `files` (paths inside `dir`) to disk and returns `dir`. */
function tree(dir: string, files: Record<string, string>): string {
  for (const [p, body] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(dir, p)), { recursive: true })
    fs.writeFileSync(path.join(dir, p), body)
  }
  return dir
}

/** Uploads the folder `dir` to the top folder of Files and waits until it is done. */
async function uploadFolder(page: Page, dir: string, files: number) {
  await page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Files' }).click()
  await expect(page.getByRole('heading', { name: 'Files', level: 1 })).toBeVisible()
  await page.getByLabel('Upload a folder').setInputFiles(dir)
  await expect(toast(page, `Uploaded ${files} files to ${path.basename(dir)}.`)).toBeVisible({ timeout: 60_000 })
  await expect(page.getByRole('link', { name: path.basename(dir), exact: true })).toBeVisible()
}

const PREVIEW_URL = /\/apps\/([0-9a-f-]{36})\/versions\/[0-9a-f-]{36}$/

test('a new version of an app from another folder, from the folder menu and from the app page', async ({ page }, info) => {
  test.setTimeout(240_000)
  const { run } = readRun()
  const stamp = `${run}-${Date.now().toString(36)}`
  const first = `herbs-${stamp}`
  const second = `herbs-v2-${stamp}`
  const disk = info.outputPath('disk')
  const page1 = '<!doctype html><title>Herbs</title><h1>Herbs</h1>\n'
  const page2 = '<!doctype html><title>Herbs</title><h1>Herbs, new layout</h1>\n'
  await page.goto('/')
  await uploadFolder(page, tree(path.join(disk, first), { 'app.yaml': 'runtime: static\n', 'index.html': page1 }), 2)

  // The app, from the first folder (card UI-3).
  await page.getByRole('button', { name: `Actions for ${first}`, exact: true }).click()
  await page.getByRole('menu').getByRole('menuitem', { name: 'Create an app from this folder...' }).click()
  const create = page.getByRole('dialog', { name: 'New app' })
  await create.getByRole('button', { name: 'Make the app' }).click()
  await expect(page).toHaveURL(PREVIEW_URL, { timeout: 30_000 })
  const appId = PREVIEW_URL.exec(new URL(page.url()).pathname)![1]

  // 1. The second folder's row menu: pick the app, see the review, make the preview.
  await uploadFolder(page, tree(path.join(disk, second), { 'app.yaml': 'runtime: static\n', 'index.html': page2 }), 2)
  await page.getByRole('button', { name: `Actions for ${second}`, exact: true }).click()
  await page.getByRole('menu').getByRole('menuitem', { name: 'Update an app from this folder...' }).click()
  const pick = page.getByRole('dialog', { name: 'Update an app from this folder' })
  await pick.getByRole('radio', { name: first, exact: true }).click()
  await pick.getByRole('button', { name: `Use “${first}”` }).click()
  const review = page.getByRole('dialog', { name: `New version of ${first} from a folder` })
  await expect(review.getByRole('link', { name: `/${second}` })).toBeVisible()
  await expect(review.getByRole('link', { name: `/${first}` })).toBeVisible()
  await expect(review).toContainText('The app keeps its name and address.')
  await review.getByRole('button', { name: 'Make the preview' }).click()
  await expect(toast(page, `Ruum is getting a preview of ${first} ready from the folder ${second}.`)).toBeVisible()
  await expect(page).toHaveURL(new RegExp(`/apps/${appId}/versions/[0-9a-f-]{36}$`), { timeout: 30_000 })
  await expect(page.getByRole('link', { name: `/${second}` }).first()).toBeVisible()

  // The versions list names the folder of each preview; the app keeps its name.
  await page.goto(new URL(page.url()).pathname.replace(/\/versions\/[0-9a-f-]{36}$/, '/versions'))
  await expect(page.getByRole('heading', { name: first, level: 1 })).toBeVisible()
  await expect(page.getByRole('link', { name: `/${second}` }).first()).toBeVisible()
  await expect(page.getByRole('link', { name: `/${first}` }).first()).toBeVisible()

  // 2. The app page: "Use another folder...", back to the first folder.
  await page.getByRole('button', { name: 'Use another folder...' }).click()
  const choose = page.getByRole('dialog', { name: `New version of ${first} from a folder` })
  // The picker opens in the folder the app is in, which is the first folder.
  await choose.getByRole('button', { name: `Use “${first}”` }).click()
  await expect(choose.getByRole('link', { name: `/${first}` }).first()).toBeVisible()
  await choose.getByLabel('What changed? (optional)').fill('Back to the first folder')
  await choose.getByRole('button', { name: 'Make the preview' }).click()
  await expect(page.getByRole('heading', { name: 'Back to the first folder', level: 1 })).toBeVisible({ timeout: 30_000 })
  await expect(page).toHaveURL(new RegExp(`/apps/${appId}/versions/[0-9a-f-]{36}$`))
})
