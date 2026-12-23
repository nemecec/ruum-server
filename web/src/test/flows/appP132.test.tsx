// Flow tests for the P-132 rest (card U-4c):
// - Approvals inbox + P-126 review_url (including force rollback across migrations and column classes)
// - Traffic tiles on App Overview
// - App Logs tab (filters, Look up a person pseudonym lookup, record details, trace dialog)
// - App Access tab (live bindings, preview change notice, Give access app.yaml helper)
import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { addMockAppApproval, appIds, appState } from '../../mocks/apps'
import { byUser, ids } from '../../mocks/db'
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
    expect(within(col).getByText('Suggested by Claude Code: Personal.')).toBeInTheDocument()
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
    expect(within(row).getByText('Suggested by Claude Code: Secret. a credential')).toBeInTheDocument()
    expect(within(row).getByRole('radio', { name: 'Secret' })).toBeChecked()
    await user.click(within(row).getByRole('radio', { name: 'Personal' }))
    expect(within(row).getByText('Agents will see stand-ins for api_token instead of hiding it.')).toBeInTheDocument()
    await user.click(within(row).getByRole('radio', { name: 'Normal' }))
    expect(within(row).getByText('Agents will see the real values of api_token.')).toBeInTheDocument()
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

  it.each([true, false])('names the internet addresses and the jobs of the version, listed with the app: %s (card PUBLISH-2)', async (listed) => {
    const s = appState(appIds.app)
    const preview = s.deployments.find((d) => d.id === appIds.preview)!
    const asked = {
      ...preview,
      id: listed ? preview.id : '0190a000-0000-7000-8000-000000000699',
      environment: listed ? preview.environment : ('live' as const),
      state: listed ? preview.state : ('superseded' as const),
      manifest: { runtime: 'node22', egress: { allow: ['api.example.com'] }, jobs: { nightly: { schedule: '0 3 * * *', path: '/tasks/clean' } } },
    }
    s.deployments = listed ? s.deployments.map((d) => (d === preview ? asked : d)) : [...s.deployments, asked]
    const approval = addMockAppApproval(appIds.app, { deployment_id: asked.id })
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(await within(d).findByText('Can reach only these internet addresses: api.example.com')).toBeInTheDocument()
    expect(within(d).getByText('New scheduled job nightly: calls /tasks/clean on the schedule 0 3 * * * (cron, UTC), for at most 60 seconds')).toBeInTheDocument()
    expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Approve' })).toBeEnabled()
  })

  it('cannot be approved while the app.yaml of the version is not read, only denied', async () => {
    const approval = addMockAppApproval(appIds.app, { deployment_id: '0190a000-0000-7000-8000-000000000698' })
    renderApp(`${app}/approvals/${approval.id}`)
    const d = await dialog('Publish request from Claude Code')
    expect(await within(d).findByRole('alert')).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Approve' })).toBeDisabled()
    expect(within(d).getByRole('button', { name: 'Deny' })).toBeEnabled()
    expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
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
})

describe('app Access tab (P-132, card U-4c)', () => {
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
