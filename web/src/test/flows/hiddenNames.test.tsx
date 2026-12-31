// Names and texts of other people show hidden and direction characters as marks; the requests send
// the names as they are.
import { screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { RuumApiError } from '../../api/client'
import { errorDetails } from '../../api/errors'
import { appIds, appState } from '../../mocks/apps'
import { byUser, db } from '../../mocks/db'
import { issueIds, mockIssue } from '../../mocks/issues'
import { server } from '../../mocks/node'
import { setPlatformAdmin } from '../../mocks/platform'
import { templateIds, templateState } from '../../mocks/templates'
import type { Deployment } from '../../pages/apps/api'
import { previewName } from '../../pages/apps/status'
import type { IssueStatus } from '../../pages/issues/api'
import { fieldOptionLabel, statusLabel } from '../../pages/issues/helpers'
import { shownTemplateVersion } from '../../pages/templates/api'
import { choose, dialog, ids, personal, renderApp, team } from '../render'
import { recordRequests } from '../requests'

const RAW = 'x\u202Egnp.exe'
const SHOWN = 'x⟨U+202E⟩gnp.exe'
const node = (id: string) => db.nodes.find((n) => n.id === id)!
const noRaw = () => {
  expect(document.body.textContent).not.toContain('\u202E')
  // A name marked twice shows the bracket of its first marker as a marker.
  expect(document.body.innerHTML).not.toContain('⟨U+27E8⟩')
  expect(document.title).not.toContain('\u202E')
  for (const e of Array.from(document.body.querySelectorAll('[aria-label],[title],[placeholder],[alt]'))) {
    expect(
      `${e.getAttribute('aria-label')}${e.getAttribute('title')}${e.getAttribute('placeholder')}${e.getAttribute('alt')}`,
    ).not.toContain('\u202E')
  }
}

const b64 = (o: object) => btoa(JSON.stringify(o)).replace(/=+$/, '').replace(/\+/g, '-').replace(/\//g, '_')
const request = `${b64({ alg: 'ES256' })}.${b64({ v: { client_id: ids.oauthClient, redirect_uri: 'https://claude.example/callback' } })}.sig`

describe('names with hidden characters', () => {
  it('are marked in the file list, the details and the toasts', async () => {
    node(ids.notes).name = RAW
    node(ids.documents).name = `${RAW} docs`
    const { user } = renderApp(`${personal}/files`)
    expect(await screen.findByRole('link', { name: `${SHOWN} docs` })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: `Details of ${SHOWN}` }))
    expect(await screen.findByRole('region', { name: SHOWN })).toBeInTheDocument()
    noRaw()
    await user.click(screen.getByRole('checkbox', { name: `Select ${SHOWN}` }))
    await user.click(within(screen.getByRole('region', { name: 'Selection' })).getByRole('button', { name: 'Move to trash' }))
    expect(await screen.findByText(`Moved ${SHOWN} to the trash.`)).toBeInTheDocument()
    noRaw()
  })

  it('are marked as the open folder', async () => {
    node(ids.documents).name = RAW
    renderApp(`${personal}/files/${ids.documents}`)
    expect(await screen.findByRole('heading', { name: SHOWN, level: 1 })).toBeInTheDocument()
    noRaw()
  })

  it('are marked in the share dialog', async () => {
    node(ids.notes).name = RAW
    const { user } = renderApp(`${personal}/files`)
    await user.click(await screen.findByRole('button', { name: `Details of ${SHOWN}` }))
    await user.click(within(await screen.findByRole('region', { name: SHOWN })).getByRole('button', { name: 'Share' }))
    expect(await screen.findByRole('dialog', { name: `Share ${SHOWN}` })).toBeInTheDocument()
    noRaw()
  })

  it('are marked on a share link page', async () => {
    db.signedIn = false
    node(ids.documents).name = RAW
    node(ids.plan).name = `plan\u200B.txt`
    renderApp('/s#demo-folder')
    expect(await screen.findByRole('heading', { name: SHOWN, level: 1 })).toBeInTheDocument()
    expect(await screen.findByRole('button', { name: 'Download plan⟨U+200B⟩.txt' })).toBeInTheDocument()
    noRaw()
  })

  it('are marked on the consent page, and the name goes back as it is', async () => {
    db.oauthClients[0].client_name = RAW
    db.tenants.find((m) => m.tenant.id === ids.team)!.tenant.name = `Team ${RAW}`
    const seen = recordRequests()
    const { user, assign } = renderApp(`/oauth/consent?request=${request}`)
    expect(await screen.findByRole('heading', { name: `${SHOWN} wants to connect to Ruum` })).toBeInTheDocument()
    expect(screen.getByRole('option', { name: `Team ${SHOWN}` })).toBeInTheDocument()
    await user.selectOptions(screen.getByRole('combobox', { name: 'Space' }), ids.team)
    noRaw()
    await user.click(screen.getByRole('radio', { name: /^Everywhere you have access in / }))
    await user.click(screen.getByRole('button', { name: 'Allow' }))
    await waitFor(() => expect(assign).toHaveBeenCalled())
    expect(seen.find((r) => r.path === '/v1/oauth/consent')!.body).toMatchObject({ new_agent: { name: RAW } })
  })

  it('are marked in the roles of an app and in the question, and the role goes back as it is', async () => {
    const roles = appState(appIds.app).roles
    roles[1].name = RAW
    roles[1].description = 'Can \u202Eapprove'
    roles[1].grants_roles = true
    const seen = recordRequests()
    // The mock checks the pattern of a role name; this test only looks at what the page sends.
    server.use(http.post('*/v1/apps/:id/role-grants', () => HttpResponse.json({ error: { code: 'internal', message: 'boom' } }, { status: 500 })))
    const { user } = renderApp(`${team}/apps/${appIds.app}/settings`)
    expect(await screen.findByText('Can ⟨U+202E⟩approve')).toBeInTheDocument()
    const form = screen.getByRole('form', { name: 'Give an app role' })
    await user.selectOptions(within(form).getByLabelText('Role'), `${SHOWN} (can give app roles)`)
    await user.click(within(form).getByRole('radio', { name: 'Everyone in Analytical Engines' }))
    await user.click(within(form).getByRole('button', { name: 'Give role' }))
    const d = await screen.findByRole('dialog', { name: `Give ${SHOWN}, a role that gives roles?` })
    noRaw()
    await user.click(within(d).getByRole('button', { name: 'Give role' }))
    await waitFor(() => expect(seen.find((r) => r.method === 'POST' && r.path.endsWith('/role-grants'))?.body).toMatchObject({ role: RAW }))
  })

  it('are marked in the question before an app opens to everyone', async () => {
    appState(appIds.app) // The mock adds the app node on first use.
    node(appIds.app).name = RAW
    db.tenants.find((m) => m.tenant.id === ids.team)!.tenant.name = `Team ${RAW}`
    const { user } = renderApp(`${team}/apps/${appIds.app}/settings`)
    await user.click(await screen.findByRole('radio', { name: 'Anyone on the internet' }))
    await user.click(screen.getByRole('button', { name: 'Save' }))
    const d = await screen.findByRole('dialog', { name: `Open ${SHOWN} to everyone on the internet?` })
    expect(d.textContent).not.toContain('\u202E')
  })

  it('are marked in the admin console', async () => {
    db.tenants.find((m) => m.tenant.id === ids.team)!.tenant.name = RAW
    setPlatformAdmin(true)
    renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'All spaces' })
    expect(await within(table).findByText(SHOWN)).toBeInTheDocument()
    expect(table.textContent).not.toContain('\u202E')
  })

  it('are marked in the header, account link and document.title', async () => {
    db.tenants.find((m) => m.tenant.id === ids.team)!.tenant.name = RAW
    db.user.display_name = `Ada ${RAW}`
    renderApp(`${team}/files`)
    const switcher = await screen.findByRole('button', { name: `${SHOWN} (change space)` })
    expect(switcher).toHaveAttribute('title', SHOWN)
    expect(screen.getByRole('link', { name: `Ada ${SHOWN}` })).toBeInTheDocument()
    await waitFor(() => expect(document.title).toContain(SHOWN))
    noRaw()
  })

  it('are marked for secrets in app settings, and the real secret name goes to the server', async () => {
    const s = appState(appIds.app)
    s.secrets.set(RAW, {
      name: RAW,
      kind: 'entered',
      set: true,
      preview: false,
      rotate_days: null,
      set_at: '2026-11-06T09:00:00Z',
      rotated_at: null,
    })
    const seen = recordRequests()
    // The contract checks the pattern of a secret name; this test only checks the path sent by the page.
    server.use(http.delete('*/v1/apps/:id/secrets/:name', () => new HttpResponse(null, { status: 204 })))
    const { user } = renderApp(`${team}/apps/${appIds.app}/settings`)
    expect(await screen.findByText(SHOWN)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: `Delete the value of ${SHOWN}` }))
    const d = await screen.findByRole('dialog', { name: `Delete the value of ${SHOWN}?` })
    noRaw()
    await user.click(within(d).getByRole('button', { name: 'Delete value' }))
    await waitFor(() =>
      expect(seen.some((r) => r.method === 'DELETE' && r.path.endsWith(`/secrets/${encodeURIComponent(RAW)}`))).toBe(true),
    )
  })

  it('are marked on apps list, app page, access tab, update from folder and deployment page', async () => {
    const s = appState(appIds.app)
    node(appIds.app).name = RAW
    node(appIds.site).name = `Site ${RAW}`
    s.deployments[0].label = `Preview ${RAW}`
    s.deployments[0].check = {
      passed: false,
      routes: 1,
      console_errors: 1,
      failed_requests: 0,
      server_errors: 0,
      new_issue_ids: [],
      details: [{ kind: 'console_error', route: `/r/${RAW}`, message: `Check ${RAW}` }],
    }
    s.deployments[1].bindings = [
      {
        name: `db_${RAW}`,
        kind: 'node',
        target_node_id: ids.teamSpecs,
        target_name: `Target ${RAW}`,
        role: 'view',
        api: null,
        scopes: [],
        granted_by: byUser(),
      },
    ]

    const { user } = renderApp(`${team}/apps`)
    const appLink = await screen.findByRole('link', { name: SHOWN })
    expect(screen.getByText(`/Site ${SHOWN}`)).toBeInTheDocument()
    noRaw()

    await user.click(appLink)
    expect(await screen.findByRole('heading', { name: SHOWN, level: 1 })).toBeInTheDocument()
    noRaw()

    await user.click(screen.getByRole('button', { name: 'Use another folder...' }))
    const updateDialog = await dialog(`New version of ${SHOWN} from a folder`)
    noRaw()
    await user.click(within(updateDialog).getByRole('button', { name: 'Close' }))

    await user.click(screen.getByRole('link', { name: 'Access' }))
    expect(await screen.findByText(`db_${SHOWN}`)).toBeInTheDocument()
    expect(screen.getByRole('link', { name: `Target ${SHOWN}` })).toBeInTheDocument()
    noRaw()

    await user.click(screen.getByRole('link', { name: 'Overview' }))
    await user.click(await screen.findByRole('link', { name: `Preview ${SHOWN}` }))
    expect(await screen.findByRole('heading', { name: `Preview ${SHOWN}`, level: 1 })).toBeInTheDocument()
    expect(screen.getByText(`/r/${SHOWN}`)).toBeInTheDocument()
    expect(screen.getByText(`Check ${SHOWN}`)).toBeInTheDocument()
    noRaw()
  })

  it('are marked on the invitation page and sign-in error page', async () => {
    db.invitationPreviews.set('hidden-invite', {
      state: 'pending',
      tenant_name: `Space ${RAW}`,
      tenant_kind: 'team',
      inviter_display_name: `Inviter ${RAW}`,
      role: 'guest',
      content_role: null,
      expires_at: '2026-11-20T10:00:00Z',
      email_masked: `a${RAW}@e.com`,
    })
    db.user.display_name = `Ada ${RAW}`
    renderApp('/invitations/accept?token=hidden-invite')
    expect(await screen.findByRole('heading', { name: `Inviter ${SHOWN} invited you to Space ${SHOWN}`, level: 1 })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: `Join Space ${SHOWN}` })).toBeInTheDocument()
    noRaw()
  })

  it('are marked on the sign-in page for an unknown error code', async () => {
    db.signedIn = false
    renderApp(`/signin?error=${encodeURIComponent(RAW)}`)
    expect(await screen.findByText(new RegExp(SHOWN.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')))).toBeInTheDocument()
    noRaw()
  })

  it('are marked on issues pages, while editing keeps the real values', async () => {
    const issue = mockIssue(issueIds.error)
    issue.content.title = RAW
    issue.content.body = `Body ${RAW}`
    issue.events[0].route = `/p/${RAW}`
    issue.events[0].browser = `Browser ${RAW}`
    issue.events[0].error.message = `Err ${RAW}`

    const { user } = renderApp(`${team}/issues/${issueIds.error}`)
    expect(await screen.findByRole('heading', { name: SHOWN, level: 1 })).toBeInTheDocument()
    expect(screen.getByText(`Body ${SHOWN}`)).toBeInTheDocument()
    expect(await screen.findByText(`/p/${SHOWN}`)).toBeInTheDocument()
    noRaw()

    await user.click(screen.getByRole('button', { name: 'Edit' }))
    expect(screen.getByRole('textbox', { name: 'Title' })).toHaveValue(RAW)
    expect(screen.getByRole('textbox', { name: 'Description (optional)' })).toHaveValue(`Body ${RAW}`)
  })

  it('are marked on templates and template setup pages', async () => {
    const tpl = templateState().templates.find((x) => x.id === templateIds.teamKit)!
    tpl.name = RAW
    tpl.description = `Desc ${RAW}`
    db.tenants.find((m) => m.tenant.id === ids.team)!.tenant.name = `Team ${RAW}`

    const { unmount } = renderApp(`${team}/templates`)
    expect(await screen.findByRole('heading', { name: `From Team ${SHOWN}`, level: 2 })).toBeInTheDocument()
    expect(screen.getByRole('region', { name: SHOWN })).toBeInTheDocument()
    expect(screen.getByText(`Desc ${SHOWN}`)).toBeInTheDocument()
    noRaw()
    unmount()

    const setupId = '0190a000-0000-7000-8000-000000009999'
    templateState().setups.set(setupId, {
      tenant: ids.team,
      setup: {
        id: setupId,
        template_id: `tpl-${RAW}`,
        template_version: `1.0.${RAW}`,
        project_id: ids.teamRoot,
        state: 'done',
        steps: [{ kind: 'folder', name: `Proj ${RAW}`, state: 'done', node_id: ids.teamRoot, message: `Msg ${RAW}` }],
        open_placeholders: [`role_${RAW}`],
        created_by: byUser(),
        created_at: '2026-11-06T09:00:00Z',
      },
    })
    renderApp(`${team}/templates/setups/${setupId}`)
    expect(await screen.findByRole('heading', { name: `Proj ${SHOWN} is ready to try!`, level: 1 })).toBeInTheDocument()
    expect(screen.getByText(`Msg ${SHOWN}`)).toBeInTheDocument()
    expect(screen.getByText(`Nobody is the role_${SHOWN} yet.`)).toBeInTheDocument()
    noRaw()
  })

  it('are marked at an end of a preview label too, so two labels that differ there look different', () => {
    const at = (label: string | null) => previewName({ label, created_at: '2026-11-06T09:00:00Z' } as Deployment, () => '09:00')
    expect(at('Blue')).toBe('Blue')
    expect(at('Blue\u00a0')).toBe('Blue⟨U+00A0⟩')
    expect(at('\ufeffBlue')).toBe('⟨U+FEFF⟩Blue')
    expect(at(' \u00a0')).toBe('Preview of 09:00')
    expect(at(null)).toBe('Preview of 09:00')
  })

  it('are marked in values of server lists that the page does not know, and known values stay', () => {
    expect(statusLabel('open')).toBe('Open')
    expect(statusLabel(RAW as IssueStatus)).toBe(SHOWN)
    expect(errorDetails(new RuumApiError(400, { code: RAW as 'conflict', message: '' }))).toBe(`Code: ${SHOWN} (400)`)
    expect(fieldOptionLabel('severity', 'high')).toBe('High')
    expect(fieldOptionLabel('severity', RAW)).toBeNull()
    expect(shownTemplateVersion('1.2.0')).toBe('1.2.0')
    expect(shownTemplateVersion('tpl-0190a000-0000-7000-a\u200bb')).toBe('…7000-a⟨U+200B⟩b')
  })

  it('are marked in version comparison labels and diff lines', async () => {
    server.use(
      http.get('*/v1/nodes/:id/diff', () =>
        HttpResponse.json({
          plugin: 'ruum-text',
          summary: { inserted: 0, deleted: 0, modified: 1, moved: 0 },
          changes: [
            { kind: 'modify', path: 'a/b', label: `Cell ${RAW}`, old: `Old ${RAW}`, new: `New ${RAW}`, change: `Fmt ${RAW}` },
            { kind: 'modify', path: `/data/${RAW}` },
          ],
          truncated: false,
        }),
      ),
    )
    const { user } = renderApp(`${personal}/files`)
    await user.click(await screen.findByRole('button', { name: 'Details of notes.md' }))
    await choose(user, 'More actions for notes.md', 'Versions', await screen.findByRole('region', { name: 'notes.md' }))
    const panel = await screen.findByRole('region', { name: 'Versions of notes.md' })
    await user.click((await within(panel).findAllByRole('button', { name: /^Compare version/ }))[2])
    const d = await dialog('Compare versions')
    expect(await within(d).findByText(`Cell ${SHOWN}`)).toBeInTheDocument()
    expect(d.textContent).toContain(` > data > ${SHOWN}`)
    expect(within(d).getByText(`Old ${SHOWN}`)).toBeInTheDocument()
    expect(within(d).getByText(`New ${SHOWN}`)).toBeInTheDocument()
    expect(within(d).getByText(`Fmt ${SHOWN}`)).toBeInTheDocument()
    noRaw()
  })

  it('are marked on admin, account and agent pages', async () => {
    db.tenants.find((m) => m.tenant.id === ids.team)!.tenant.name = `Team ${RAW}`
    const grace = db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!
    grace.display_name = `Grace ${RAW}`
    grace.email = `grace${RAW}@example.com`

    const adminView = renderApp(`${team}/admin/members`)
    expect(await screen.findByRole('heading', { name: `Space settings: Team ${SHOWN}` })).toBeInTheDocument()
    expect(await screen.findByText(`Grace ${SHOWN}`)).toBeInTheDocument()
    noRaw()
    adminView.unmount()

    db.user.display_name = `Ada ${RAW}`
    db.sessions[1].user_agent = `Device ${RAW}`
    db.appPasswords[0].name = `Pass ${RAW}`
    const accountView = renderApp(`${personal}/account`)
    expect(await screen.findByText(`Device ${SHOWN}`)).toBeInTheDocument()
    expect(screen.getByText(`Pass ${SHOWN}`)).toBeInTheDocument()
    noRaw()
    accountView.unmount()

    db.agentKeys[0].name = `Key ${RAW}`
    node(ids.notes).name = RAW
    renderApp(`${personal}/agents/${ids.agentClaude}`)
    expect(await screen.findByText(`Key ${SHOWN}`)).toBeInTheDocument()
    expect((await screen.findAllByRole('link', { name: SHOWN })).length).toBeGreaterThan(0)
    noRaw()
  })
})

describe('the consent page', () => {
  it('shows only the agents of the chosen space, also when they do not load', async () => {
    const { user } = renderApp(`/oauth/consent?request=${request}`)
    await screen.findByRole('heading', { name: /wants to connect to Ruum/ })
    await user.selectOptions(screen.getByRole('combobox', { name: 'Space' }), ids.personal)
    const existing = screen.getByRole('radio', { name: /existing|already/i })
    await waitFor(() => expect(existing).toBeEnabled())
    await user.click(existing)
    expect(await screen.findByRole('option', { name: /^Claude Desktop/ })).toBeInTheDocument()
    server.use(http.get('*/v1/agents', () => HttpResponse.json({ error: { code: 'internal', message: 'Down.' } }, { status: 500 })))
    await user.selectOptions(screen.getByRole('combobox', { name: 'Space' }), ids.team)
    expect(screen.queryByRole('option', { name: /^Claude Desktop/ })).not.toBeInTheDocument()
  })
})
