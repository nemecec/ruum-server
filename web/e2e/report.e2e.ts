// Report page (/report, /report/callback) and receipt page (/r#<token>) end-to-end tests in real
// Chromium (card U-4b).
//
// Runs against the real server + Vite web UI from `scripts/e2e_browser.sh`:
// 1. Verifies the real server's `/v1/issue-receipts/resolve` rejects an unknown fragment token
//    with 404 (no account required, token never in URL path or query) and passes WCAG 2.2 A/AA.
// 2. Verifies `/report` guidance and custom-domain handoff confirmation (no silent open redirect)
//    and passes WCAG 2.2 A/AA.
// 3. Exercises the full interactive report -> preview -> explicit per-field choices -> confirmation
//    -> `/r#<token>` receipt -> reveal request decision flow in real Chromium (intercepting the
//    gateway's `/.ruum-report/v1/*` endpoints, so the preview can show records with personal
//    fields and the receipt a reveal request), checking URL `code` stripping, `no-referrer`, no
//    screenshot/drawing parts sent, and WCAG 2.2 A/AA on every screen. The same handoff through
//    the real gateway, with nothing intercepted, is in reportGateway.e2e.ts (backlog T-241).
import AxeBuilder from '@axe-core/playwright'
import { expect, test, type Page } from '@playwright/test'

async function axe(page: Page, screen: string) {
  await expect(page.getByRole('status').filter({ hasText: /\.\.\.$/ })).toHaveCount(0)
  const result = await new AxeBuilder({ page })
    .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'])
    .analyze()
  const bad = result.violations
    .filter((v) => v.impact === 'serious' || v.impact === 'critical')
    .map(
      (v) =>
        `${v.id} (${v.impact}): ${v.help} - ${v.nodes
          .map((n) => n.target.join(' '))
          .slice(0, 3)
          .join(', ')}`,
    )
  expect(bad, `axe on ${screen}`).toEqual([])
}

test('receipt page against the real server rejects unknown fragment tokens without leaking them in URLs', async ({
  browser,
}) => {
  const context = await browser.newContext()
  const page = await context.newPage()
  const token = 'ruum_rcpt_e2e_unknown_token_0123456789abcdef'
  const seenUrls: string[] = []
  page.on('request', (req) => seenUrls.push(req.url()))

  const receiptResponse = await page.goto(`/r#${token}`)
  // The Vite servers send the same page headers as Caddy (report-headers.ts).
  expect(receiptResponse?.headers()['referrer-policy']).toBe('no-referrer')
  expect(receiptResponse?.headers()['content-security-policy']).toBe("frame-ancestors 'none'")
  await expect(page.getByRole('heading', { name: "This link doesn't work", level: 1 })).toBeVisible()
  // The token leaves the address bar at once.
  await expect.poll(() => new URL(page.url()).hash).toBe('')
  await expect(page.locator('meta[name="referrer"]')).toHaveAttribute('content', 'no-referrer')
  // Token never appears in any outgoing network request URL.
  expect(seenUrls.some((u) => u.includes(token))).toBe(false)
  await axe(page, 'unknown receipt link')

  // Direct `/report` without `app_origin` shows guidance; custom domain asks confirmation.
  await page.goto('/report')
  await expect(page.getByRole('heading', { name: 'Report a problem', level: 1 })).toBeVisible()
  await axe(page, 'report guide')

  await page.goto('/report?app_origin=https://tracker.studiolinn.example')
  await expect(page.getByRole('heading', { name: 'Prepare a report?', level: 1 })).toBeVisible()
  await expect(page.getByText(/tracker\.studiolinn\.example/)).toBeVisible()
  await axe(page, 'report custom domain confirmation')
  await context.close()
})

test('full report and receipt flow strips callback code, sends explicit per-field choices, and passes axe', async ({
  browser,
}) => {
  const context = await browser.newContext()
  const page = await context.newPage()

  const handoffCode = 'e2e-handoff-code-0123456789'
  const handoffState = 'e2e_report_state_0123456789abcdef01'
  const csrfToken = 'e2e-report-csrf-token'
  const receiptToken = 'ruum_rcpt_e2e_filed_receipt_0123456789abcdef'
  const revealReqId = '0190a000-0000-7000-8000-00000000e2e1'

  let capturedMultipart = ''
  let capturedCsrf = ''
  let resolvedCount = 0
  let receiptState = {
    issue_title: 'Hours form went blank after saving',
    status: 'open',
    choices: [
      { field: 'email', choice: 'include' },
      { field: 'order_id', choice: 'pseudonymise' },
    ],
    reveal_requests: [
      {
        id: revealReqId,
        fields: [{ field: 'order_id', state: 'pending' }],
        reason: 'We need the order ID to trace the failed save.',
        created_at: new Date().toISOString(),
      },
    ],
    raw_copy_until: new Date(Date.now() + 7 * 86_400_000).toISOString(),
  }

  await page.route('**/.ruum-report/v1/session', async (route) => {
    const body = route.request().postDataJSON() as { code: string; state: string }
    expect(body).toEqual({ code: handoffCode, state: handoffState })
    await route.fulfill({
      status: 201,
      contentType: 'application/json',
      headers: { 'Cache-Control': 'no-store' },
      body: JSON.stringify({
        csrf_token: csrfToken,
        app_name: 'Project tracker',
        expires_at: new Date(Date.now() + 15 * 60_000).toISOString(),
      }),
    })
  })

  await page.route('**/.ruum-report/v1/preview', async (route) => {
    expect(route.request().headers()['ruum-report-csrf']).toBe(csrfToken)
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      headers: { 'Cache-Control': 'no-store' },
      body: JSON.stringify({
        raw_copy: true,
        records_without_personal_fields: 4,
        records: [
          {
            id: 'rec-email',
            at: '2026-12-12T10:15:00Z',
            level: 'error',
            template: 'Failed saving for {email} on {order_id}',
            personal_fields: [
              { field: 'email', value: 'helena@example.com' },
              { field: 'order_id', value: 'ORD-99' },
            ],
          },
        ],
      }),
    })
  })

  await page.route('**/.ruum-report/v1/reports', async (route) => {
    capturedCsrf = route.request().headers()['ruum-report-csrf'] ?? ''
    capturedMultipart = route.request().postData() ?? ''
    await route.fulfill({
      status: 201,
      contentType: 'application/json',
      headers: { 'Cache-Control': 'no-store' },
      body: JSON.stringify({ receipt_token: receiptToken }),
    })
  })

  await page.route('**/v1/issue-receipts/resolve', async (route) => {
    resolvedCount += 1
    const body = route.request().postDataJSON() as { token: string }
    expect(body).toEqual({ token: receiptToken })
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      headers: { 'Cache-Control': 'no-store' },
      body: JSON.stringify(receiptState),
    })
  })

  await page.route('**/v1/issue-receipts/decision', async (route) => {
    const body = route.request().postDataJSON() as {
      token: string
      request_id?: string
      fields: { field: string; choice: 'allow' | 'refuse' }[]
    }
    expect(body.token).toBe(receiptToken)
    if (body.fields[0]?.choice === 'allow') {
      receiptState = {
        ...receiptState,
        choices: receiptState.choices.map((c) => (c.field === body.fields[0].field ? { ...c, choice: 'include' } : c)),
        reveal_requests: [],
      }
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      headers: { 'Cache-Control': 'no-store' },
      body: JSON.stringify(receiptState),
    })
  })

  // No request of the callback page (its scripts, styles and API calls) carries the code in `Referer`.
  const referers: string[] = []
  page.on('request', (req) => {
    const referer = req.headers()['referer']
    if (referer) referers.push(referer)
  })
  const callbackResponse = await page.goto(`/report/callback?code=${handoffCode}&state=${handoffState}`)
  expect(callbackResponse?.headers()['referrer-policy']).toBe('no-referrer')
  await expect(page.getByRole('heading', { name: 'Report a problem with Project tracker', level: 1 })).toBeVisible()

  // Handoff code and state must be removed from the address bar immediately.
  expect(new URL(page.url()).pathname).toBe('/report')
  expect(new URL(page.url()).search).toBe('')
  await expect(page.locator('meta[name="referrer"]')).toHaveAttribute('content', 'no-referrer')
  expect(referers.filter((r) => r.includes(handoffCode))).toEqual([])

  // Preview and privacy disclosures are visible before sending.
  await expect(page.getByText('Ruum found 5 records of your visit. 1 of them may hold personal details.')).toBeVisible()
  await expect(page.getByText("Screenshots and drawings aren't available yet, so none are attached.")).toBeVisible()
  await expect(
    page.getByText("Records from the app's server can hold stand-ins for other people, and text that this page doesn't show."),
  ).toBeVisible()
  await axe(page, 'report page')

  // Pick explicit choices and submit.
  const emailGroup = page.getByRole('group', { name: 'email: what to share' })
  await emailGroup.getByRole('radio', { name: 'Share as it is' }).check()
  await page.getByLabel('What were you doing, and what went wrong?').fill('Hours form went blank after saving')
  await page.getByRole('button', { name: 'Send report' }).click()

  await expect(page.getByRole('heading', { name: 'Thanks, your report is in', level: 1 })).toBeVisible()
  expect(capturedCsrf).toBe(csrfToken)
  expect(capturedMultipart).toContain('name="description"')
  expect(capturedMultipart).toContain('Hours form went blank after saving')
  expect(capturedMultipart).toContain('{"email":"include","order_id":"pseudonymise"}')
  // The report names the records that this page showed.
  expect(capturedMultipart).toContain('["rec-email"]')
  expect(capturedMultipart).not.toContain('"*"')
  expect(capturedMultipart).not.toContain('name="screenshot"')
  expect(capturedMultipart).not.toContain('name="drawing"')
  await axe(page, 'report confirmation')

  // Open the receipt link in `/r#<token>` and decide on the reveal request.
  await page.getByRole('link', { name: 'Open status link' }).click()
  await expect(page.getByRole('heading', { name: 'Your report: Hours form went blank after saving', level: 1 })).toBeVisible()
  expect(new URL(page.url()).pathname).toBe('/r')
  expect(new URL(page.url()).search).toBe('')
  // The token is read once and leaves the address (and the history entry) at once.
  await expect.poll(() => new URL(page.url()).hash).toBe('')
  expect(resolvedCount).toBeGreaterThanOrEqual(1)
  await expect(page.getByRole('heading', { name: 'The team asks', level: 2 })).toBeVisible()
  await axe(page, 'receipt page with reveal request')

  await page.getByRole('button', { name: 'Allow', exact: true }).click()
  await expect(page.getByText('You allowed order_id. The team can see it now.')).toBeVisible()
  await expect(page.getByRole('heading', { name: 'The team asks', level: 2 })).toHaveCount(0)
  await axe(page, 'receipt page after allow')

  await context.close()
})
