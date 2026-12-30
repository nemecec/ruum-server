// Escape in a question inside a dialog (backlog T-613) in a real browser against the mock API: only
// a browser turns the key into the `cancel` event of the top dialog. The name ends in
// `.visual.e2e.ts`, so it runs in the `visual` project (the mock UI, no server); it takes no
// screenshots.
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/dialog-escape --project visual
import { expect, test } from '@playwright/test'

test('Escape closes the question of a button, then the dialog around it, and not the panel behind them', async ({ page, context }) => {
  await context.addCookies([
    { name: 'ruum_mock_session', value: '1', domain: 'localhost', path: '/' },
    { name: 'ruum_csrf', value: 'visual-test', domain: 'localhost', path: '/' },
  ])
  await page.goto('/t/0190a000-0000-7000-8000-000000000001/files/0190a000-0000-7000-8000-000000000201')
  await page.getByRole('button', { name: 'Details of report.txt' }).click()
  const details = page.getByRole('region', { name: 'report.txt' })
  await details.getByRole('button', { name: 'Share' }).click()
  const share = page.getByRole('dialog', { name: 'Share report.txt' })
  const turnOff = share.getByRole('button', { name: 'Turn off the can view link' })
  await turnOff.click()
  const question = page.getByRole('dialog', { name: 'Turn off this link?' })
  await expect(question).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(question).toBeHidden()
  await expect(share).toBeVisible()
  await expect(turnOff).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(share).toBeHidden()
  await expect(details).toBeVisible()
})
