// Folders and apps in the file view as Ann (card UI-3), against the real server:
//
// - a real drop (P-157): the browser gets files and a folder with subfolders from the operating
//   system (Chrome's drag input, `Input.dispatchDragEvent` with file paths), as when a person drags
//   them from Finder: onto the empty space below the list, and onto a folder row;
// - "Create an app from this folder" in the folder's row menu (P-156): the new-app dialog opens on
//   the name, without the picker;
// - a folder with an app goes to the trash only after a question, and the Apps page lists the app
//   as in the trash, with Restore (listTrash with type=webapp).
import fs from 'node:fs'
import path from 'node:path'
import { expect, test, type Locator, type Page } from '@playwright/test'
import { readRun, storageStatePath } from './support/env.ts'
import { toast, uniqueName } from './support/app.ts'

test.use({ storageState: storageStatePath('ann') })

/** Writes `files` (paths inside `dir`) to disk and returns `dir`. */
function tree(dir: string, files: Record<string, string>): string {
  for (const [p, body] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(dir, p)), { recursive: true })
    fs.writeFileSync(path.join(dir, p), body)
  }
  return dir
}

/**
 * Drags `paths` (files or folders on disk) from outside the browser and drops them at `x`, `y`.
 * Chrome's drag input sends dragenter, dragover and drop with a real DataTransfer, so the page
 * reads folders with `webkitGetAsEntry`, as with a drag from Finder. The pointer moves twice over
 * the target: the drop happens only where the page accepted the last dragover.
 */
async function dropFiles(page: Page, paths: string[], at: { x: number; y: number }) {
  const cdp = await page.context().newCDPSession(page)
  const data = { items: [], files: paths, dragOperationsMask: 1 }
  await cdp.send('Input.dispatchDragEvent', { type: 'dragEnter', ...at, data })
  await cdp.send('Input.dispatchDragEvent', { type: 'dragOver', ...at, data })
  await cdp.send('Input.dispatchDragEvent', { type: 'dragOver', ...at, data })
  await cdp.send('Input.dispatchDragEvent', { type: 'drop', ...at, data })
  await cdp.detach()
}

/** The middle of an element, in the viewport. */
async function middle(el: Locator): Promise<{ x: number; y: number }> {
  const box = await el.boundingBox()
  if (!box) throw new Error('the element has no box')
  return { x: Math.round(box.x + box.width / 2), y: Math.round(box.y + box.height / 2) }
}

async function newFolder(page: Page, name: string) {
  await page.getByRole('button', { name: 'New folder' }).first().click()
  const d = page.getByRole('dialog', { name: 'New folder' })
  await d.getByLabel('Folder name').fill(name)
  await d.getByRole('button', { name: 'Create' }).click()
  await expect(page.getByRole('link', { name, exact: true })).toBeVisible()
}

async function waitUploadsDone(page: Page) {
  // The upload panel closes by itself a moment after the last upload went well (UX-2, rule R6);
  // the pointer over it would hold it.
  await page.mouse.move(0, 0)
  await expect(page.getByRole('region', { name: 'Uploads' })).toHaveCount(0, { timeout: 60_000 })
}

test('a real drop uploads a folder with subfolders below the list, and files onto a folder row', async ({ page }, info) => {
  const { run } = readRun()
  const top = uniqueName('Drop', run)
  const disk = info.outputPath('disk')
  const site = tree(path.join(disk, 'site'), {
    'app.yaml': 'runtime: static\n',
    'index.html': '<h1>Hi</h1>\n',
    'assets/app.css': 'h1 { color: green; }\n',
  })
  const photo = path.join(tree(path.join(disk, 'loose'), { 'photo.txt': 'a photo\n' }), 'photo.txt')

  await page.goto('/')
  await expect(page.getByRole('heading', { name: 'Files', level: 1 })).toBeVisible()
  await newFolder(page, top)
  await page.getByRole('link', { name: top, exact: true }).click()
  await expect(page.getByRole('heading', { name: top, level: 1 })).toBeVisible()
  await newFolder(page, 'Inbox')

  // The folder lands in the open folder also when it is dropped on the empty space below the
  // short list (the drop zone fills the page). Left of the toasts at the bottom right: a toast is
  // not part of the list.
  await page.mouse.move(0, 0)
  const main = await page.locator('main').boundingBox()
  if (!main) throw new Error('no main region')
  await dropFiles(page, [site], { x: Math.round(main.x + 80), y: Math.round(main.y + main.height - 60) })
  await expect(toast(page, 'Uploaded 3 files to site.')).toBeVisible({ timeout: 60_000 })
  await waitUploadsDone(page)
  await page.getByRole('link', { name: 'site', exact: true }).click()
  await expect(page.getByRole('button', { name: 'app.yaml', exact: true })).toBeVisible()
  await page.getByRole('link', { name: 'assets', exact: true }).click()
  await expect(page.getByRole('button', { name: 'app.css', exact: true })).toBeVisible()

  // A file dropped onto a folder row goes into that folder, not the open one.
  await page.getByRole('navigation', { name: 'Breadcrumbs' }).getByRole('link', { name: top, exact: true }).click()
  await expect(page.getByRole('heading', { name: top, level: 1 })).toBeVisible()
  const inbox = page.getByRole('row', { name: /Inbox/ })
  await dropFiles(page, [photo], await middle(inbox))
  await expect(toast(page, 'Uploaded photo.txt.')).toBeVisible({ timeout: 60_000 })
  await expect(page.getByRole('button', { name: 'photo.txt', exact: true })).toHaveCount(0)
  await page.getByRole('link', { name: 'Inbox', exact: true }).click()
  await expect(page.getByRole('button', { name: 'photo.txt', exact: true })).toBeVisible()
})

test('an app from a folder menu, the question before its folder goes to the trash, and the app in the trash on Apps', async ({ page }, info) => {
  test.setTimeout(180_000)
  const { run } = readRun()
  const folder = `garden-${run}-${Date.now().toString(36)}`
  const dir = tree(path.join(info.outputPath('disk'), folder), {
    'app.yaml': 'runtime: static\n',
    'index.html': '<!doctype html><title>Garden</title><h1>Garden</h1>\n',
  })
  await page.goto('/')
  await expect(page.getByRole('heading', { name: 'Files', level: 1 })).toBeVisible()
  await page.getByLabel('Upload a folder').setInputFiles(dir)
  await expect(toast(page, `Uploaded 2 files to ${folder}.`)).toBeVisible({ timeout: 60_000 })
  await waitUploadsDone(page)

  // The folder's row menu: the dialog opens on the name, with the folder chosen (no picker).
  await page.getByRole('button', { name: `Actions for ${folder}`, exact: true }).click()
  await page.getByRole('menu').getByRole('menuitem', { name: 'Create an app from this folder...' }).click()
  const d = page.getByRole('dialog', { name: 'New app' })
  await expect(d.getByText(`From the folder ${folder}.`)).toBeVisible()
  await expect(d.getByRole('radio')).toHaveCount(0)
  await expect(d.getByLabel('App name')).toHaveValue(folder)
  await d.getByRole('button', { name: 'Make the app' }).click()
  // The first preview's page.
  await expect(page).toHaveURL(/\/apps\/[0-9a-f-]{36}\/versions\/[0-9a-f-]{36}$/, { timeout: 30_000 })

  // Back in Files, the folder holds the app: the trash asks first and says what happens to it.
  await page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Files' }).click()
  await page.getByRole('button', { name: `Actions for ${folder}`, exact: true }).click()
  await page.getByRole('menu').getByRole('menuitem', { name: 'Move to trash' }).click()
  const ask = page.getByRole('dialog', { name: `Move ${folder} to the trash?` })
  await expect(ask).toContainText(`${folder} holds the app ${folder}.`)
  await expect(ask).toContainText('keeps its address')
  await ask.getByRole('button', { name: 'Move to trash' }).click()
  await expect(toast(page, `Moved ${folder} to the trash.`)).toBeVisible()

  // The Apps page lists the app as in the trash, with its folder, and Restore brings both back.
  await page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Apps' }).click()
  const row = page.getByRole('row', { name: new RegExp(folder) })
  await expect(row).toContainText('In the trash')
  await expect(row).toContainText(`In the trash with the folder ${folder}`)
  await row.getByRole('button', { name: `Restore ${folder}`, exact: true }).click()
  await expect(toast(page, `${folder} is back with the folder ${folder}.`)).toBeVisible()
  await expect(page.getByRole('link', { name: folder, exact: true })).toBeVisible()
})
