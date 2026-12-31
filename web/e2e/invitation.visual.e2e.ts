// The link of an invitation in a real browser against the mock API: its token leaves the address,
// the history entry and the storage as soon as the page has it, and signing in between still works.
// Only a browser has the address bar and the session storage of a tab. The name ends in
// `.visual.e2e.ts`, so it runs in the `visual` project (the mock UI, no server); it takes no
// screenshots.
//   RUUM_E2E_MOCK_ONLY=1 npx playwright test e2e/invitation --project visual
import { expect, test, type Page } from '@playwright/test'

const KEPT = 'ruum.invitationToken'
const kept = (page: Page) => page.evaluate((key) => sessionStorage.getItem(key), KEPT)
const session = [
  { name: 'ruum_mock_session', value: '1', domain: 'localhost', path: '/' },
  { name: 'ruum_csrf', value: 'visual-test', domain: 'localhost', path: '/' },
]
const join = (page: Page) => page.getByRole('button', { name: 'Join Lovelace Lab' })

for (const link of ['/invitations/accept#token=demo-invite', '/invitations/accept?token=demo-invite']) {
  test(`the token leaves the address and the storage: ${link}`, async ({ page, context }) => {
    await context.addCookies(session)
    await page.goto(link)
    await expect(join(page)).toBeVisible()
    await expect(page).toHaveURL(/\/invitations\/accept$/)
    expect(await kept(page)).toBeNull()
    // After "Not now", neither Back nor a reload brings the invitation back.
    await page.getByRole('link', { name: 'Not now' }).click()
    await expect(page).toHaveURL(/\/files$/)
    await page.goBack()
    await expect(page.getByRole('heading', { name: 'Open the invitation link again' })).toBeVisible()
    await page.reload()
    await expect(join(page)).toBeHidden()
  })
}

test('the token waits for the sign-in, and leaves the storage after it', async ({ page, context }) => {
  await page.goto('/invitations/accept#token=demo-invite')
  await expect(page.getByText(/to join Lovelace Lab\./)).toBeVisible()
  expect(page.url()).not.toContain('demo-invite')
  await context.addCookies(session)
  await page.goto('/invitations/accept')
  await expect(join(page)).toBeVisible()
  expect(await kept(page)).toBeNull()
  // Another link in the same tab starts the page afresh.
  await page.evaluate(() => (window.location.hash = 'token=demo-revoked'))
  await expect(page.getByRole('heading', { name: "This invitation doesn't work any more" })).toBeVisible()
  await expect(page).toHaveURL(/\/invitations\/accept$/)
})
