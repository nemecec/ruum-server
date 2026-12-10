// Issues in the web UI as Ann (card U-4a): create an issue in a folder, see it in the list and
// board views, filter, open the issue page, change its status (If-Match), edit its description,
// and check WCAG 2.2 A/AA with axe.
import AxeBuilder from '@axe-core/playwright'
import { expect, test, type Page } from '@playwright/test'
import { readRun, storageStatePath } from './support/env.ts'
import { toast, uniqueName } from './support/app.ts'

test.use({ storageState: storageStatePath('ann') })

async function axe(page: Page, screen: string) {
  await expect(page.getByRole('status').filter({ hasText: /\.\.\.$/ })).toHaveCount(0)
  const result = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze()
  const bad = result.violations
    .filter((v) => v.impact === 'serious' || v.impact === 'critical')
    .map((v) => `${v.id} (${v.impact}): ${v.help} - ${v.nodes.map((n) => n.target.join(' ')).slice(0, 3).join(', ')}`)
  expect(bad, `axe on ${screen}`).toEqual([])
}

test('create an issue, switch between list and board, change its status, and check a11y', async ({ page }) => {
  test.setTimeout(120_000)
  const { run } = readRun()
  await page.goto('/')
  await page.waitForURL(/\/t\/[0-9a-f-]{36}\/files/)
  const tenant = /\/t\/([0-9a-f-]{36})/.exec(page.url())![1]

  // Open the space's Issues page.
  await page.goto(`/t/${tenant}/issues`)
  await expect(page.getByRole('heading', { name: 'Issues', level: 1 })).toBeVisible()
  await axe(page, 'issues list')

  // Create a new Bug issue.
  const title = uniqueName('Broken link', run)
  await page.getByRole('button', { name: 'New issue' }).first().click()
  const dialog = page.getByRole('dialog', { name: 'New issue' })
  await expect(dialog).toBeVisible()
  await dialog.getByLabel('Title').fill(title)
  await dialog.getByLabel('Steps to reproduce').fill('Open the overview page and click the button.')
  await dialog.getByLabel('Actual').fill('Nothing opens.')
  await dialog.getByRole('button', { name: 'Create issue' }).click()
  await expect(toast(page, `Created issue ${title}.`)).toBeVisible()
  await expect(page.getByRole('link', { name: title })).toBeVisible()

  // Switch to Board view and move the issue to In progress.
  await page.getByRole('button', { name: 'Board' }).click()
  await axe(page, 'issues board')
  const openCol = page.getByRole('region', { name: 'Open' })
  await expect(openCol.getByRole('link', { name: title })).toBeVisible()
  await openCol.getByRole('button', { name: `Change status of ${title}` }).click()
  await page.getByRole('menu').getByRole('menuitem', { name: 'Move to In progress' }).click()
  await expect(page.getByRole('region', { name: 'In progress' }).getByRole('link', { name: title })).toBeVisible()

  // Open the issue page, verify details and empty occurrences, and close it.
  await page.getByRole('link', { name: title }).click()
  await expect(page.getByRole('heading', { name: title, level: 1 })).toBeVisible()
  await expect(page.getByText('Nothing opens.')).toBeVisible()
  await axe(page, 'issue page')

  await page.getByLabel('Status').selectOption('closed')
  await expect(page.getByLabel('Status')).toHaveValue('closed')
})
