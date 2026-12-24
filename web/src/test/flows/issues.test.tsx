import { screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { appIds, appState } from '../../mocks/apps'
import { db, ids } from '../../mocks/db'
import { addMockIssue, issueIds, mockIssue } from '../../mocks/issues'
import { server } from '../../mocks/node'
import { choose, dialog, renderApp, team } from '../render'
import { recordRequests } from '../requests'

const app = `${team}/apps/${appIds.app}`

describe('issues UI (card U-4a)', () => {
  it('lists app issues, shows open count on the tab, and opens an error issue with counts and occurrences', async () => {
    const { user } = renderApp(app)
    const tab = await screen.findByRole('link', { name: 'Issues (2)' })
    await user.click(tab)

    expect(await screen.findByRole('link', { name: 'TypeError: plants is undefined' })).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Plant notes did not save' })).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Add weekly watering schedule' })).toBeInTheDocument()

    await user.click(screen.getByRole('link', { name: 'TypeError: plants is undefined' }))
    expect(await screen.findByRole('heading', { name: 'TypeError: plants is undefined', level: 1 })).toBeInTheDocument()
    expect(screen.getByText(/37 times · 12 people/)).toBeInTheDocument()
    expect(screen.getByText('src/PlantList.tsx:42')).toBeInTheDocument()

    // Accessible 24-hour trend table toggle.
    await user.click(screen.getByRole('button', { name: 'Show as table' }))
    expect(screen.getByRole('table', { name: 'Occurrences per hour in the last 24 hours' })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Hide table' }))
    expect(screen.queryByRole('table', { name: 'Occurrences per hour in the last 24 hours' })).not.toBeInTheDocument()

    // Recent occurrences (`listIssueEvents`): stand-in chip and stack frame, untrusted plain text.
    const eventsList = await screen.findByRole('list', { name: 'Last occurrences' })
    expect(within(eventsList).getByText('Firefox 133')).toBeInTheDocument()
    expect(within(eventsList).getByText('person 8f3a91')).toBeInTheDocument()
    expect(within(eventsList).getAllByText('/plants')).toHaveLength(2)
  })

  it('filters by status, source, kind, and assignee, and clears filters from the empty state', async () => {
    const { user } = renderApp(`${app}/issues`)
    await screen.findByRole('link', { name: 'TypeError: plants is undefined' })

    // Filter by status = Closed.
    await user.selectOptions(screen.getByLabelText('Status'), 'closed')
    await waitFor(() => expect(screen.queryByRole('link', { name: 'TypeError: plants is undefined' })).not.toBeInTheDocument())
    expect(screen.getByRole('link', { name: 'Add weekly watering schedule' })).toBeInTheDocument()

    // Filter by source = Found by Ruum with status = Closed -> filtered empty state.
    await user.selectOptions(screen.getByLabelText('Source'), 'monitoring')
    expect(await screen.findByText('No issues match these filters')).toBeInTheDocument()

    // Clear filters restores all issues.
    await user.click(screen.getByRole('button', { name: 'Clear filters' }))
    expect(await screen.findByRole('link', { name: 'TypeError: plants is undefined' })).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Plant notes did not save' })).toBeInTheDocument()

    // Filter by kind = Bug (client-side template filter).
    await user.selectOptions(screen.getByLabelText('Kind'), 'bug')
    expect(screen.getByRole('link', { name: 'Plant notes did not save' })).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: 'TypeError: plants is undefined' })).not.toBeInTheDocument()

    // Clear and filter by assignee = Charles Babbage.
    await user.selectOptions(screen.getByLabelText('Kind'), 'all')
    await user.selectOptions(screen.getByLabelText('Assignee'), ids.charles)
    await waitFor(() => expect(screen.queryByRole('link', { name: 'TypeError: plants is undefined' })).not.toBeInTheDocument())
    expect(screen.getByRole('link', { name: 'Add weekly watering schedule' })).toBeInTheDocument()
  })

  it('pages through issues with Load more', async () => {
    let calls = 0
    server.use(
      http.get('/v1/issues', ({ request }) => {
        calls += 1
        const cursor = new URL(request.url).searchParams.get('cursor')
        const first = mockIssue(issueIds.error)
        const second = mockIssue(issueIds.feature)
        const n1 = db.nodes.find((n) => n.id === first.nodeId)!
        const n2 = db.nodes.find((n) => n.id === second.nodeId)!
        if (!cursor) {
          return HttpResponse.json({
            items: [{ node: n1, content: first.content, counts: first.counts, report: null }],
            next_cursor: 'page-2',
          })
        }
        return HttpResponse.json({
          items: [{ node: n2, content: second.content, counts: null, report: null }],
          next_cursor: null,
        })
      }),
    )

    const { user } = renderApp(`${team}/issues`)
    expect(await screen.findByRole('link', { name: 'TypeError: plants is undefined' })).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: 'Add weekly watering schedule' })).not.toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Load more' }))
    expect(await screen.findByRole('link', { name: 'Add weekly watering schedule' })).toBeInTheDocument()
    expect(calls).toBeGreaterThanOrEqual(2)
  })

  it('switches to Board view and moves an issue between status columns using If-Match', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${app}/issues`)
    await screen.findByRole('link', { name: 'TypeError: plants is undefined' })

    await user.click(screen.getByRole('button', { name: 'Board' }))
    const openCol = await screen.findByRole('region', { name: 'Open' })
    const inProgressCol = screen.getByRole('region', { name: 'In progress' })
    const closedCol = screen.getByRole('region', { name: 'Closed' })

    // Regressed ("Back again") issue appears inside the Open column.
    expect(within(openCol).getByRole('link', { name: 'Plant notes did not save' })).toBeInTheDocument()
    expect(within(openCol).getByText('Back again')).toBeInTheDocument()
    expect(within(openCol).getByRole('link', { name: 'TypeError: plants is undefined' })).toBeInTheDocument()
    expect(within(closedCol).getByRole('link', { name: 'Add weekly watering schedule' })).toBeInTheDocument()

    // Move the error issue from Open to In progress via its card menu.
    await choose(user, 'Change status of TypeError: plants is undefined', 'Move to In progress', openCol)

    await waitFor(() => expect(within(inProgressCol).getByRole('link', { name: 'TypeError: plants is undefined' })).toBeInTheDocument())
    const patch = seen.find((r) => r.method === 'PATCH' && r.path === `/v1/issues/${issueIds.error}`)
    expect(patch).toBeDefined()
    expect(patch?.headers.get('If-Match')).toBe('"1"')
    expect(patch?.headers.get('Ruum-Tenant')).toBe(ids.team)
    expect(patch?.body).toEqual({ status: 'in_progress' })
  })

  it('creates an issue from the app Issues tab as an editor', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${app}/issues`)
    await screen.findByRole('link', { name: 'TypeError: plants is undefined' })

    await user.click(screen.getByRole('button', { name: 'New issue' }))
    const d = await dialog('New issue')
    await user.type(within(d).getByLabelText('Title'), 'Broken export button')
    await user.type(within(d).getByLabelText('Steps to reproduce'), 'Click export on the list.')
    await user.type(within(d).getByLabelText('Actual'), 'Nothing happens.')
    await user.click(within(d).getByRole('button', { name: 'Create issue' }))

    expect(await screen.findByRole('link', { name: 'Broken export button' })).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path === '/v1/issues')
    expect(post?.headers.get('Ruum-Tenant')).toBe(ids.team)
    expect(post?.body).toMatchObject({
      parent_id: appIds.site,
      template_id: 'gallery:issue-bug',
      title: 'Broken export button',
      app_id: appIds.app,
    })
  })

  it('reads only own values for tenant template fields', async () => {
    const id = crypto.randomUUID()
    server.use(http.get('*/v1/templates', () => HttpResponse.json({ items: [{
      id, kind: 'issue', source: 'tenant', name: 'Repair', description: '', version: '1', node_id: id,
      manifest: { issue: { schema: { properties: { constructor: {}, toString: {} }, required: ['constructor'] } } },
    }], next_cursor: null })))
    const { user } = renderApp(`${app}/issues`)
    await user.click(await screen.findByRole('button', { name: 'New issue' }))
    const d = await dialog('New issue')
    await within(d).findByRole('option', { name: 'Repair' })
    await user.selectOptions(within(d).getByLabelText('Kind'), id)
    const field = within(d).getByLabelText('constructor')
    expect(field).toHaveValue('')
    expect(within(d).getByLabelText('toString')).toHaveValue('')
    await user.type(within(d).getByLabelText('Title'), 'Repair request')
    await user.click(within(d).getByRole('button', { name: 'Create issue' }))
    expect(field).toHaveAttribute('aria-invalid', 'true')
  })

  it('allows a guest with comment access on a folder to file an issue without sending assignee or app_id', async () => {
    const seen = recordRequests()
    // Make Ada a guest with only `comment` access on the shared folder in the guest space.
    const drawings = db.nodes.find((n) => n.id === ids.guestDrawings)!
    drawings.my_role = 'comment'

    const { user } = renderApp(`/t/${ids.guest}/files/${ids.guestDrawings}`)
    const btn = await screen.findByRole('button', { name: 'New issue' })
    await user.click(btn)

    const d = await dialog('New issue')
    expect(within(d).getByText('You can create issues here. People who can edit set the status and assignee.')).toBeInTheDocument()
    expect(within(d).queryByLabelText('Assignee')).not.toBeInTheDocument()

    await user.selectOptions(within(d).getByLabelText('Kind'), 'gallery:issue-question')
    await user.type(within(d).getByLabelText('Title'), 'Which scale are the gears?')
    await user.type(within(d).getByLabelText('Question'), 'Are the drawings in mm or inches?')
    await user.click(within(d).getByRole('button', { name: 'Create issue' }))

    expect(await screen.findByRole('heading', { name: 'Which scale are the gears?', level: 1 })).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path === '/v1/issues')
    expect(post?.body).toEqual({
      parent_id: ids.guestDrawings,
      template_id: 'gallery:issue-question',
      title: 'Which scale are the gears?',
      fields: { question: 'Are the drawings in mm or inches?' },
    })
  })

  it('changes state, mutes, handles 412 If-Match conflicts with reload on the Issue page', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${team}/issues/${issueIds.error}`)
    expect(await screen.findByRole('heading', { name: 'TypeError: plants is undefined', level: 1 })).toBeInTheDocument()

    // Status change sends If-Match: "1" and updates revision to 2.
    await user.selectOptions(screen.getByLabelText('Status'), 'closed')
    await waitFor(() => expect(screen.getByLabelText('Status')).toHaveValue('closed'))
    expect(seen.find((r) => r.method === 'PATCH')?.headers.get('If-Match')).toBe('"1"')

    // Mute for 7 days sends muted_until with If-Match: "2".
    await choose(user, 'Mute', 'Mute for 7 days')
    expect(await screen.findByRole('button', { name: 'Unmute' })).toBeInTheDocument()
    expect(seen.filter((r) => r.method === 'PATCH')[1]?.headers.get('If-Match')).toBe('"2"')

    // Simulate a concurrent edit on the server before the next update -> 412 conflict.
    db.nodes.find((n) => n.id === issueIds.error)!.revision = 99
    await user.selectOptions(screen.getByLabelText('Status'), 'open')
    expect(
      await screen.findByText('Someone else changed this issue while you were editing. Reload it and try again.'),
    ).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Reload issue' }))
    await waitFor(() =>
      expect(screen.queryByText('Someone else changed this issue while you were editing. Reload it and try again.')).not.toBeInTheDocument(),
    )
  })

  it('hides edit controls, report attachments, and occurrences when the person only has view access', async () => {
    const seen = recordRequests()
    // Seed via first load, then narrow the folder and the report issue to view-only.
    const first = renderApp(`${team}/issues?within=${issueIds.folder}`)
    await screen.findByRole('link', { name: 'Plant notes did not save' })
    first.unmount()

    db.nodes.find((n) => n.id === issueIds.folder)!.my_role = 'view'
    db.nodes.find((n) => n.id === issueIds.report)!.my_role = 'view'

    const folderView = renderApp(`${team}/issues?within=${issueIds.folder}`)
    expect(await screen.findByRole('link', { name: 'Plant notes did not save' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'New issue' })).not.toBeInTheDocument()
    folderView.unmount()

    renderApp(`${team}/issues/${issueIds.report}`)
    expect(await screen.findByRole('heading', { name: 'Plant notes did not save', level: 1 })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Edit' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Mute' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Fix with an agent' })).not.toBeInTheDocument()
    expect(screen.queryByLabelText('Status')).not.toBeInTheDocument()
    expect(screen.queryByLabelText('Assignee')).not.toBeInTheDocument()
    // Report attachments require `edit`: never shown when API returns `report: null`.
    expect(screen.queryByRole('heading', { name: 'What the reporter sent' })).not.toBeInTheDocument()
    // Occurrences require `edit`: never calls listIssueEvents and shows the calm note.
    expect(screen.getByText('People who can edit this issue and its app see where the error happens.')).toBeInTheDocument()
    expect(seen.some((r) => r.path.includes('/events'))).toBe(false)
  })

  it('shows the calm note for occurrences when the user lacks telemetry edit access on the linked app', async () => {
    const first = renderApp(`${team}/issues/${issueIds.error}`)
    await screen.findByRole('heading', { name: 'TypeError: plants is undefined', level: 1 })
    first.unmount()

    appState(appIds.app).perms.read_telemetry = false
    renderApp(`${team}/issues/${issueIds.error}`)
    expect(
      await screen.findByText('People who can edit this issue and its app see where the error happens.'),
    ).toBeInTheDocument()
  })

  it('renders masked and hidden privacy markers without ever offering to reveal them, and preserves them on edit', async () => {
    const seen = recordRequests()
    const created = addMockIssue({
      parentId: issueIds.folder,
      content: {
        title: 'Privacy check issue',
        status: 'open',
        source: 'person',
        template_ref: { template_id: 'gallery:issue-bug', version: '1.0.0' },
        fields: {
          steps: { $ruum: 'hidden', class: 'secret' },
          expected: { $ruum: 'hidden', class: 'personal' },
          actual: { $ruum: 'pseudonym', id: 'p_9a1b2c' },
          app_version: { $ruum: 'literal', value: 'v2.1' },
        },
        body: 'Initial body',
        assignee: null,
        links: {},
        muted_until: null,
      },
    })

    const { user } = renderApp(`${team}/issues/${created.nodeId}`)
    expect(await screen.findByRole('heading', { name: 'Privacy check issue', level: 1 })).toBeInTheDocument()
    expect(screen.getByText('hidden: secret')).toBeInTheDocument()
    expect(screen.getByText('hidden: personal')).toBeInTheDocument()
    expect(screen.getByText('person 9a1b2c')).toBeInTheDocument()
    expect(screen.getByText('v2.1')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /reveal|ask to see/i })).not.toBeInTheDocument()

    // `updateIssue` replaces all fields: with a hidden or stand-in value among them, the fields
    // stay read-only and are never sent back, so the marker never overwrites the real value.
    await user.click(screen.getByRole('button', { name: 'Edit' }))
    expect(screen.getByText('Some details are hidden from you, so you can change only the title and the description here.')).toBeInTheDocument()
    expect(screen.queryByRole('textbox', { name: 'Steps to reproduce' })).not.toBeInTheDocument()
    const bodyInput = screen.getByLabelText('Description (optional)')
    await user.clear(bodyInput)
    await user.type(bodyInput, 'Updated body')
    await user.click(screen.getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(screen.getByText('Updated body')).toBeInTheDocument())
    const patch = seen.find((r) => r.method === 'PATCH' && r.path === `/v1/issues/${created.nodeId}`)
    expect(patch?.body).toEqual({ title: 'Privacy check issue', body: 'Updated body' })
    expect(mockIssue(created.nodeId).content.fields.steps).toEqual({ $ruum: 'hidden', class: 'secret' })
  })

  it('saves only the fields the person changed and shows a literal read-only, never as its unwrapped value', async () => {
    const seen = recordRequests()
    const literal = { $ruum: 'literal', value: { $ruum: 'hidden', class: 'secret' } }
    const created = addMockIssue({
      parentId: issueIds.folder,
      content: {
        title: 'Literal check issue',
        status: 'open',
        source: 'person',
        template_ref: { template_id: 'gallery:issue-bug', version: '1.0.0' },
        fields: {
          steps: 'Open it\n  then save  \n',
          actual: 'Blank',
          expected: '',
          app_version: { $ruum: 'literal', value: 'v2.1' },
          extra: literal,
        },
        body: '',
        assignee: null,
        links: {},
        muted_until: null,
      },
    })

    const { user } = renderApp(`${team}/issues/${created.nodeId}`)
    expect(await screen.findByRole('heading', { name: 'Literal check issue', level: 1 })).toBeInTheDocument()
    expect(screen.getByText('v2.1')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Edit' }))
    // A literal (or any non-string value) is shown, not offered as a text box.
    expect(screen.queryByRole('textbox', { name: 'App version' })).not.toBeInTheDocument()
    const actual = screen.getByRole('textbox', { name: 'Actual' })
    await user.clear(actual)
    await user.type(actual, '  Still blank  ')
    await user.click(screen.getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(seen.some((r) => r.method === 'PATCH')).toBe(true))
    const patch = seen.find((r) => r.method === 'PATCH' && r.path === `/v1/issues/${created.nodeId}`)
    // Untouched fields come back byte-identical (no trimming, no unwrapping, empty kept); the
    // changed field is trimmed.
    const sent = (patch?.body ?? {}) as { fields?: unknown }
    expect(sent.fields).toEqual({
      steps: 'Open it\n  then save  \n',
      actual: 'Still blank',
      expected: '',
      app_version: { $ruum: 'literal', value: 'v2.1' },
      extra: literal,
    })
  })

  it('opens an issue from Files and renders Estonian copy cleanly', async () => {
    const first = renderApp(`${team}/files/${issueIds.folder}`)
    await first.user.click(await screen.findByRole('link', { name: 'TypeError: plants is undefined' }))
    expect(await screen.findByRole('heading', { name: 'TypeError: plants is undefined', level: 1 })).toBeInTheDocument()
    first.unmount()

    // Signed-in pages follow the person's language preference (src/test/render.tsx).
    db.preferences = { locale: 'et' }
    renderApp(`${app}/issues`)
    expect(await screen.findByRole('button', { name: 'Tahvel' })).toBeInTheDocument()
    expect(await screen.findByRole('button', { name: 'Uus teema' })).toBeInTheDocument()
    const list = await screen.findByRole('list', { name: 'Teemade loend' })
    expect(within(list).getByText('Leidis Ruum')).toBeInTheDocument()
  })
})
