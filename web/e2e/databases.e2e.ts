// The database page as Ann (card U-2a): an agent makes a Postgres database, Ann gives it write
// access in the UI, the agent's DELETE without WHERE waits for a person, Ann opens the request's
// `review_url`, sees the statement and the row count, approves it, and the agent's repeat runs.
// Axe checks both tabs and the open dialog in a real browser.
import AxeBuilder from '@axe-core/playwright'
import { expect, test, type Page } from '@playwright/test'
import { env, readRun, storageStatePath } from './support/env.ts'
import { agentToken, api, toast, uniqueName } from './support/app.ts'

test.use({ storageState: storageStatePath('ann') })

async function axe(page: Page, screen: string) {
  await expect(page.getByRole('status').filter({ hasText: /\.\.\.$/ })).toHaveCount(0)
  const result = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze()
  const bad = result.violations
    .filter((v) => v.impact === 'serious' || v.impact === 'critical')
    .map((v) => `${v.id} (${v.impact}): ${v.help} - ${v.nodes.map((n) => n.target.join(' ')).slice(0, 3).join(', ')}`)
  expect(bad, `axe on ${screen}`).toEqual([])
}

test('an agent asks to delete every row; Ann reviews it from the review_url and approves', async ({ page }) => {
  test.setTimeout(180_000)
  const { run } = readRun()
  await page.goto('/')
  await page.waitForURL(/\/t\/[0-9a-f-]{36}\/files/)
  const tenant = /\/t\/([0-9a-f-]{36})/.exec(page.url())![1]

  // An agent with a key (REST, as agents.e2e.ts does in the UI).
  const agentName = uniqueName('Gardener DB', run)
  const created = await api<{ id: string }>(page, 'POST', '/v1/agents', {
    tenant,
    body: { name: agentName, scope: { subtree: null, max_role: 'edit', expires_at: null } },
  })
  expect(created.status).toBe(201)
  const key = await api<{ secret: string }>(page, 'POST', `/v1/agents/${created.body.id}/keys`, { tenant, body: { name: 'e2e' } })
  expect(key.status).toBe(201)
  const token = await agentToken(key.body.secret)
  const asAgent = (method: string, path: string, body?: unknown) =>
    fetch(`${env.serverUrl}${path}`, {
      method,
      headers: {
        Authorization: `Bearer ${token}`,
        'Ruum-Tenant': tenant,
        'Content-Type': 'application/json',
        ...(method === 'GET' ? {} : { 'Idempotency-Key': crypto.randomUUID() }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    })

  // The agent makes a Postgres database in Ann's Files and waits until it is ready.
  const root = (await (await asAgent('GET', '/v1/nodes/root')).json()) as { id: string }
  const dbName = uniqueName('garden', run).replace(/\s+/g, '-')
  const made = await asAgent('POST', '/v1/databases', {
    parent_id: root.id,
    name: dbName,
    manifest: { engine: 'postgres', version: '17', plan: 'shared-small' },
  })
  test.skip(made.status === 503 || made.status === 501, `the stack cannot provision a database (${made.status}); backlog U2A-1`)
  expect(made.status).toBe(202)
  const dbId = ((await made.json()) as { database: { node: { id: string } } }).database.node.id
  await expect
    .poll(
      async () => {
        const r = await api<{ status: { state: string } }>(page, 'GET', `/v1/databases/${dbId}`, { tenant })
        return r.body?.status?.state
      },
      { timeout: 90_000, intervals: [1000] },
    )
    .toBe('ready')

  // Ann (Can manage) makes a table with 12 rows.
  for (const sql of ['CREATE TABLE plants (id int8 PRIMARY KEY, family text)', "INSERT INTO plants SELECT g, 'Rosaceae' FROM generate_series(1, 12) g"]) {
    const r = await api(page, 'POST', `/v1/databases/${dbId}/query`, { tenant, body: { sql, mode: 'write' } })
    expect(r.status, sql).toBe(200)
  }

  // Ann confirms both columns as Normal, so the agent's statements below touch no personal column.
  const confirm = await api(page, 'POST', `/v1/databases/${dbId}/columns/confirm`, {
    tenant,
    body: {
      columns: [
        { schema: 'public', table: 'plants', column: 'id', class: 'normal' },
        { schema: 'public', table: 'plants', column: 'family', class: 'normal' },
      ],
    },
  })
  expect(confirm.status).toBe(200)

  // The database row in Files opens the database page.
  await page.goto(`/t/${tenant}/files`)
  await page.getByRole('link', { name: dbName, exact: true }).click()
  await expect(page.getByRole('heading', { name: dbName, level: 1 })).toBeVisible()
  await expect(page.getByText('Postgres 17')).toBeVisible()
  await axe(page, 'database overview')

  // The agent's write without a grant answers 403 write_grant_required; its hint is the server's
  // give-access link, which opens the prompt prefilled. Ann closes it: nothing is given.
  const denied = await asAgent('POST', `/v1/databases/${dbId}/query`, { sql: 'UPDATE plants SET family = $1 WHERE id = 1', params: ['Lamiaceae'], mode: 'write' })
  expect(denied.status).toBe(403)
  const deniedBody = (await denied.json()) as { error: { code: string; hint?: string } }
  expect(deniedBody.error.code).toBe('write_grant_required')
  const hint = new URL(deniedBody.error.hint!)
  await page.goto(hint.pathname + hint.search)
  const give = page.getByRole('dialog', { name: `Give an agent access to ${dbName}` })
  await expect(give).toBeVisible()
  await expect(give.getByRole('combobox', { name: 'Agent' })).toHaveValue(created.body.id)
  await expect(give.getByRole('radio', { name: 'Change data' })).toBeChecked()
  await axe(page, 'give access prompt')
  await give.getByRole('button', { name: 'Cancel' }).click()
  await expect(give).toHaveCount(0)
  await expect(page.getByRole('region', { name: 'Access now' })).not.toContainText(agentName)
  await axe(page, 'database agent access')

  // The agent asks for the grant itself; Ann opens the request's review_url and approves it.
  const asking = await asAgent('POST', `/v1/databases/${dbId}/access-grant-requests`, {
    kind: 'write_live',
    duration_minutes: 60,
    reason: 'Fix the **12** plants <b>now</b>',
  })
  expect(asking.status).toBe(201)
  const grantRequest = ((await asking.json()) as { id: string; review_url: string }) 
  const grantReview = new URL(grantRequest.review_url)
  expect(grantReview.pathname).toBe(`/t/${tenant}/databases/${dbId}/access`)
  await page.goto(grantReview.pathname + grantReview.search)
  const grantDialog = page.getByRole('dialog', { name: `Review the request from ${agentName}` })
  await expect(grantDialog).toContainText("(Ruum didn't check this)")
  // The agent's reason shows as text, never as HTML or markdown.
  await expect(grantDialog.getByText('Fix the **12** plants <b>now</b>')).toBeVisible()
  await grantDialog.getByRole('button', { name: 'Approve' }).click()
  await expect(toast(page, `Approved. ${agentName} has the access now.`)).toBeVisible()
  await grantDialog.getByRole('button', { name: 'Close' }).last().click()
  await expect(page.getByRole('region', { name: 'Access now' })).toContainText(agentName)
  await expect(page.getByRole('region', { name: 'Access now' })).toContainText('Restore point')

  // The agent's DELETE without WHERE waits for a person. The statement path of queryDatabase is
  // card A-2w: until it lands the server answers 501 and nothing ran (backlog U2A-9).
  const asked = await asAgent('POST', `/v1/databases/${dbId}/query`, { sql: 'DELETE FROM plants', mode: 'write' })
  if (asked.status === 501) {
    const rows = await api<{ rows: unknown[][] }>(page, 'POST', `/v1/databases/${dbId}/query`, { tenant, body: { sql: 'SELECT count(*) FROM plants' } })
    expect(String(rows.body.rows[0][0])).toBe('12')
    // The statement review is not tested yet: the run reports this test as skipped, not passed
    // (review U-2a). The steps above ran and passed; the rest runs once the server answers 202.
    test.skip(true, 'agent statement approvals wait for card A-2w (the server answers 501); backlog U2A-9')
  }
  expect(asked.status).toBe(202)
  const approval = ((await asked.json()) as { approval: { id: string; review_url: string; status: string } }).approval
  expect(approval.status).toBe('pending')
  const review = new URL(approval.review_url)
  expect(review.pathname).toBe(`/t/${tenant}/databases/${dbId}/access`)
  expect(review.searchParams.get('request')).toBe(approval.id)

  // Ann opens the review_url: the dialog shows the statement and the row count, nothing is decided yet.
  await page.goto(review.pathname + review.search)
  const dialog = page.getByRole('dialog', { name: `Review the change from ${agentName}` })
  await expect(dialog).toBeVisible()
  await expect(dialog.getByRole('textbox', { name: /^The query, written by / })).toHaveValue('DELETE FROM plants')
  await expect(dialog).toContainText('About 12 rows.')
  await expect(dialog).toContainText('in the next 15 minutes')
  await axe(page, 'request dialog')
  await dialog.getByRole('button', { name: 'Approve' }).click()
  await expect(dialog).toContainText('approved this at')
  await expect(toast(page, `Approved. ${agentName} can make the change now.`)).toBeVisible()

  // The agent repeats the statement with the approval: it runs.
  const ran = await asAgent('POST', `/v1/databases/${dbId}/query`, { sql: 'DELETE FROM plants', mode: 'write', approval_id: approval.id })
  expect(ran.status).toBe(200)
  const count = await api<{ rows: unknown[][] }>(page, 'POST', `/v1/databases/${dbId}/query`, {
    tenant,
    body: { sql: 'SELECT count(*) FROM plants' },
  })
  expect(count.status).toBe(200)
  expect(String(count.body.rows[0][0])).toBe('0')
})
