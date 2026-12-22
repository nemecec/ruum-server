// A published static app, made through the UI, for the tests that need a live app origin.
import fs from 'node:fs'
import path from 'node:path'
import { expect, type Page } from '@playwright/test'
import { toast } from './app.ts'

/** Writes the files of a static site into a new folder. */
export function siteFolder(root: string, name: string, files: Record<string, string>): string {
  const dir = path.join(root, name)
  for (const [p, body] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(dir, p)), { recursive: true })
    fs.writeFileSync(path.join(dir, p), body)
  }
  return dir
}

/** Uploads the folder with `files` files, makes an app of it and publishes version 1; returns the app's node ID. */
export async function publishedApp(page: Page, dir: string, name: string, files = 2): Promise<string> {
  const folder = path.basename(dir)
  await page.goto('/')
  await expect(page.getByRole('heading', { name: 'Files', level: 1 })).toBeVisible()
  await page.getByLabel('Upload a folder').setInputFiles(dir)
  await expect(toast(page, `Uploaded ${files} files to ${folder}.`)).toBeVisible({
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
