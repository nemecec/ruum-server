// Web apps in the web UI as Ann (card UI-APPS): a folder upload with subfolders, an app made from the
// folder, its preview's steps against the real server, Publish, a second version, Go back, and the
// clear message when public apps are not approved for the space (decision 22). A person does here
// what an agent does over MCP.
//
// The laptop stack runs static apps (the static bucket in Garage, the memory runtime driver). A
// node22 app needs the Kubernetes builder (RUUM_BUILDER=kubernetes), which the laptop stack does
// not have: that case runs only with RUUM_E2E_NODE22=1 against a server that has it.
import fs from 'node:fs'
import path from 'node:path'
import { expect, test, type Page } from '@playwright/test'
import { readRun, storageStatePath } from './support/env.ts'
import { toast, uniqueName } from './support/app.ts'

test.use({ storageState: storageStatePath('ann') })

/** A folder on disk with these files (paths inside it), for the folder picker. */
function siteFolder(root: string, name: string, files: Record<string, string>): string {
  const dir = path.join(root, name)
  for (const [p, body] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(dir, p)), { recursive: true })
    fs.writeFileSync(path.join(dir, p), body)
  }
  return dir
}

async function uploadFolder(page: Page, dir: string, files: number) {
  await page.goto('/')
  await expect(page.getByRole('heading', { name: 'Files', level: 1 })).toBeVisible()
  await page.getByLabel('Upload a folder').setInputFiles(dir)
  await expect(toast(page, `Uploaded ${files} files to ${path.basename(dir)}.`)).toBeVisible({ timeout: 60_000 })
  // The upload panel at the bottom right closes by itself 5 s after the last upload went well
  // (card UX-2, rule R6). The pointer over it would hold it, so move the pointer away first.
  await page.mouse.move(0, 0)
  await expect(page.getByRole('region', { name: 'Uploads' })).toHaveCount(0, { timeout: 15_000 })
}

/** Apps > New app: picks the folder at the top of Files and makes the app with this name. */
async function newApp(page: Page, folder: string, name: string) {
  await page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Apps' }).click()
  await expect(page.getByRole('heading', { name: 'Apps', level: 1 })).toBeVisible()
  await page.getByRole('button', { name: 'New app' }).first().click()
  const d = page.getByRole('dialog', { name: 'New app' })
  // A click selects the folder (it does not open it); the button names it (rule R4).
  await d.getByRole('radio', { name: folder, exact: true }).click()
  await expect(d.getByRole('radio', { name: folder, exact: true })).toHaveAttribute('aria-checked', 'true')
  await d.getByRole('button', { name: `Use “${folder}”` }).click()
  await expect(d.getByText(`From the folder ${folder}.`)).toBeVisible()
  await d.getByLabel('App name').fill(name)
  await d.getByRole('button', { name: 'Make the app' }).click()
  return d
}

/** Waits on a preview's page until its steps are done ("Ready to try"). */
async function waitReady(page: Page) {
  await expect(page.getByRole('heading', { level: 1 })).toBeVisible()
  // The summary line above the steps is the one status region (UX-4): "Ready to try, took 48 s"
  // or "Failed at step 4: Starting".
  const ready = page.getByRole('status').getByText(/^Ready to try/)
  const failed = page.getByRole('status').getByText(/^Failed at step/)
  await expect(ready.or(failed)).toBeVisible({ timeout: 120_000 })
  if (await failed.isVisible()) {
    const steps = await page.getByRole('region', { name: 'Steps' }).or(page.locator('main')).innerText()
    throw new Error(`the preview failed:\n${steps}`)
  }
}

test('a folder upload becomes an app: preview, publish, a second version and going back', async ({ page }, info) => {
  test.setTimeout(300_000)
  const { run } = readRun()
  const folder = `site-${run}-${Date.now().toString(36)}`
  const dir = siteFolder(info.outputPath(), folder, {
    'app.yaml': 'runtime: static\n',
    'index.html': '<!doctype html><title>Plants</title><link rel="stylesheet" href="assets/style.css"><h1>Plants</h1>\n',
    'assets/style.css': 'h1 { color: green; }\n',
  })
  await uploadFolder(page, dir, 3)
  // The folder and its subfolder are in Files.
  await page.getByRole('link', { name: folder, exact: true }).click()
  await expect(page.getByRole('link', { name: 'assets', exact: true })).toBeVisible()
  await expect(page.getByRole('button', { name: 'app.yaml', exact: true })).toBeVisible()

  const name = uniqueName('Plants', run)
  await newApp(page, folder, name)

  // The preview's page: its steps run on the server, the badge follows them (getAppDeployment?wait).
  await expect(page.getByRole('heading', { name: /^Preview of /, level: 1 })).toBeVisible()
  await expect(page.getByText('Reading files')).toBeVisible()
  await waitReady(page)
  await expect(page.getByText('Packaging')).toBeVisible()
  const preview = await page.getByRole('textbox', { name: 'Preview address' }).inputValue()
  expect(preview).toMatch(/^https?:\/\/[a-z0-9]{8}--[a-z0-9-]+\.[a-z0-9-]+\.ruumapps\.localhost(:\d+)?\/?$/)
  await expect(page.getByRole('link', { name: 'Open preview' })).toHaveAttribute('href', preview)
  // The log of the steps: records, an empty log, or "not available" when the stack has no log store.
  await expect(page.getByRole('heading', { name: 'Log of the steps' })).toBeVisible()

  // Publish: version 1.
  await page.getByRole('button', { name: 'Publish', exact: true }).click()
  const publish = page.getByRole('dialog', { name: /^Publish Preview of .*\?$/ })
  await expect(publish).toContainText('It becomes version 1, the first live version of')
  await publish.getByRole('button', { name: 'Publish', exact: true }).click()
  await expect(toast(page, `${name} is live! Version 1.`)).toBeVisible({ timeout: 60_000 })
  await expect(page.getByRole('heading', { name: 'Version 1', level: 1 })).toBeVisible()

  // The app page: Live, its address, and a second preview with a label.
  await page.getByRole('navigation', { name: 'Breadcrumbs' }).getByRole('link', { name }).click()
  await expect(page.getByRole('heading', { name, level: 1 })).toBeVisible()
  await expect(page.getByRole('status').getByText('Live', { exact: true })).toBeVisible({ timeout: 30_000 })
  expect(await page.getByRole('textbox', { name: 'Address' }).inputValue()).toMatch(/ruumapps\.localhost/)
  await page.getByRole('button', { name: 'New preview' }).click()
  const make = page.getByRole('dialog', { name: `Make a preview of ${name}` })
  await make.getByLabel('What changed? (optional)').fill('Second look')
  await make.getByRole('button', { name: 'New preview' }).click()
  await expect(page.getByRole('heading', { name: 'Second look', level: 1 })).toBeVisible()
  await waitReady(page)
  await page.getByRole('button', { name: 'Publish', exact: true }).click()
  await page.getByRole('dialog', { name: 'Publish Second look?' }).getByRole('button', { name: 'Publish', exact: true }).click()
  await expect(toast(page, `${name} is live! Version 2.`)).toBeVisible({ timeout: 60_000 })

  // Versions: go back to version 1 (a new version, 3, with version 1's files).
  await page.getByRole('navigation', { name: 'Breadcrumbs' }).getByRole('link', { name: 'Versions' }).click()
  await expect(page.getByRole('heading', { name: 'Live versions' })).toBeVisible()
  await page.getByRole('button', { name: 'Go back to Version 1' }).click()
  const back = page.getByRole('dialog', { name: 'Go back to Version 1?' })
  await back.getByRole('button', { name: 'Go back', exact: true }).click()
  await expect(toast(page, 'Version 1 is live again.')).toBeVisible({ timeout: 60_000 })
  await expect(page.getByRole('link', { name: 'Version 3' })).toBeVisible({ timeout: 30_000 })

  // Settings: anyone on the internet needs Ruum's approval for the space, said in words.
  // The tab reads the space (getTenant): its approval decides whether the choice is open.
  const spaceRead = page.waitForResponse((r) => /^\/v1\/tenants\/[0-9a-f-]{36}$/.test(new URL(r.url()).pathname))
  await page.getByRole('navigation', { name: 'App pages' }).getByRole('link', { name: 'Settings' }).click()
  await spaceRead
  const anyone = page.getByRole('radio', { name: 'Anyone on the internet' })
  await expect(anyone).toBeVisible()
  const message = /^Ruum's team must turn on apps for everyone on the internet for .* first\. Ask Ruum's support\.$/
  // The space's approval says it before the person tries (the laptop server sends
  // `app_approval`); a server without it answers the save with `public_apps_not_allowed`.
  const said = await page
    .getByText(message)
    .waitFor({ timeout: 5_000 })
    .then(() => true)
    .catch(() => false)
  if (said) {
    await expect(anyone).toBeDisabled()
  } else {
    await anyone.check()
    await page.getByRole('button', { name: 'Save' }).click()
    await page.getByRole('dialog', { name: /to everyone on the internet\?$/ }).getByRole('button', { name: 'Open to everyone' }).click()
    await expect(page.getByText(message)).toBeVisible()
  }
  await expect(page.getByText('This app needs no secrets.')).toBeVisible()
})

test('the new-app picker says a folder has no app.yaml before any app is made', async ({ page }, info) => {
  const { run } = readRun()
  const folder = `notes-${run}-${Date.now().toString(36)}`
  await uploadFolder(page, siteFolder(info.outputPath(), folder, { 'readme.txt': 'no app here\n', 'more/notes.txt': 'still none\n' }), 2)
  await page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Apps' }).click()
  await page.getByRole('button', { name: 'New app' }).first().click()
  const d = page.getByRole('dialog', { name: 'New app' })
  // Card UX-3 (rule R4): the warning comes on the picker step, and the folder cannot be used.
  await d.getByRole('radio', { name: folder, exact: true }).click()
  await expect(d.getByText('This folder has no app.yaml at its top level. Choose the folder that has it.')).toBeVisible()
  await expect(d.getByRole('button', { name: `Use “${folder}”` })).toBeDisabled()
  // Inside the folder its files show greyed, so the person sees that app.yaml is missing.
  await d.getByRole('button', { name: `Open ${folder}` }).click()
  await expect(d.getByText('readme.txt', { exact: true })).toBeVisible()
  await expect(d.getByRole('radio', { name: 'more', exact: true })).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(d).toHaveCount(0)
})

test('a failed step says in plain words what went wrong, with the technical details folded (card P-142)', async ({ page, context }, info) => {
  test.setTimeout(300_000)
  const { run } = readRun()
  const folder = `empty-root-${run}-${Date.now().toString(36)}`
  // static.root names a folder that the upload does not have: the server fails the step
  // "Packaging" with validation_failed and the hint /static/root (ruum-core static_root_empty).
  const dir = siteFolder(info.outputPath(), folder, {
    'app.yaml': 'runtime: static\nstatic:\n  root: public\n',
    'index.html': '<!doctype html><title>Plants</title><h1>Plants</h1>\n',
  })
  await uploadFolder(page, dir, 2)
  await newApp(page, folder, uniqueName('Empty root', run))
  await expect(page.getByRole('status').getByText(/^Failed at step \d: Packaging$/)).toBeVisible({ timeout: 120_000 })
  const step = page.getByRole('list', { name: 'Steps' }).getByRole('listitem').filter({ hasText: 'Packaging' })
  await expect(
    step.getByText('The folder that app.yaml names in static.root has no files. Check static.root in app.yaml, then try again.'),
  ).toBeVisible()
  await expect(step.getByText(/Code for your agent/)).toHaveCount(0)
  // The code, the hint, the server's message and the preview's ID are folded.
  await expect(step.getByText('validation_failed')).toBeHidden()
  await step.getByText('Technical details').click()
  await expect(step.getByText('validation_failed')).toBeVisible()
  await expect(step.getByText('/static/root', { exact: true })).toBeVisible()
  await expect(step.getByText('the static root of the archive holds no files')).toBeVisible()
  await expect(step.getByText('Preview ID')).toBeVisible()
  // Ann has no agent in this space: no hint to give the details to one.
  await expect(step.getByText(/give them to your agent/)).toHaveCount(0)
  await context.grantPermissions(['clipboard-read', 'clipboard-write'])
  await step.getByRole('button', { name: 'Copy technical details' }).click()
  await expect(step.getByRole('button', { name: 'Copy technical details' })).toHaveText('Copied')
  const copied = JSON.parse(await page.evaluate(() => navigator.clipboard.readText()))
  expect(copied).toMatchObject({ step: 'image', code: 'validation_failed', hint: '/static/root' })
  expect(copied.deployment_id).toMatch(/^[0-9a-f-]{36}$/)
})

test('a node22 app builds and starts', async ({ page }, info) => {
  test.skip(process.env.RUUM_E2E_NODE22 !== '1', 'needs the Kubernetes builder (RUUM_BUILDER=kubernetes); the laptop stack has none')
  test.setTimeout(600_000)
  const { run } = readRun()
  const folder = `node-${run}-${Date.now().toString(36)}`
  const dir = siteFolder(info.outputPath(), folder, {
    'app.yaml': 'runtime: node22\nstart: node server.js\nhealth: /healthz\n',
    'package.json': JSON.stringify({ name: 'plants', version: '1.0.0', private: true, scripts: { start: 'node server.js' } }),
    'server.js':
      "require('http').createServer((q, s) => { s.writeHead(200, { 'content-type': 'text/plain' }); s.end(q.url === '/healthz' ? 'ok' : 'Plants') }).listen(process.env.PORT || 8080)\n",
  })
  await uploadFolder(page, dir, 3)
  await newApp(page, folder, uniqueName('Node plants', run))
  await expect(page.getByText('Building')).toBeVisible()
  await waitReady(page)
  await expect(page.getByText('node22')).toBeVisible()
})
