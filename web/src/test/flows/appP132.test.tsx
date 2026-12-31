// Flow tests for the P-132 rest (card U-4c):
// - Approvals inbox + P-126 review_url (including force rollback across migrations and column classes)
// - Traffic tiles on App Overview
// - App Logs tab (filters, Look up a person pseudonym lookup, record details, trace dialog)
// - App Access tab (live bindings, preview change notice, Give access app.yaml helper)
import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { http, HttpResponse } from 'msw'
import { addMockAppApproval, appIds, appState } from '../../mocks/apps'
import { byUser, ids } from '../../mocks/db'
import { server } from '../../mocks/node'
import { decideAppApproval, type TelemetryField } from '../../pages/apps/api'
import { REVIEW_RULES } from '../../pages/apps/changes'
import { setTenant } from '../../api/client'
import { dialog, renderApp, team } from '../render'
import { recordRequests } from '../requests'

const app = `${team}/apps/${appIds.app}`

describe('app approvals inbox and P-126 review_url (card U-4c)', () => {
  it('shows pending requests in Waiting for you and opens the approval via review_url with force warning', async () => {
    const approval = addMockAppApproval(appIds.app, {
      changes: {
        bindings_added: [],
        bindings_removed: [],
        roles_added: ['editor'],
        roles_removed: [],
        secrets_missing: ['STRIPE_KEY'],
        migrations: [{ binding: 'garden', database_id: ids.teamRoot, name: '0004_orders', status: 'pending' }],
        planned_columns: [
          { database_id: ids.teamRoot, schema: 'public', table: 'orders', column: 'customer_email', change: 'added', type: 'text', suggested_class: 'personal' },
        ],
        unconfirmed_telemetry_fields: 0,
        unconfirmed_columns: 1,
        force: true,
        force_across: [{ deployment_id: appIds.live2, database_id: ids.teamRoot, name: '0003_add_plants' }],
      },
    })

    const seen = recordRequests()
    const first = renderApp(app)

    const inbox = await screen.findByRole('region', { name: 'Waiting for you' })
    expect(within(inbox).getByText(/asks to go back to an older version of Garden planner/)).toBeInTheDocument()
    first.unmount()

    // Direct navigation to review_url (`/t/:tenantId/apps/:appId/approvals/:approvalId`).
    const direct = renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(within(d).getByText('Goes back across table changes')).toBeInTheDocument()
    expect(within(d).getByText('0003_add_plants')).toBeInTheDocument()
    expect(within(d).getByText('Missing secret values: STRIPE_KEY. Enter them in Settings before publishing.')).toBeInTheDocument()
    expect(within(d).getByText('New app role: editor')).toBeInTheDocument()
    // The class review row of design-system 4.22: legend, suggestion, and a warning when lowered.
    const col = within(d).getByRole('group', { name: 'orders.customer_email' })
    expect(within(col).getByText('text · New column')).toBeInTheDocument()
    expect(within(col).getByText('Suggested class: Personal.')).toBeInTheDocument()
    expect(within(col).queryByText(/Agents will see/)).not.toBeInTheDocument()
    await direct.user.click(within(col).getByRole('radio', { name: 'Normal' }))
    expect(within(col).getByText('Agents will see the real values of customer_email.')).toBeInTheDocument()
    await direct.user.click(within(col).getByRole('radio', { name: 'Personal' }))
    expect(within(col).queryByText(/Agents will see/)).not.toBeInTheDocument()

    // Approve sends decision and confirmed classes.
    await direct.user.click(within(d).getByRole('button', { name: 'Approve' }))
    expect(await screen.findByText('Approved. Claude Code can publish it in the next 15 minutes.')).toBeInTheDocument()
    const decision = seen.find((r) => r.method === 'POST' && r.path.endsWith(`/approvals/${approval.id}/decision`))
    expect(decision?.body).toMatchObject({
      decision: 'approve',
      classes: [{ database_id: ids.teamRoot, schema: 'public', table: 'orders', column: 'customer_email', class: 'personal' }],
    })
    direct.unmount()
  })

  it('starts with the class that a renamed column has now (T-595)', async () => {
    const approval = addMockAppApproval(appIds.app, {})
    approval.changes = {
      ...approval.changes,
      planned_columns: [
        { database_id: ids.teamRoot, schema: 'public', table: 'orders', column: 'label', change: 'renamed', type: null, suggested_class: 'personal', current_class: 'secret' },
      ],
    }
    const seen = recordRequests()
    const { user } = renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    const col = within(d).getByRole('group', { name: 'orders.label' })
    expect(within(col).getByText('Class now: Secret.')).toBeInTheDocument()
    expect(within(col).getByRole('radio', { name: 'Secret' })).toBeChecked()
    await user.click(within(d).getByRole('button', { name: 'Approve' }))
    expect(await screen.findByText('Approved. Claude Code can publish it in the next 15 minutes.')).toBeInTheDocument()
    const decision = seen.find((r) => r.method === 'POST' && r.path.endsWith(`/approvals/${approval.id}/decision`))
    expect(decision?.body).toMatchObject({ classes: [{ column: 'label', class: 'secret' }] })
  })

  it('confirms unconfirmed log fields with the suggestion, its reason and the lowering warning', async () => {
    const s = appState(appIds.app)
    s.telemetryFields.push({
      field: 'api_token',
      kind: 'log_field',
      class: 'personal',
      confirmed: false,
      suggested_class: 'secret',
      suggestion_reason: 'a credential',
      first_seen_at: null,
    })
    const approval = addMockAppApproval(appIds.app)
    approval.changes.unconfirmed_telemetry_fields = 1
    const seen = recordRequests()
    const { user } = renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    const row = await within(d).findByRole('group', { name: 'api_token' })
    expect(within(row).getByText('Suggested class: Secret. a credential')).toBeInTheDocument()
    expect(within(d).getAllByText("Suggested classes and their reasons come from the app's files. Ruum didn't check them.")).toHaveLength(1)
    expect(within(row).getByRole('radio', { name: 'Secret' })).toBeChecked()
    await user.click(within(row).getByRole('radio', { name: 'Personal' }))
    expect(within(row).getByText('Ruum will record stand-ins for api_token. People and agents with log access will see them.')).toBeInTheDocument()
    await user.click(within(row).getByRole('radio', { name: 'Normal' }))
    expect(within(row).getByText('People and agents with log access will see the real values of api_token.')).toBeInTheDocument()
    await user.click(within(row).getByRole('radio', { name: 'Secret' }))

    await user.click(within(d).getByRole('button', { name: 'Approve' }))
    await waitFor(() => expect(seen.some((r) => r.method === 'POST' && r.path.endsWith('/decision'))).toBe(true))
    const decision = seen.find((r) => r.method === 'POST' && r.path.endsWith('/decision'))
    expect(decision?.body).toMatchObject({ decision: 'approve', telemetry_fields: [{ field: 'api_token', kind: 'log_field', class: 'secret' }] })
  })

  it('says that a role gets new powers and that the runtime changes, never "Only the code is new" (WEB-1)', async () => {
    const approval = addMockAppApproval(appIds.app)
    approval.changes.roles_changed = [
      { role: 'admin', default: { from: false, to: true }, grants_roles: { from: true, to: true } },
      { role: 'member', default: { from: true, to: false }, grants_roles: { from: false, to: true } },
    ]
    approval.changes.runtime = { from: 'static', to: 'node22' }
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(within(d).getByText('admin becomes the role of everyone who can use the app.')).toBeInTheDocument()
    expect(within(d).getByText('member can give and take away every app role.')).toBeInTheDocument()
    expect(within(d).getByText('Runs as: node22, not static')).toBeInTheDocument()
    expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
  })

  it('names the internet addresses and the jobs that the request names, also after the decision (card PUBLISH-2)', async () => {
    const terms = { schedule: '0 3 * * *', path: '/tasks/clean', timeout_seconds: 60 }
    const changes = {
      ...addMockAppApproval(appIds.app).changes,
      egress: { from: null, to: { any: false, hosts: ['api.example.com'] } },
      jobs_changed: [
        { job: 'nightly', from: null, to: terms },
        { job: 'weekly', from: terms, to: null },
      ],
    }
    for (const status of ['pending', 'used'] as const) {
      const approval = addMockAppApproval(appIds.app, { status, changes })
      const { unmount } = renderApp(`${app}/approvals/${approval.id}`)
      const d = await dialog('Publish request from Claude Code')
      expect(within(d).getByText('Can reach only these internet addresses: api.example.com')).toBeInTheDocument()
      expect(within(d).getByText('New scheduled job nightly: calls /tasks/clean on the schedule 0 3 * * * (cron, UTC), for at most 60 seconds')).toBeInTheDocument()
      expect(within(d).getByText(/weekly/)).toBeInTheDocument()
      expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
      unmount()
    }
  })

  it.each(['egress', 'jobs_changed', 'apis_changed', 'secrets_added', 'secrets_removed'] as const)(
    'does not claim that nothing changes when the request does not name %s',
    async (key) => {
      const approval = addMockAppApproval(appIds.app)
      delete approval.changes[key]
      renderApp(`${app}/approvals/${approval.id}`)
      const d = await dialog('Publish request from Claude Code')
      expect(within(d).getByText(/^This request does not say whether roles/)).toBeInTheDocument()
      // The server refuses an approval of such a request, so the person reads what to do.
      expect(within(d).getByText(/deny it, then have Claude Code ask again\.$/)).toBeInTheDocument()
      expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
    },
  )

  it('names offered APIs, new secrets and the quiet untrusted mark (card APPROVER, S-14)', async () => {
    const approval = addMockAppApproval(appIds.app)
    approval.changes.apis_changed = [
      {
        api: 'orders',
        from: null,
        to: { visibility: 'external', protocol: 'http', audience: ['partners', 'users'], scopes: ['orders.read', 'orders.write'], preview_scopes: [], granted_by: 'approver' },
      },
    ]
    approval.changes.secrets_added = ['STRIPE_KEY']
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(
      within(d).getByText("Names and settings come from this version's app.yaml. Ruum didn't check them."),
    ).toBeInTheDocument()
    expect(
      within(d).getByText('Offers external API orders for partners, users (scopes: orders.read, orders.write); role approver can grant it'),
    ).toBeInTheDocument()
    expect(within(d).getByText('New secret: STRIPE_KEY')).toBeInTheDocument()
    expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
  })

  it('shows hidden-item notices with whom to ask and agent public-access block in AppApprovalDialog (backlog S-107)', async () => {
    const approval = addMockAppApproval(appIds.app)
    approval.changes.hidden = [
      { kind: 'binding', count: 2, ask: 'target_owner' },
      { kind: 'migrations', count: 1, ask: 'database_manager' },
    ]
    approval.changes.public_access = {
      first_publish: true,
      app_is_public: false,
      manifest_asks_public: true,
      opens_public: false,
      blocked_reason: 'by_agent',
      public_role: null,
      public_role_added: null,
    }
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(within(d).getByText('Access to 2 files, folders or databases you cannot view changes.')).toBeInTheDocument()
    expect(within(d).getByText('Ask the owner of that file, folder or database, or someone who manages this app.')).toBeInTheDocument()
    expect(within(d).getByText('Tables change in a database you cannot view.')).toBeInTheDocument()
    expect(within(d).getByText('Ask someone who manages that database.')).toBeInTheDocument()
    expect(within(d).getByText('app.yaml asks for anyone on the internet, but after the publish only people you share Garden planner with can use it.')).toBeInTheDocument()
    expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
  })

  it('says in AppApprovalDialog that an app that is public already opens to everyone, never that nothing changes (review of S-107)', async () => {
    const approval = addMockAppApproval(appIds.app)
    const c = approval.changes
    Object.assign(c, {
      bindings_added: [],
      bindings_removed: [],
      roles_added: [],
      roles_removed: [],
      roles_changed: [],
      runtime: null,
      source: null,
      egress: null,
      jobs_changed: [],
      apis_changed: [],
      secrets_added: [],
      secrets_removed: [],
      secrets_missing: [],
      migrations: [],
      planned_columns: [],
      hidden: [],
    })
    c.public_access = {
      first_publish: true,
      app_is_public: true,
      manifest_asks_public: false,
      opens_public: false,
      blocked_reason: null,
      public_role: 'member',
      public_role_added: null,
    }
    const first = renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(within(d).getByText('After the publish, anyone on the internet can use this app without signing in.')).toBeInTheDocument()
    expect(within(d).getByText('Visitors without an account get the role member.')).toBeInTheDocument()
    expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
    first.unmount()

    // A later publish of a public app opens nothing.
    c.public_access = { ...c.public_access, first_publish: false }
    renderApp(`${app}/approvals/${approval.id}`)
    const d2 = await dialog('Publish request from Claude Code')
    expect(within(d2).getByText(/Only the code is new/)).toBeInTheDocument()
    expect(within(d2).queryByText(/anyone on the internet can use this app/)).not.toBeInTheDocument()
  })

  it('marks hidden characters in agent, person and binding names and shows the note (WEB-7, S-106)', async () => {
    const approval = addMockAppApproval(appIds.app, {
      requested_by: {
        actor: { kind: 'agent', id: ids.agentClaude, display_name: 'Claude\u200BCode' },
        on_behalf_of: ids.ada,
        on_behalf_of_display_name: 'Ada\u200BLovelace',
      },
    })
    approval.changes.bindings_added = [
      {
        name: 'db',
        kind: 'node',
        target_node_id: ids.teamRoot,
        target_name: 'garden\u202Edb',
        role: 'edit',
        api: null,
        scopes: [],
        granted_by: approval.requested_by,
      },
    ]
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude⟨U+200B⟩Code')
    expect(within(d).getByText(/Some names here have characters that you can't see/)).toBeInTheDocument()
    expect(within(d).getByText(/Claude⟨U\+200B⟩Code \(agent of Ada⟨U\+200B⟩Lovelace\)/)).toBeInTheDocument()
    expect(within(d).getByText('New access: garden⟨U+202E⟩db, can change data')).toBeInTheDocument()
  })

  it('says when more than 100 unconfirmed log fields stay Personal (P-194)', async () => {
    const s = appState(appIds.app)
    s.telemetryFields = Array.from({ length: 105 }, (_, i) => ({
      field: `field_${String(i).padStart(3, '0')}`,
      kind: 'log_field' as const,
      class: 'personal' as const,
      confirmed: false,
      suggested_class: null,
      suggestion_reason: null,
      first_seen_at: null,
    }))
    const approval = addMockAppApproval(appIds.app)
    approval.changes.unconfirmed_telemetry_fields = 105
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(await within(d).findByText('There are more new fields than this list shows. Until a person confirms them, log fields stay Personal and metric labels are not recorded.')).toBeInTheDocument()
  })

  it('names the one unconfirmed field, and says that later fields stay Personal (W3B-1)', async () => {
    const field = (name: string, confirmed: boolean) => ({
      field: name,
      kind: 'log_field' as const,
      class: 'personal' as const,
      confirmed,
      suggested_class: null,
      suggestion_reason: null,
      first_seen_at: null,
    })
    const later = 'Log fields that appear later stay Personal until a person confirms them.'
    appState(appIds.app).telemetryFields = [field('customer_email', false), field('order_id', true)]
    const approval = addMockAppApproval(appIds.app)
    approval.changes.unconfirmed_telemetry_fields = 1
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(await within(d).findByRole('group', { name: /customer_email/ })).toBeInTheDocument()
    expect(within(d).queryByRole('group', { name: /order_id/ })).not.toBeInTheDocument()
    expect(within(d).getByText(later)).toBeInTheDocument()
  })

  const newField = (field: string, kind: TelemetryField['kind'], suggested: TelemetryField['suggested_class'] = null): TelemetryField => ({
    field,
    kind,
    class: suggested === 'secret' || field === 'password' ? 'secret' : 'personal',
    confirmed: false,
    suggested_class: suggested,
    suggestion_reason: null,
    first_seen_at: null,
  })

  it('approves with the defaults when a metric label has no suggestion: the label is left out (review 1)', async () => {
    const s = appState(appIds.app)
    s.telemetryFields = [newField('region', 'metric_label'), newField('plan', 'metric_label', 'normal'), newField('customer_email', 'log_field')]
    const approval = addMockAppApproval(appIds.app)
    const seen = recordRequests()
    const { user } = renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    const region = await within(d).findByRole('group', { name: 'region' })
    expect(within(region).getByRole('radio', { name: 'Leave out' })).toBeChecked()
    expect(within(region).queryByRole('radio', { name: 'Personal' })).not.toBeInTheDocument()
    expect(within(region).queryByRole('radio', { name: 'Secret' })).not.toBeInTheDocument()
    expect(within(within(d).getByRole('group', { name: 'plan' })).getByRole('radio', { name: 'Record (Normal)' })).toBeChecked()
    await user.click(within(d).getByRole('button', { name: 'Approve' }))
    expect(await screen.findByText(/^Approved\. Claude Code can publish it/)).toBeInTheDocument()
    const body = seen.find((r) => r.method === 'POST' && r.path.endsWith('/decision'))?.body as { telemetry_fields: unknown }
    expect(body.telemetry_fields).toEqual([
      { field: 'plan', kind: 'metric_label', class: 'normal' },
      { field: 'customer_email', kind: 'log_field', class: 'personal' },
    ])
    expect(s.telemetryFields.find((f) => f.field === 'region')?.confirmed).toBe(false)
  })

  it('records a metric label when the person chooses it, with the warning about real values', async () => {
    appState(appIds.app).telemetryFields = [newField('region', 'metric_label')]
    const approval = addMockAppApproval(appIds.app)
    const seen = recordRequests()
    const { user } = renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    const region = await within(d).findByRole('group', { name: 'region' })
    await user.click(within(region).getByRole('radio', { name: 'Record (Normal)' }))
    expect(within(region).getByText('People and agents with log access will see the real values of region.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Approve' }))
    expect(await screen.findByText(/^Approved\. Claude Code can publish it/)).toBeInTheDocument()
    expect(seen.find((r) => r.path.endsWith('/decision'))?.body).toMatchObject({ telemetry_fields: [{ field: 'region', kind: 'metric_label', class: 'normal' }] })
  })

  it.each([true, false])('keeps a name on the deny-list Secret whatever the agent suggests (review 1; the server names the classes: %s)', async (named) => {
    appState(appIds.app).telemetryFields = [newField('password', 'log_field', 'normal'), newField('password', 'metric_label', 'normal')]
    if (!named) {
      // An older server does not send `confirmable_classes`.
      server.use(
        http.get('*/v1/apps/:id/telemetry-fields', () =>
          HttpResponse.json({ items: appState(appIds.app).telemetryFields, next_cursor: null }),
        ),
      )
    }
    const approval = addMockAppApproval(appIds.app)
    const seen = recordRequests()
    const { user } = renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    const row = (await within(d).findAllByRole('group', { name: 'password' }))[0]!
    expect(within(row).getAllByRole('radio')).toHaveLength(1)
    expect(within(row).getByRole('radio', { name: 'Secret' })).toBeChecked()
    expect(within(row).getByText('Ruum always keeps a field with this name Secret.')).toBeInTheDocument()
    expect(within(d).getByText('Metric label. Ruum never records a label with this name.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Approve' }))
    expect(await screen.findByText(/^Approved\. Claude Code can publish it/)).toBeInTheDocument()
    const body = seen.find((r) => r.path.endsWith('/decision'))?.body as { telemetry_fields: unknown }
    expect(body.telemetry_fields).toEqual([{ field: 'password', kind: 'log_field', class: 'secret' }])
  })

  it('offers only Secret for a secret field when an older server does not name the classes (Kimi)', async () => {
    server.use(
      http.get('*/v1/apps/:id/telemetry-fields', () =>
        HttpResponse.json({ items: [newField('password', 'log_field', 'secret')], next_cursor: null }),
      ),
    )
    const approval = addMockAppApproval(appIds.app)
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    const row = await within(d).findByRole('group', { name: 'password' })
    expect(within(row).getAllByRole('radio')).toHaveLength(1)
    expect(within(row).getByRole('radio', { name: 'Secret' })).toBeChecked()
  })

  it('shows who can confirm log fields even when the stored count is zero', async () => {
    appState(appIds.app).perms.configure = false
    const approval = addMockAppApproval(appIds.app)
    const seen = recordRequests()
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(await within(d).findByText(/^Only someone who can manage this app can confirm new log fields\. Until then/)).toBeInTheDocument()
    expect(seen.some((r) => r.path.includes('/telemetry-fields'))).toBe(false)
  })

  it('reports the rejected class in the same place as the approval API', async () => {
    const approval = addMockAppApproval(appIds.app)
    setTenant(ids.team)
    await expect(decideAppApproval(appIds.app, approval.id, {
      decision: 'approve', review_rules: REVIEW_RULES,
      telemetry_fields: [{ field: 'password', kind: 'log_field', class: 'normal' }],
    })).rejects.toMatchObject({ status: 422, hint: undefined, details: { pointer: '/telemetry_fields/0/class' } })
    expect(approval.status).toBe('pending')
  })

  it('reads the fields of now, not the count of the request (review 2, N1)', async () => {
    const s = appState(appIds.app)
    // Three when the agent asked; a person confirmed two as Normal since.
    s.telemetryFields = [
      newField('customer_email', 'log_field'),
      { ...newField('order_id', 'log_field'), class: 'normal', confirmed: true },
      { ...newField('plant', 'log_field'), class: 'normal', confirmed: true },
    ]
    const approval = addMockAppApproval(appIds.app)
    approval.changes.unconfirmed_telemetry_fields = 3
    const first = renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(await within(d).findByRole('group', { name: 'customer_email' })).toBeInTheDocument()
    expect(within(d).queryByText(/more/)).not.toBeInTheDocument()
    first.unmount()
    // None when the agent asked; one came in since.
    approval.changes.unconfirmed_telemetry_fields = 0
    renderApp(`${app}/approvals/${approval.id}`)
    const again = await dialog('Publish request from Claude Code')
    expect(await within(again).findByRole('group', { name: 'customer_email' })).toBeInTheDocument()
  })

  it('names the review rules that this page knows, and asks for a reload when the server has others (Kimi)', async () => {
    const approval = addMockAppApproval(appIds.app)
    const seen = recordRequests()
    server.use(
      http.post('*/v1/apps/:id/approvals/:approval/decision', () =>
        HttpResponse.json(
          { error: { code: 'conflict', message: 'old page', hint: 'approval_stale', details: { reason: 'review_rules' } } },
          { status: 409 },
        ),
      ),
    )
    const { user } = renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    await user.click(within(d).getByRole('button', { name: 'Approve' }))
    expect(await within(d).findByText('Ruum was updated while this page was open. Reload the page and review the request again.')).toBeInTheDocument()
    expect(seen.find((r) => r.path.endsWith('/decision'))?.body).toEqual({ decision: 'approve', review_rules: 5 })
  })

  it('does not ask to deny an old request that is decided already (N2)', async () => {
    const approval = addMockAppApproval(appIds.app, { status: 'used' })
    delete approval.changes.apis_changed
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(within(d).getByText(/because it was made before Ruum was updated\.$/)).toBeInTheDocument()
    expect(within(d).queryByText(/deny it/)).not.toBeInTheDocument()
  })

  it('says that later log fields stay Personal also when the request names none', async () => {
    const approval = addMockAppApproval(appIds.app)
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(within(d).getByText(/^Log fields that appear later stay Personal/)).toBeInTheDocument()
  })

  it('does not claim that nothing changes when the request does not say (an older server)', async () => {
    const approval = addMockAppApproval(appIds.app)
    delete approval.changes.roles_changed
    delete approval.changes.runtime
    delete approval.changes.source
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(within(d).getByText(/^This request does not say whether roles/)).toBeInTheDocument()
    expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
  })

  it('hides Approve and Deny when the signed-in person cannot decide', async () => {
    const approval = addMockAppApproval(appIds.app, {
      requested_by: {
        actor: { kind: 'agent', id: ids.agentClaude, display_name: 'Claude Code' },
        on_behalf_of: ids.charles,
        on_behalf_of_display_name: 'Charles Babbage',
      },
    })
    appState(appIds.app).perms = { use: true, deploy: true, publish: false, read_telemetry: true, configure: false, share: false }

    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(within(d).getByText('Only Charles Babbage or people who can manage Garden planner can decide this.')).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Approve' })).not.toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Deny' })).not.toBeInTheDocument()
  })
})

describe('app traffic tiles (P-132, card U-4c)', () => {
  it('shows last 24 hours visits, errors and speed on Overview for editors', async () => {
    renderApp(app)
    expect(await screen.findByRole('heading', { name: 'Last 24 hours', level: 2 })).toBeInTheDocument()
    expect(await screen.findByText('1,240')).toBeInTheDocument()
    // The error ratio per hour, weighted by that hour's requests: (0.002 * 420 + 0.006 * 820) / 1240.
    expect(screen.getByText('0.5%')).toBeInTheDocument()
    expect(screen.getByText('300 ms')).toBeInTheDocument()
  })

  it('hides traffic tiles and makes no metrics request for a viewer', async () => {
    appState(appIds.app).perms = { use: true, deploy: false, publish: false, read_telemetry: false, configure: false, share: false }
    const seen = recordRequests()
    renderApp(app)
    expect(await screen.findByRole('heading', { name: 'Garden planner', level: 1 })).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Last 24 hours' })).not.toBeInTheDocument()
    expect(seen.some((r) => r.path.includes('/metrics'))).toBe(false)
  })
})

describe('app Logs tab (P-132, card U-4c)', () => {
  it('filters logs, looks up a person by stand-in without keeping the typed value, and opens a trace', async () => {
    const s = appState(appIds.app)
    const traceId = '4bf92f3577b34da6a3ce929d0e0e4736'
    s.logs.set(appIds.live2, [
      {
        at: new Date(Date.now() - 60_000).toISOString(),
        level: 'error',
        origin: 'backend',
        deployment_id: appIds.live2,
        template: 'order {order_id} failed for {email}',
        message: 'order 1832 failed for p_123456',
        fields: {
          order_id: 1832,
          email: { $ruum: 'pseudonym', id: 'p_123456' },
          card: { $ruum: 'hidden', class: 'secret' },
        },
        trace_id: traceId,
        route: '/checkout',
      },
    ])
    s.traces.set(traceId, {
      trace_id: traceId,
      spans: [
        {
          span_id: 'sp1',
          parent_span_id: null,
          app_id: appIds.app,
          app_name: 'Garden planner',
          name: 'POST /checkout',
          start: '2026-11-06T09:50:00.000Z',
          end: '2026-11-06T09:50:00.120Z',
          status: 'error',
          attributes: { order_id: 1832 },
          opaque: false,
        },
        {
          span_id: 'sp2',
          parent_span_id: 'sp1',
          app_id: ids.teamRoot,
          app_name: 'Billing',
          name: 'hidden',
          start: '2026-11-06T09:50:00.020Z',
          end: '2026-11-06T09:50:00.090Z',
          status: 'ok',
          attributes: {},
          opaque: true,
        },
      ],
    })

    const { user } = renderApp(`${app}/logs`)
    expect(await screen.findByText('order 1832 failed for p_123456')).toBeInTheDocument()

    // Inspect record details, hidden/stand-in chips, and open trace.
    await user.click(screen.getByRole('button', { name: 'Details' }))
    expect(await screen.findByRole('heading', { name: 'Log record details' })).toBeInTheDocument()
    expect(screen.getByText('p_123456')).toBeInTheDocument()
    expect(screen.getByText('hidden: secret')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Open trace' }))
    const traceDialog = await dialog('Request trace')
    expect(await within(traceDialog).findByText('POST /checkout')).toBeInTheDocument()
    expect(within(traceDialog).getByText('Another app (Billing)')).toBeInTheDocument()
    await user.click(within(traceDialog).getAllByRole('button', { name: 'Close' }).at(-1)!)

    // Look up a person: clears value and filters by returned stand-in.
    await user.click(screen.getByRole('button', { name: 'Look up a person' }))
    const lookup = await dialog('Look up a person')
    await user.type(within(lookup).getByLabelText('Value'), 'kati@example.com')
    await user.click(within(lookup).getByRole('button', { name: 'Find records' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(document.body.innerHTML).not.toContain('kati@example.com')
    expect(await screen.findByText(/^Showing records for p_/)).toBeInTheDocument()
  })

  it('hides Logs tab and refuses direct access without calling API when viewer lacks read_telemetry', async () => {
    appState(appIds.app).perms = { use: true, deploy: false, publish: false, read_telemetry: false, configure: false, share: false }
    const seen = recordRequests()
    renderApp(`${app}/logs`)
    expect(await screen.findByText('People who can edit Garden planner can view its logs.')).toBeInTheDocument()
    expect(seen.some((r) => r.path.includes('/logs'))).toBe(false)
  })

  it('pages past 100 telemetry fields in person lookup and disables lookup when no Personal field exists (P-194)', async () => {
    const s = appState(appIds.app)
    // 101 normal fields followed by one personal field on page 2.
    s.telemetryFields = [
      ...Array.from({ length: 101 }, (_, i) => ({
        field: `normal_${String(i).padStart(3, '0')}`,
        kind: 'log_field' as const,
        class: 'normal' as const,
        confirmed: true,
        suggested_class: null,
        suggestion_reason: null,
        first_seen_at: null,
      })),
      {
        field: 'customer_phone',
        kind: 'log_field' as const,
        class: 'personal' as const,
        confirmed: true,
        suggested_class: null,
        suggestion_reason: null,
        first_seen_at: null,
      },
    ]
    const first = renderApp(`${app}/logs`)
    await first.user.click(await screen.findByRole('button', { name: 'Look up a person' }))
    const lookup = await dialog('Look up a person')
    expect(await within(lookup).findByRole('option', { name: 'customer_phone' })).toBeInTheDocument()
    first.unmount()

    // No Personal field at all (a metric label is dropped, so it has no stand-in): says so and disables lookup instead of falling back to `email`.
    s.telemetryFields = [
      {
        field: 'order_id',
        kind: 'log_field',
        class: 'normal',
        confirmed: true,
        suggested_class: null,
        suggestion_reason: null,
        first_seen_at: null,
      },
      { field: 'region', kind: 'metric_label', class: 'personal', confirmed: false, suggested_class: null, suggestion_reason: null, first_seen_at: null },
    ]
    const second = renderApp(`${app}/logs`)
    await second.user.click(await screen.findByRole('button', { name: 'Look up a person' }))
    const emptyLookup = await dialog('Look up a person')
    expect(await within(emptyLookup).findByText('No Personal log fields are known for this app yet.')).toBeInTheDocument()
    expect(within(emptyLookup).getByRole('button', { name: 'Find records' })).toBeDisabled()
    expect(within(emptyLookup).queryByRole('option', { name: 'email' })).not.toBeInTheDocument()
  })

  it('reads at most 2,000 fields for the person lookup, only when it opens, and says when there are more', async () => {
    const seen = recordRequests()
    const s = appState(appIds.app)
    s.telemetryFields = Array.from({ length: 2001 }, (_, i) => ({
      field: `field_${String(i).padStart(4, '0')}`,
      kind: 'log_field' as const,
      class: i ? ('normal' as const) : ('personal' as const),
      confirmed: true,
      suggested_class: null,
      suggestion_reason: null,
      first_seen_at: null,
    }))
    const reads = () => seen.filter((r) => r.path.includes('/telemetry-fields')).length
    const { user } = renderApp(`${app}/logs`)
    const open = await screen.findByRole('button', { name: 'Look up a person' })
    expect(reads()).toBe(0)
    await user.click(open)
    const lookup = await dialog('Look up a person')
    expect(await within(lookup).findByText('This app has more than 2000 log fields. Only the first 2000 are in this list.')).toBeInTheDocument()
    expect(reads()).toBe(20)
  })
})

describe('app Access tab (P-132, card U-4c)', () => {
  it('names the preview that changes bindings, and asks the server for no table changes (review of S-107)', async () => {
    const s = appState(appIds.app)
    const preview = s.deployments.find((d) => d.id === appIds.preview)!
    preview.bindings = [
      { name: 'photos', kind: 'node', target_node_id: ids.teamRoot, target_name: 'Photos', role: 'view', api: null, scopes: [], granted_by: byUser() },
    ]
    preview.manifest = { ...(preview.manifest as object), bindings: { photos: { node: '../Photos', role: 'view' } } }
    const seen = recordRequests()
    renderApp(`${app}/access`)
    expect(await screen.findByRole('link', { name: 'See the preview' })).toBeInTheDocument()
    const asked = seen.filter((r) => /\/deployments\/[^/]+\/changes/.test(r.path))
    expect(asked.length).toBeGreaterThan(0)
    expect(asked.every((r) => r.path.endsWith('?skip_migrations=true'))).toBe(true)
  })

  it('lists live bindings, opens Give access snippet helper, and hides Give access for viewers', async () => {
    const s = appState(appIds.app)
    const live = s.deployments.find((d) => d.id === appIds.live2)!
    live.bindings = [
      { name: 'db', kind: 'node', target_node_id: ids.teamRoot, target_name: 'tracker', role: 'edit', api: null, scopes: [], granted_by: byUser() },
      { name: 'invoices', kind: 'api', target_node_id: ids.teamSpecs, target_name: 'Billing', role: null, api: 'orders', scopes: ['orders.read'], granted_by: byUser() },
    ]
    const { user, unmount } = renderApp(`${app}/access`)
    expect(await screen.findByRole('link', { name: 'tracker' })).toBeInTheDocument()
    expect(screen.getByText('Billing')).toBeInTheDocument()
    expect(screen.getByText(/Scopes: orders\.read/)).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Give access' }))
    const d = await dialog('Give Garden planner access')
    expect((within(d).getByLabelText('Lines for app.yaml') as HTMLTextAreaElement).value).toContain('bindings:')

    // A path with `#` or `: ` stays one quoted YAML string.
    const path = within(d).getByLabelText('Path in this space')
    await user.clear(path)
    await user.type(path, '/Projects/Garden #2: notes')
    expect((within(d).getByLabelText('Lines for app.yaml') as HTMLTextAreaElement).value).toBe(
      'bindings:\n  db:\n    node: "/Projects/Garden #2: notes"\n    role: view',
    )

    // A name that app.yaml refuses shows a field error and no lines to copy.
    const name = within(d).getByLabelText('Name in app.yaml')
    await user.clear(name)
    await user.type(name, 'My DB')
    expect(within(d).getByText('Start with a lower-case letter, then use up to 31 lower-case letters, digits or underscores.')).toBeInTheDocument()
    expect(within(d).queryByLabelText('Lines for app.yaml')).not.toBeInTheDocument()

    // API scopes are checked one by one and written quoted.
    await user.clear(name)
    await user.type(name, 'billing')
    await user.click(within(d).getByRole('radio', { name: "Another app's API" }))
    const scopes = within(d).getByLabelText('Calls it may make')
    await user.clear(scopes)
    await user.type(scopes, 'orders.read, Orders write')
    expect(within(d).getByText(/Separate scopes with commas/)).toBeInTheDocument()
    await user.clear(scopes)
    await user.type(scopes, 'orders.read, orders.write')
    expect((within(d).getByLabelText('Lines for app.yaml') as HTMLTextAreaElement).value).toContain('scopes: ["orders.read", "orders.write"]')
    unmount()

    s.perms = { use: true, deploy: false, publish: false, read_telemetry: false, configure: false, share: false }
    renderApp(`${app}/access`)
    expect(await screen.findByRole('link', { name: 'tracker' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Give access' })).not.toBeInTheDocument()
  })
})
