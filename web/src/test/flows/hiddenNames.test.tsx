// Names and texts of other people show hidden and direction characters as marks; the requests send
// the names as they are.
import { screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { appIds, appState } from '../../mocks/apps'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
import { setPlatformAdmin } from '../../mocks/platform'
import { ids, personal, renderApp, team } from '../render'
import { recordRequests } from '../requests'

const RAW = 'x\u202Egnp.exe'
const SHOWN = 'x⟨U+202E⟩gnp.exe'
const node = (id: string) => db.nodes.find((n) => n.id === id)!
const noRaw = () => {
  expect(document.body.textContent).not.toContain('\u202E')
  for (const e of Array.from(document.body.querySelectorAll('[aria-label],[title]'))) {
    expect(`${e.getAttribute('aria-label')}${e.getAttribute('title')}`).not.toContain('\u202E')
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
