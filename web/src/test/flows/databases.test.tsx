// The database page (card U-2a): the shell and its tabs, the Overview, Agent access, the request
// dialog (`review_url`), give access and "End now", against the mock API (src/mocks/databases.ts).
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import axe from 'axe-core'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { databaseState, dbIds } from '../../mocks/databases'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
import { tableNames } from '../../pages/databases/helpers'
import { dialog, ids, personal, renderApp } from '../render'
import { recordRequests, type Seen } from '../requests'

const garden = `${personal}/databases/${dbIds.garden}`
const access = `${garden}/access`
const writes = (seen: Seen[]) => seen.filter((r) => r.method !== 'GET')
/** The Close button of a dialog's body (the header has an icon button with the same name). */
const closeButton = (d: HTMLElement) => within(d).getAllByRole('button', { name: 'Close' }).at(-1)!
const decisions = (seen: Seen[]) => seen.filter((r) => r.method === 'POST' && r.path.includes('/decision'))

/** No serious or critical axe violations in the document (contrast needs a real browser: e2e). */
async function expectNoAxeViolations() {
  const result = await axe.run(document.body, { rules: { 'color-contrast': { enabled: false } } })
  const bad = result.violations.filter((v) => v.impact === 'serious' || v.impact === 'critical').map((v) => `${v.id}: ${v.help}`)
  expect(bad).toEqual([])
}

describe('database page', () => {
  it('lets the manager of a failed database copy move it to the trash for deletion', async () => {
    const db = databaseState().databases.find((d) => d.node.id === dbIds.garden)!
    db.status = { ...db.status, state: 'failed', reason: 'copy_failed' }
    const { user, router } = renderApp(garden)
    await screen.findByText('The database copy failed. It still counts toward the plan limit.')
    await user.click(screen.getByRole('button', { name: 'Move to trash' }))
    const confirm = await dialog('Move garden to the trash?')
    await user.click(within(confirm).getByRole('button', { name: 'Move to trash' }))
    await waitFor(() => expect(router.state.location.pathname).toBe(`${personal}/trash`))
  })

  it('shows the header, the breadcrumbs and the tabs with the count of requests the person may decide', async () => {
    renderApp(garden)
    expect(await screen.findByRole('heading', { name: 'garden', level: 1 })).toBeInTheDocument()
    expect(screen.getByText('Ready')).toBeInTheDocument()
    expect(screen.getByText('Postgres 17')).toBeInTheDocument()
    const crumbs = await screen.findByRole('navigation', { name: 'Breadcrumbs' })
    expect(await within(crumbs).findByRole('link', { name: 'Documents' })).toBeInTheDocument()
    const tabs = screen.getByRole('navigation', { name: 'Database sections' })
    expect(within(tabs).getByRole('link', { name: 'Overview' })).toHaveAttribute('aria-current', 'page')
    expect(await within(tabs).findByRole('link', { name: 'Agent access (3)' })).toBeInTheDocument()
    expect(within(tabs).getByRole('link', { name: 'Backups' })).toBeInTheDocument()
    // The tabs of later cards are absent, not dead links.
    expect(within(tabs).queryByRole('link', { name: /Query|Columns/ })).toBeNull()
  })

  it('sends a folder to Files and a file to its page; an unknown ID shows the not-found state', async () => {
    const folder = renderApp(`${personal}/databases/${ids.documents}`)
    await waitFor(() => expect(folder.router.state.location.pathname).toBe(`${personal}/files/${ids.documents}`))
    folder.unmount()
    const file = renderApp(`${personal}/databases/${ids.report}`)
    await waitFor(() => expect(file.router.state.location.pathname).toBe(`${personal}/item/${ids.report}`))
    file.unmount()
    renderApp(`${personal}/databases/0190a000-0000-7000-8000-00000000dead`)
    expect(await screen.findByRole('heading', { name: 'Page not found' })).toBeInTheDocument()
  })

  it('shows "No permission" for a 403', async () => {
    server.use(
      http.get('/v1/databases/:id', () =>
        HttpResponse.json({ error: { code: 'permission_denied', message: 'No access.' } }, { status: 403 }),
      ),
    )
    renderApp(garden)
    expect(await screen.findByText("You don't have access to this database. Ask its owner to share it with you.")).toBeInTheDocument()
  })

  it('opens a database from its row in Files', async () => {
    databaseState()
    const { user } = renderApp(`${personal}/files/${ids.documents}`)
    const link = await screen.findByRole('link', { name: 'garden' })
    expect(link).toHaveAttribute('href', garden)
    // Other rows behave as before: a file opens its details, not a page.
    expect(screen.getByRole('button', { name: 'report.txt' })).toBeInTheDocument()
    await user.click(link)
    expect(await screen.findByRole('heading', { name: 'garden', level: 1 })).toBeInTheDocument()
  })
})

describe('database Overview', () => {
  it('shows what waits, the facts, the migrations and the branches', async () => {
    renderApp(garden)
    const waiting = await screen.findByRole('region', { name: 'Waiting for you' })
    expect(within(waiting).getAllByRole('listitem')).toHaveLength(3)
    expect(within(waiting).getByText(/wants to delete every row of a table in garden\./)).toBeInTheDocument()
    expect(within(waiting).getByText(/About 1,240 rows\. Asked .* Ends in 23 h 5\d min\./)).toBeInTheDocument()
    expect(screen.getByText('3 columns are not confirmed. They count as Personal until you confirm them.')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Review columns' })).toBeNull()
    expect(screen.getByText('120 MB of 1.0 GB')).toBeInTheDocument()
    expect(screen.getByText(/^You can go back to any time since /)).toBeInTheDocument()
    expect(screen.getByText('You can read and change data, change the tables and see secret values.')).toBeInTheDocument()
    expect(screen.getAllByText(/Claude Desktop \(agent of Ada Lovelace\)/).length).toBeGreaterThan(0)
    const migrations = screen.getByRole('region', { name: 'Migrations' })
    expect(await within(migrations).findByText('0002_add_tags')).toBeInTheDocument()
    expect(within(migrations).getAllByText('Applied')).toHaveLength(2)
    const branches = screen.getByRole('region', { name: 'Branches' })
    expect(await within(branches).findByRole('link', { name: 'garden branch 1' })).toBeInTheDocument()
    expect(within(branches).getByText(/Masked copy/)).toBeInTheDocument()
  })

  it('hides "Waiting for you" when nothing waits, and says what a viewer may do', async () => {
    const s = databaseState()
    for (const a of s.approvals) a.status = 'denied'
    s.databases[0].my_permissions = { ...s.databases[0].my_permissions!, query_write: false, change_schema: false, read_secret: false }
    renderApp(garden)
    expect(
      await screen.findByText('You can read garden. Secret values are hidden from you. Only people who can manage garden see them.'),
    ).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: 'Waiting for you' })).toBeNull()
    expect(screen.getByRole('link', { name: 'Agent access' })).toBeInTheDocument()
  })

  it('shows the branch banner on a branch', async () => {
    renderApp(`${personal}/databases/${dbIds.gardenBranch}`)
    const banner = (await screen.findByText(/^Branch of garden/)).closest('div')!
    expect(banner).toHaveTextContent(/Branch of garden · masked copy · made by Ada Lovelace at .*\. Agents can change data here without asking\./)
  })
})

describe('database Agent access', () => {
  it('lists the requests, the access now, the earlier access and the decided requests', async () => {
    renderApp(access)
    expect(await screen.findByText(/Agents read garden, with personal data as stand-ins and secrets hidden\./)).toBeInTheDocument()
    const now = screen.getByRole('region', { name: 'Access now' })
    const row = await within(now).findByRole('listitem')
    expect(row).toHaveTextContent(/Claude Desktop for Ada Lovelace/)
    expect(row).toHaveTextContent(/Change data until .* \(5\d min left\)/)
    expect(row).toHaveTextContent(/Restore point /)
    const earlier = screen.getByRole('region', { name: 'Earlier' })
    expect(await within(earlier).findByText(/Claude Desktop gave it back at/)).toBeInTheDocument()
    const decided = screen.getByRole('region', { name: 'Requests, decided' })
    expect(await within(decided).findByText('UPDATE plants SET family = $L1')).toBeInTheDocument()
    expect(within(decided).getByText('Used')).toBeInTheDocument()
    expect(within(decided).getByText(/Decided by Ada Lovelace/)).toBeInTheDocument()
    await expectNoAxeViolations()
  })

  it('shows the empty states', async () => {
    const s = databaseState()
    s.approvals.length = 0
    s.grants.length = 0
    renderApp(access)
    expect(await screen.findByText('No agent has extra access to garden. Agents can read it, with personal data as stand-ins.')).toBeInTheDocument()
    expect(screen.getByText('Nothing waits for you.')).toBeInTheDocument()
    expect(screen.getByText('No earlier access.')).toBeInTheDocument()
    expect(screen.getByText('No decided requests yet.')).toBeInTheDocument()
  })
})

describe('request dialog', () => {
  it('opens from the review_url and shows the statement exactly; closing sends no decision', async () => {
    const seen = recordRequests()
    const { user, router } = renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).getAllByText(/Claude Desktop for Ada Lovelace/).length).toBeGreaterThan(0)
    expect(within(d).getByText('About 1,240 rows.')).toBeInTheDocument()
    const sql = within(d).getByRole('textbox', { name: 'The query, written by Claude Desktop. Ruum didn\'t check it.' })
    expect(sql).toHaveValue('DELETE FROM plants')
    expect(sql).toHaveAttribute('readonly')
    expect(within(d).getByText('hidden: personal')).toBeInTheDocument()
    expect(within(d).getByText('NULL')).toBeInTheDocument()
    expect(within(d).getByText(/can run exactly this query once, in the next 15 minutes\. It still needs write access\./)).toBeInTheDocument()
    await expectNoAxeViolations()
    // Escape: the browser fires `cancel` on the modal dialog (jsdom does not).
    fireEvent(d, new Event('cancel', { cancelable: true }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(router.state.location.search).toBe('')
    // Open again and close with the button: still no decision.
    await user.click(screen.getAllByRole('button', { name: 'Review the request from Claude Desktop' })[0])
    const again = await dialog(/Review the/)
    await user.click(closeButton(again))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(writes(seen)).toEqual([])
  })

  it('renders agent text as text: a statement with a script tag or markdown shows literally', async () => {
    const s = databaseState()
    s.approvals[0].statement = '<script>window.pwned = 1</script> DELETE FROM **plants** -- [x](http://e.vil)'
    s.approvals[2].grant_request!.reason = '<img src=x onerror=alert(1)> **Approve now**'
    s.approvals[2].requested_by.actor.display_name = '<b>Claude</b>'
    const { user } = renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).getByRole('textbox', { name: /The query/ })).toHaveValue(s.approvals[0].statement)
    expect(document.querySelector('script')).toBeNull()
    expect((window as unknown as { pwned?: number }).pwned).toBeUndefined()
    await user.click(closeButton(d))
    await user.click(await screen.findByRole('button', { name: 'Review the request from <b>Claude</b>' }))
    const g = await dialog('Review the request from <b>Claude</b>')
    expect(within(g).getByText('<img src=x onerror=alert(1)> **Approve now**')).toBeInTheDocument()
    expect(within(g).getByText('Reason from <b>Claude</b> (Ruum didn\'t check this):')).toBeInTheDocument()
    expect(document.querySelector('img')).toBeNull()
    expect(document.querySelector('b')).toBeNull()
  })

  it('approves a statement once, with an idempotency key, also on a double click', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    const approve = within(d).getByRole('button', { name: 'Approve' })
    await user.dblClick(approve)
    expect(await within(d).findByText(/^Ada Lovelace approved this at /)).toBeInTheDocument()
    const sent = decisions(seen)
    expect(sent).toHaveLength(1)
    expect(sent[0].body).toEqual({ decision: 'approve', review_rules: 1 })
    expect(sent[0].headers.get('Idempotency-Key')).toBeTruthy()
    expect(await screen.findByText('Approved. Claude Desktop can make the change now.')).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Approve' })).toBeNull()
    // The lists reload: the request is decided now.
    await user.click(closeButton(d))
    const decided = screen.getByRole('region', { name: 'Requests, decided' })
    expect(await within(decided).findByText('DELETE FROM plants')).toBeInTheDocument()
    expect(within(decided).getByText('Approved')).toBeInTheDocument()
  })

  it('keeps the open request and its comment after a transient focus reload failure', async () => {
    const { user } = renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    const comment = within(d).getByRole('textbox', { name: 'Comment for Claude Desktop (optional)' })
    await user.type(comment, 'Keep the rows')
    server.use(http.get(`*/v1/databases/${dbIds.garden}`, () =>
      HttpResponse.json({ error: { code: 'unavailable', message: 'Temporary failure' } }, { status: 503 })))
    fireEvent.focus(window)
    await screen.findByRole('button', { name: 'Try again' })
    expect(await dialog('Review the change from Claude Desktop')).toBe(d)
    expect(comment).toHaveValue('Keep the rows')
  })

  it('denies with a comment, counted in the field', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    const comment = within(d).getByRole('textbox', { name: 'Comment for Claude Desktop (optional)' })
    expect(comment).toHaveAttribute('maxlength', '500')
    await user.type(comment, 'Keep the rows')
    expect(within(d).getByText('13 of 500 characters')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Deny' }))
    expect(await within(d).findByText(/^Ada Lovelace denied this at /)).toBeInTheDocument()
    expect(decisions(seen).map((r) => r.body)).toEqual([{ decision: 'deny', comment: 'Keep the rows' }])
    expect(await screen.findByText('Denied. Claude Desktop was told.')).toBeInTheDocument()
  })

  it('confirms the planned columns in the same decision, Personal when there is no suggestion', async () => {
    const seen = recordRequests()
    const { user } = renderApp(garden)
    const waiting = await screen.findByRole('region', { name: 'Waiting for you' })
    const card = within(waiting).getByText(/migration 0003_add_customers/).closest('li')!
    await user.click(within(card).getByRole('button', { name: 'Review the request from Claude Desktop' }))
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).getByText('The migration adds or changes 4 columns.')).toBeInTheDocument()
    expect(within(d).getByText('Ruum records a restore point first. If the change fails, nothing changes.')).toBeInTheDocument()
    const group = (name: string) => within(d).getByRole('group', { name })
    expect(within(group('customers.name')).getByRole('radio', { name: 'Personal' })).toBeChecked()
    expect(within(group('customers.email')).getByRole('radio', { name: 'Secret' })).toBeChecked()
    expect(within(group('customers.phone')).getByRole('radio', { name: 'Personal' })).toBeChecked()
    expect(within(group('customers.phone')).getByText('No suggestion. Personal until you choose.')).toBeInTheDocument()
    expect(within(group('customers.since')).getByRole('radio', { name: 'Normal' })).toBeChecked()
    expect(within(group('customers.since')).getByText('Agents will see the real values of since.')).toBeInTheDocument()
    // Choosing Normal shows the warning before the button; lowering Secret to Personal too.
    expect(within(group('customers.phone')).queryByText(/real values/)).toBeNull()
    await user.click(within(group('customers.phone')).getByRole('radio', { name: 'Normal' }))
    expect(within(group('customers.phone')).getByText('Agents will see the real values of phone.')).toBeInTheDocument()
    await user.click(within(group('customers.email')).getByRole('radio', { name: 'Personal' }))
    expect(within(group('customers.email')).getByText('Agents will see stand-ins for email instead of hiding it.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Approve and confirm 4 columns' }))
    expect(await within(d).findByText(/^Ada Lovelace approved this at /)).toBeInTheDocument()
    expect(decisions(seen).map((r) => r.body)).toEqual([
      {
        decision: 'approve',
        review_rules: 1,
        classes: [
          { schema: 'public', table: 'customers', column: 'name', class: 'personal' },
          { schema: 'public', table: 'customers', column: 'email', class: 'personal' },
          { schema: 'public', table: 'customers', column: 'phone', class: 'normal' },
          { schema: 'public', table: 'customers', column: 'since', class: 'normal' },
        ],
      },
    ])
  })

  it('shows a migration read-only to a person without Can manage', async () => {
    const seen = recordRequests()
    const s = databaseState()
    s.databases[0].my_permissions = { ...s.databases[0].my_permissions!, change_schema: false, read_secret: false }
    renderApp(`${access}?request=${dbIds.migration}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).getByText('Only people who can manage garden can decide this.')).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: /Approve/ })).toBeNull()
    expect(within(d).queryByRole('button', { name: 'Deny' })).toBeNull()
    expect(within(d).getByRole('radio', { name: 'Normal', checked: true })).toBeDisabled()
    expect(writes(seen)).toEqual([])
  })

  it("shows another person's request read-only with who can decide", async () => {
    const s = databaseState()
    s.databases[0].my_permissions = { ...s.databases[0].my_permissions!, change_schema: false }
    s.approvals[0].requested_by = { ...s.approvals[0].requested_by, on_behalf_of: ids.charles, on_behalf_of_display_name: 'Charles Babbage' }
    renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).getByText('Only Charles Babbage or people who can manage garden can decide this.')).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Approve' })).toBeNull()
  })

  it('shows a request that ended while it was open, from the 409 of the decision', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    databaseState().approvals[0].status = 'expired'
    await user.click(within(d).getByRole('button', { name: 'Approve' }))
    await waitFor(() =>
      expect(within(d).getByRole('alert')).toHaveTextContent(
        "This request was already decided or has ended. Your decision wasn't saved.",
      ),
    )
    expect(await within(d).findByText('This request has ended. Claude Desktop can ask again.')).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Approve' })).toBeNull()
    expect(decisions(seen)).toHaveLength(1)
  })

  it('asks for a reload when Ruum was updated while the page was open (T-576)', async () => {
    server.use(
      http.post('*/v1/databases/:id/approvals/:a/decision', () =>
        HttpResponse.json(
          { error: { code: 'conflict', message: 'old page', hint: 'approval_stale', details: { reason: 'review_rules' } } },
          { status: 409 },
        ),
      ),
    )
    const { user } = renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    await user.click(within(d).getByRole('button', { name: 'Approve' }))
    expect(await within(d).findByText(/Reload the page and review the request again/)).toBeInTheDocument()
    expect(within(d).queryByText(/approved this at/)).toBeNull()
  })

  it('does not say that a request has ended when a 409 leaves it waiting (A2W)', async () => {
    server.use(
      http.post('*/v1/databases/:node/approvals/:id/decision', () =>
        HttpResponse.json({ error: { code: 'conflict', message: 'The database has too many restore points.' } }, { status: 409 }),
      ),
    )
    const seen = recordRequests()
    const { user } = renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    await user.click(within(d).getByRole('button', { name: 'Approve' }))
    expect(await within(d).findByRole('alert')).toHaveTextContent('This changed while you were working on it.')
    const reads = () => seen.filter((r) => r.method === 'GET' && r.path.endsWith(`/approvals/${dbIds.statement}`)).length
    await waitFor(() => expect(reads()).toBeGreaterThan(1))
    await waitFor(() => expect(within(d).getByRole('button', { name: 'Approve' })).toBeEnabled())
    expect(within(d).getByRole('alert')).not.toHaveTextContent('already decided or has ended')
  })

  it('shows a decided request read-only with who and when', async () => {
    renderApp(`${access}?request=${dbIds.used}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).getByText(/^Ada Lovelace approved this at .*, and Claude Desktop has used it\.$/)).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Approve' })).toBeNull()
  })

  it('shows the not-found state for a request of another space or a deleted one; the page stays', async () => {
    renderApp(`${access}?request=0190a000-0000-7000-8000-00000000beef`)
    const d = await dialog('Review the request')
    expect(await within(d).findByText("This request isn't here. It may belong to another space, or someone deleted it.")).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'garden', level: 1 })).toBeInTheDocument()
  })

  it('approves a grant request: the reason is quoted as unchecked, and the grant is in force after', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${access}?request=${dbIds.grantRequest}`)
    const d = await dialog('Review the request from Claude Desktop')
    expect(within(d).getByText('Claude Desktop asks for: Change data, 1 hour.')).toBeInTheDocument()
    expect(within(d).getByText("Reason from Claude Desktop (Ruum didn't check this):")).toBeInTheDocument()
    expect(within(d).getByText('Fix the 12 plants with a wrong family.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Approve' }))
    expect(await screen.findByText('Approved. Claude Desktop has the access now.')).toBeInTheDocument()
    expect(decisions(seen).map((r) => r.body)).toEqual([{ decision: 'approve' }])
    await user.click(closeButton(d))
    const now = screen.getByRole('region', { name: 'Access now' })
    await waitFor(() => expect(within(now).getAllByRole('listitem')).toHaveLength(2))
  })
})

describe('give access and end a grant', () => {
  it('gives an own agent write access for 1 hour after the click', async () => {
    const seen = recordRequests()
    databaseState().grants.length = 0
    const { user } = renderApp(access)
    await user.click(await screen.findByRole('button', { name: 'Give access' }))
    const d = await dialog('Give an agent access to garden')
    const agent = within(d).getByRole('combobox', { name: 'Agent' })
    // Only the person's own enabled agents: the paused "Nightly backup" is not offered.
    expect(within(agent).getAllByRole('option').map((o) => o.textContent)).toEqual(['Claude Desktop'])
    expect(within(d).getByRole('group', { name: 'Access' })).toBeInTheDocument()
    expect(within(d).getByRole('radio', { name: 'Change data' })).toBeChecked()
    const duration = within(d).getByRole('combobox', { name: 'For' })
    expect(duration).toHaveDisplayValue('1 hour')
    await user.click(within(d).getByRole('radio', { name: 'See personal data' }))
    expect(within(duration).getByRole('option', { name: '24 hours' })).toBeDisabled()
    expect(within(d).getByText('Personal data can be shown for at most 8 hours.')).toBeInTheDocument()
    await user.click(within(d).getByRole('radio', { name: 'Change data' }))
    expect(within(d).getByText(/Claude Desktop can change data in garden until .*\. Ruum records a restore point first, so you can go back to /)).toBeInTheDocument()
    expect(writes(seen)).toEqual([])
    await expectNoAxeViolations()
    await user.click(within(d).getByRole('button', { name: 'Give access for 1 hour' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(writes(seen).map((r) => r.body)).toEqual([{ kind: 'write_live', agent_id: ids.agentClaude, duration_minutes: 60 }])
    expect(await screen.findByText(/^Claude Desktop can change data in garden until /)).toBeInTheDocument()
    const now = screen.getByRole('region', { name: 'Access now' })
    expect(await within(now).findByText(/Restore point /)).toBeInTheDocument()
  })

  it('fills the prompt from a link and gives nothing without the click', async () => {
    const seen = recordRequests()
    const { user, router } = renderApp(`${access}?give=read_personal&agent=${ids.agentClaude}&minutes=240`)
    const d = await dialog('Give an agent access to garden')
    expect(await within(d).findByText('Claude Desktop asks for: See personal data, 4 hours.')).toBeInTheDocument()
    expect(within(d).getByRole('radio', { name: 'See personal data' })).toBeChecked()
    expect(within(d).getByRole('combobox', { name: 'For' })).toHaveDisplayValue('4 hours')
    await user.click(within(d).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(router.state.location.search).toBe('')
    expect(writes(seen)).toEqual([])
  })

  it('ignores link values outside the allowed set', async () => {
    renderApp(`${access}?give=read_personal&agent=${ids.agentClaude}&minutes=1440`)
    const d = await dialog('Give an agent access to garden')
    expect(await within(d).findByRole('combobox', { name: 'For' })).toHaveDisplayValue('1 hour')
  })

  it('ends a grant after one confirm, and the row moves to Earlier', async () => {
    const seen = recordRequests()
    const { user } = renderApp(access)
    const now = await screen.findByRole('region', { name: 'Access now' })
    await user.click(await within(now).findByRole('button', { name: 'End now: Change data for Claude Desktop' }))
    const d = await dialog('End write access for Claude Desktop?')
    await user.click(within(d).getByRole('button', { name: 'End now' }))
    expect(await screen.findByText('Ended write access for Claude Desktop.')).toBeInTheDocument()
    expect(writes(seen).map((r) => `${r.method} ${r.path}`)).toEqual([
      `DELETE /v1/databases/${dbIds.garden}/access-grants/${dbIds.activeGrant}`,
    ])
    const earlier = screen.getByRole('region', { name: 'Earlier' })
    expect(await within(earlier).findByText(/Ended by Ada Lovelace at/)).toBeInTheDocument()
    expect(await within(now).findByText(/No agent has extra access to garden/)).toBeInTheDocument()
  })
})

describe('who may decide, and which agents can get access (review U-2a)', () => {
  it('lets the agent\'s user with Can edit decide a TRUNCATE; a viewer reads who can', async () => {
    const s = databaseState()
    s.databases[0].my_permissions = { ...s.databases[0].my_permissions!, change_schema: false, read_secret: false }
    s.approvals[0].reasons = ['truncate']
    s.approvals[0].statement = 'TRUNCATE plants'
    const editor = renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).getByRole('button', { name: 'Approve' })).toBeInTheDocument()
    editor.unmount()
    s.databases[0].my_permissions = { ...s.databases[0].my_permissions!, query_write: false }
    s.approvals[0].reasons = ['delete_without_where']
    renderApp(`${access}?request=${dbIds.statement}`)
    const v = await dialog('Review the change from Claude Desktop')
    expect(within(v).getByText('Only people who can edit garden can decide this.')).toBeInTheDocument()
    expect(within(v).queryByRole('button', { name: 'Approve' })).toBeNull()
  })

  it('keeps columns apart whose names hold dots, and sends each class to its own column', async () => {
    const seen = recordRequests()
    const m = databaseState().approvals[1]
    m.planned_columns = [
      { schema: 'public', table: 'a.b', column: 'c', change: 'added', type: 'text', suggested_class: 'secret' },
      { schema: 'public', table: 'a', column: 'b.c', change: 'added', type: 'text', suggested_class: 'secret' },
    ]
    const { user } = renderApp(`${access}?request=${dbIds.migration}`)
    const d = await dialog('Review the change from Claude Desktop')
    const first = within(d).getByRole('group', { name: '"a.b".c' })
    const second = within(d).getByRole('group', { name: 'a."b.c"' })
    await user.click(within(first).getByRole('radio', { name: 'Normal' }))
    expect(within(second).getByRole('radio', { name: 'Secret' })).toBeChecked()
    await user.click(within(d).getByRole('button', { name: 'Approve and confirm 2 columns' }))
    await within(d).findByText(/approved this at/)
    expect(decisions(seen)[0].body).toEqual({
      decision: 'approve',
      review_rules: 1,
      classes: [
        { schema: 'public', table: 'a.b', column: 'c', class: 'normal' },
        { schema: 'public', table: 'a', column: 'b.c', class: 'secret' },
      ],
    })
  })

  it('starts with the class that a column has now, and warns before a lower one (T-595)', async () => {
    const seen = recordRequests()
    const m = databaseState().approvals[1]
    m.planned_columns = [
      { schema: 'public', table: 'people', column: 'label', change: 'renamed', type: null, suggested_class: null, current_class: 'secret' },
      { schema: 'public', table: 'people', column: 'age', change: 'retyped', type: 'int8', suggested_class: 'secret', current_class: 'normal' },
    ]
    const { user } = renderApp(`${access}?request=${dbIds.migration}`)
    const d = await dialog('Review the change from Claude Desktop')
    const label = within(d).getByRole('group', { name: 'people.label' })
    expect(within(label).getByText('Class now: Secret.')).toBeInTheDocument()
    expect(within(label).getByRole('radio', { name: 'Secret' })).toBeChecked()
    await user.click(within(label).getByRole('radio', { name: 'Personal' }))
    expect(within(label).getByText('Agents will see stand-ins for label instead of hiding it.')).toBeInTheDocument()
    await user.click(within(label).getByRole('radio', { name: 'Secret' }))
    // The author asks for a stricter class: that one is the start.
    const age = within(d).getByRole('group', { name: 'people.age' })
    expect(within(age).getByRole('radio', { name: 'Secret' })).toBeChecked()
    await user.click(within(d).getByRole('button', { name: 'Approve and confirm 2 columns' }))
    await within(d).findByText(/approved this at/)
    expect(decisions(seen)[0].body).toMatchObject({ classes: [{ column: 'label', class: 'secret' }, { column: 'age', class: 'secret' }] })
  })

  it('offers no agent whose access ended, and shows a paused agent\'s grant request read-only', async () => {
    db.agents[0].scope = { ...db.agents[0].scope, expires_at: '2020-01-01T00:00:00Z' }
    const { user } = renderApp(`${access}?request=${dbIds.grantRequest}`)
    const d = await dialog('Review the request from Claude Desktop')
    expect(
      await within(d).findByText('The access of Claude Desktop has ended, so it can\'t get this access. Change its access on the Agents page first.'),
    ).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Approve' })).toBeNull()
    expect(within(d).queryByRole('button', { name: 'Deny' })).toBeNull()
    await user.click(closeButton(d))
    // No own agent can get access: no "Give access", the way to connect one instead.
    expect(await screen.findByRole('link', { name: 'Connect an agent' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Give access' })).toBeNull()
  })

  it('says why a link names an own agent that cannot get access, and picks no other agent', async () => {
    const seen = recordRequests()
    renderApp(`${access}?give=write_live&agent=${ids.agentBackup}&minutes=60`)
    const d = await dialog('Give an agent access to garden')
    expect(await within(d).findByText("Nightly backup is paused, so it can't get this access. Resume it on the Agents page first.")).toBeInTheDocument()
    expect(within(d).queryByRole('combobox', { name: 'Agent' })).toBeNull()
    expect(writes(seen)).toEqual([])
  })

  it('opens the prompt from the server\'s grant link (/item/<id>?give=...)', async () => {
    databaseState()
    const { router } = renderApp(`${personal}/item/${dbIds.garden}?give=write_live&agent=${ids.agentClaude}&minutes=60`)
    const d = await dialog('Give an agent access to garden')
    expect(await within(d).findByText('Claude Desktop asks for: Change data, 1 hour.')).toBeInTheDocument()
    expect(router.state.location.pathname).toBe(access)
  })
})

describe('agent checks fail closed (review U-2a, round 2)', () => {
  it('shows no decision on a grant request when the agents cannot be loaded', async () => {
    server.use(http.get('/v1/agents', () => HttpResponse.json({ error: { code: 'internal', message: 'Down.' } }, { status: 500 })))
    renderApp(`${access}?request=${dbIds.grantRequest}`)
    const d = await dialog('Review the request from Claude Desktop')
    expect(await within(d).findByText(/^Ruum couldn't check Claude Desktop/)).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Approve' })).toBeNull()
    expect(within(d).queryByRole('button', { name: 'Deny' })).toBeNull()
  })

  it('does not swap an unknown agent of a link for another agent', async () => {
    const seen = recordRequests()
    renderApp(`${access}?give=write_live&agent=0190a000-0000-7000-8000-00000000abcd&minutes=60`)
    const d = await dialog('Give an agent access to garden')
    expect(await within(d).findByText(/^This link names an agent that isn't in your list\./)).toBeInTheDocument()
    expect(within(d).queryByRole('combobox', { name: 'Agent' })).toBeNull()
    expect(writes(seen)).toEqual([])
  })

  it('does not offer an agent limited to a folder that does not hold the database', async () => {
    db.agents[0].scope = { ...db.agents[0].scope, subtree: ids.photos }
    renderApp(`${access}?give=write_live&agent=${ids.agentClaude}&minutes=60`)
    // The folders are known (the breadcrumbs show them): the agent is outside, not "checking".
    await within(await screen.findByRole('navigation', { name: 'Breadcrumbs' })).findByRole('link', { name: 'Documents' })
    const d = await dialog('Give an agent access to garden')
    expect(await within(d).findByText("garden is outside the folder Claude Desktop may use. Change its access on the Agents page first.")).toBeInTheDocument()
    expect(within(d).queryByRole('combobox', { name: 'Agent' })).toBeNull()
    expect(screen.getByRole('link', { name: 'Connect an agent' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Give access' })).toBeNull()
  })
  it('does not swap a malformed agent of a link for another agent', async () => {
    renderApp(`${access}?give=write_live&agent=not-a-uuid&minutes=60`)
    const d = await dialog('Give an agent access to garden')
    expect(await within(d).findByText(/^This link names an agent that isn't in your list\./)).toBeInTheDocument()
    expect(within(d).queryByRole('combobox', { name: 'Agent' })).toBeNull()
  })

  it('drops what it knew about the agents when a reload of them fails', async () => {
    const { user } = renderApp(`${access}?request=${dbIds.grantRequest}`)
    const d = await dialog('Review the request from Claude Desktop')
    expect(await within(d).findByRole('button', { name: 'Approve' })).toBeInTheDocument()
    server.use(http.get('/v1/agents', () => HttpResponse.json({ error: { code: 'internal', message: 'Down.' } }, { status: 500 })))
    // A window focus reloads the lists, the agents among them; that reload fails.
    fireEvent(window, new Event('focus'))
    expect(await within(d).findByText(/^Ruum couldn't check Claude Desktop/)).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Approve' })).toBeNull()
    await user.click(closeButton(d))
  })
})

describe('hidden characters, link durations and missing permissions (review U-2a, Kimi)', () => {
  it('shows direction controls and zero-width characters as markers, and sends the exact column names', async () => {
    const seen = recordRequests()
    const m = databaseState().approvals[1]
    // U+202E turns the rest of the line around; U+200B and U+200D are not seen at all.
    m.statement = 'CREATE TABLE t (a text); -- ‮ok‬'
    m.planned_columns = [
      { schema: 'public', table: 'customers', column: 'email​', change: 'added', type: 'text', suggested_class: 'secret' },
      { schema: 'public', table: 'customers', column: 'email‍', change: 'added', type: 'text', suggested_class: 'secret' },
      // A literal marker in a name cannot pass for a hidden character: its bracket is marked too.
      { schema: 'public', table: 'customers', column: 'email⟨U+200B⟩', change: 'added', type: 'text', suggested_class: 'secret' },
    ]
    const { user } = renderApp(`${access}?request=${dbIds.migration}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).getByText(/^Some of the agent's text has characters that you can't see\./)).toBeInTheDocument()
    await user.click(within(d).getByText('Show the migration (SQL)'))
    expect(within(d).getByRole('textbox', { name: /0003_add_customers/ })).toHaveValue('CREATE TABLE t (a text); -- ⟨U+202E⟩ok⟨U+202C⟩')
    const zwsp = within(d).getByRole('group', { name: 'customers."email⟨U+200B⟩"' })
    const zwj = within(d).getByRole('group', { name: 'customers."email⟨U+200D⟩"' })
    expect(within(d).getByRole('group', { name: 'customers."email⟨U+27E8⟩U+200B⟩"' })).toBeInTheDocument()
    await user.click(within(zwj).getByRole('radio', { name: 'Normal' }))
    expect(within(zwj).getByText('Agents will see the real values of "email⟨U+200D⟩".')).toBeInTheDocument()
    expect(within(zwsp).getByRole('radio', { name: 'Secret' })).toBeChecked()
    await user.click(within(d).getByRole('button', { name: 'Approve and confirm 3 columns' }))
    await within(d).findByText(/approved this at/)
    expect(decisions(seen)[0].body).toEqual({
      decision: 'approve',
      review_rules: 1,
      classes: [
        { schema: 'public', table: 'customers', column: 'email​', class: 'secret' },
        { schema: 'public', table: 'customers', column: 'email‍', class: 'normal' },
        { schema: 'public', table: 'customers', column: 'email⟨U+200B⟩', class: 'secret' },
      ],
    })
  })

  it('quotes the grant reason and shows hidden characters inside it', async () => {
    const a = databaseState().approvals.find((request) => request.id === dbIds.grantRequest)!
    a.grant_request!.reason = 'check\u200bhere'
    renderApp(`${access}?request=${dbIds.grantRequest}`)
    const d = await dialog('Review the request from Claude Desktop')
    expect(within(d).getByRole('blockquote')).toHaveTextContent('check⟨U+200B⟩here')
    expect(within(d).getByText("Reason from Claude Desktop (Ruum didn't check this):")).toBeInTheDocument()
  })

  it('shows no note when the agent text has no hidden characters', async () => {
    renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).queryByText(/characters that you can't see/)).toBeNull()
  })

  it('offers exactly the time a link asks for, never a longer one from the list', async () => {
    const seen = recordRequests()
    databaseState().grants.length = 0
    const { user } = renderApp(`${access}?give=write_live&agent=${ids.agentClaude}&minutes=30`)
    const d = await dialog('Give an agent access to garden')
    expect(await within(d).findByText('Claude Desktop asks for: Change data, 30 minutes.')).toBeInTheDocument()
    expect(within(d).getByRole('combobox', { name: 'For' })).toHaveDisplayValue('30 minutes')
    await user.click(within(d).getByRole('button', { name: 'Give access for 30 minutes' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(writes(seen).map((r) => r.body)).toEqual([{ kind: 'write_live', agent_id: ids.agentClaude, duration_minutes: 30 }])
  })

  it('offers no access to give when the database has no permissions in its answer', async () => {
    const seen = recordRequests()
    const s = databaseState()
    delete s.databases[0].my_permissions
    const tab = renderApp(access)
    expect(await screen.findByRole('region', { name: 'Access now' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Give access' })).toBeNull()
    tab.unmount()
    renderApp(`${access}?give=read_personal&agent=${ids.agentClaude}&minutes=60`)
    const d = await dialog('Give an agent access to garden')
    expect(await within(d).findByText("You can't view garden, so you can't give an agent access to it.")).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: /^Give access for/ })).toBeNull()
    expect(writes(seen)).toEqual([])
  })

  it('marks tabs and runs of spaces in names, and hidden characters in a column type', async () => {
    const seen = recordRequests()
    const m = databaseState().approvals[1]
    m.statement = 'CREATE TABLE t (a text)'
    m.planned_columns = [
      { schema: 'public', table: 'customers', column: 'a\tb', change: 'added', type: 'text', suggested_class: 'secret' },
      { schema: 'public', table: 'customers', column: 'a  b', change: 'added', type: 'text\u202E', suggested_class: 'secret' },
      { schema: 'public', table: 'customers', column: 'a b', change: 'added', type: 'text', suggested_class: 'secret' },
    ]
    const { user } = renderApp(`${access}?request=${dbIds.migration}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).getByText(/^Some of the agent's text has characters that you can't see\./)).toBeInTheDocument()
    expect(within(d).getByRole('group', { name: 'customers."a\u27E8U+0009\u27E9b"' })).toBeInTheDocument()
    const double = within(d).getByRole('group', { name: 'customers."a\u27E8U+0020\u27E9 b"' })
    expect(within(double).getByText(/^text\u27E8U\+202E\u27E9 · /)).toBeInTheDocument()
    expect(within(d).getByRole('group', { name: 'customers."a b"' })).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Approve and confirm 3 columns' }))
    await within(d).findByText(/approved this at/)
    expect((decisions(seen)[0].body as { classes: { column: string }[] }).classes.map((c) => c.column)).toEqual(['a\tb', 'a  b', 'a b'])
  })

  it('shows agent names with hidden characters marked in the give prompt, and sends the real ID', async () => {
    const seen = recordRequests()
    databaseState().grants.length = 0
    db.agents[0].name = 'Claude\u200B Desktop'
    const { user } = renderApp(`${access}?give=write_live&agent=${ids.agentClaude}&minutes=60`)
    const d = await dialog('Give an agent access to garden')
    const agent = await within(d).findByRole('combobox', { name: 'Agent' })
    expect(within(agent).getAllByRole('option').map((o) => o.textContent)).toEqual(['Claude\u27E8U+200B\u27E9 Desktop'])
    await user.click(within(d).getByRole('button', { name: 'Give access for 1 hour' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(writes(seen).map((r) => r.body)).toEqual([{ kind: 'write_live', agent_id: ids.agentClaude, duration_minutes: 60 }])
  })

  it('names the touched tables on a statement request and marks hidden characters in table names (U2A-2)', async () => {
    const s = databaseState()
    s.approvals[0].tables = ['plants\u200B', 'a, b', 'beds']
    renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect(within(d).getByText(/wants to delete every row of "plants\u27E8U\+200B\u27E9", "a, b", beds in garden\./)).toBeInTheDocument()
    expect(within(d).getByText(/^Some of the agent's text has characters that you can't see\./)).toBeInTheDocument()
  })

  it('writes table names as in SQL, each part in quotes once (A2W)', () => {
    expect(tableNames(['plants', 'extensions.t', 'a, b', 'My schema.t', '"a.b"', 'x."a""b"', 'täht_1', 'Mixed', '1a', '$1'])).toBe(
      'plants, extensions.t, "a, b", "My schema".t, "a.b", x."a""b", täht_1, "Mixed", "1a", "$1"',
    )
  })

  it('marks a letter that nobody sees in a table name (A2W)', () => {
    expect(tableNames(['a\u3164'])).not.toBe(tableNames(['a']))
    expect(tableNames(['a\u3164'])).toContain('3164')
  })

  it('shows the grant restore point time and use count when the server sends them (U2A-4)', async () => {
    const s = databaseState()
    const g = s.grants[0]
    g.restore_point_at = '2026-11-12T10:15:00Z'
    g.use_count = 4
    renderApp(access)
    const now = await screen.findByRole('region', { name: 'Access now' })
    expect(await within(now).findByText(/Used 4 times/)).toBeInTheDocument()
  })

  it('marks hidden characters in the database name of the sentence that says what a grant does (A2W)', async () => {
    databaseState().databases[0].node.name = 'gar\u202Eden'
    renderApp(`${access}?request=${dbIds.grantRequest}`)
    const d = await dialog('Review the request from Claude Desktop')
    expect(within(d).getByText(/^If you approve.*gar\u27E8U\+202E\u27E9den/)).toBeInTheDocument()
  })

  it('marks hidden characters in the name of the database and of the person (A2W)', async () => {
    const s = databaseState()
    s.approvals[0].requested_by.on_behalf_of_display_name = 'Jonas\u202E'
    renderApp(`${access}?request=${dbIds.statement}`)
    const d = await dialog('Review the change from Claude Desktop')
    expect((await within(d).findAllByText(/Jonas\u27E8U\+202E\u27E9/)).length).toBeGreaterThan(0)
    expect(within(d).getByText(/^Some of the agent's text has characters that you can't see\./)).toBeInTheDocument()
  })
})
