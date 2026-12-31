import { screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import type { Schemas } from '../../api/client'
import { setTenant } from '../../api/client'
import { newId } from '../../mocks/handlers'
import { confirmTelemetryFields, listRoleGrants } from '../../pages/apps/api'
import { MAX_OLDER_PREVIEW_PAGES, PREVIEW_LIMIT } from '../../pages/apps/useAppData'
import { addFormerAddress, appIds, appState } from '../../mocks/apps'
import { byUser, db, ids } from '../../mocks/db'
import { server } from '../../mocks/node'
import { dialog, renderApp, team } from '../render'
import { recordRequests } from '../requests'

const app = `${team}/apps/${appIds.app}`

/** A folder in the team space with these files (only names: the mock packs nothing). */
function folder(name: string, files: string[]): string {
  const root = db.nodes.find((n) => n.id === ids.teamRoot)!
  const id = crypto.randomUUID()
  db.nodes.push({ ...root, id, parent_id: ids.teamRoot, name, kind: 'folder', created_by: byUser(), updated_by: byUser() })
  for (const f of files) {
    db.nodes.push({ ...root, id: crypto.randomUUID(), parent_id: id, name: f, kind: 'file', type: 'text/plain', head_version: crypto.randomUUID(), size_bytes: 10 })
  }
  return id
}

/** New app: picks `folderName` in the folder picker, names the app and makes it. */
async function newApp(user: ReturnType<typeof renderApp>['user'], folderName: string, name: string) {
  await user.click(await screen.findByRole('button', { name: 'New app' }))
  const d = await dialog('New app')
  await user.click(await within(d).findByRole('radio', { name: folderName }))
  await user.click(await within(d).findByRole('button', { name: `Use “${folderName}”` }))
  const field = await within(d).findByLabelText('App name')
  expect(field).toHaveValue(folderName)
  await user.clear(field)
  await user.type(field, name)
  await user.click(within(d).getByRole('button', { name: 'Make the app' }))
  return d
}

describe('apps (card UI-APPS)', () => {
  it('lists the apps of a space and opens one with its status, versions and address', async () => {
    const { user } = renderApp(`${team}/apps`)
    expect(await screen.findByRole('heading', { name: 'Apps', level: 1 })).toBeInTheDocument()
    await user.click(await screen.findByRole('link', { name: 'Garden planner' }))
    expect(await screen.findByRole('heading', { name: 'Garden planner', level: 1 })).toBeInTheDocument()
    expect(within(screen.getAllByRole('status')[0]).getByText('Live')).toBeInTheDocument()
    expect(screen.getByText(/^Version 2/)).toBeInTheDocument()
    expect(screen.getByRole('textbox', { name: 'Address' })).toHaveValue('https://garden-planner.linn.ruumapps.net')
    expect(screen.getByRole('link', { name: 'Open app' })).toHaveAttribute('href', 'https://garden-planner.linn.ruumapps.net')
    // The ready preview, with Open preview and Publish.
    expect(screen.getByRole('link', { name: 'Sortable plant list' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Publish Sortable plant list' })).toBeInTheDocument()
  })

  it('opens the app page from its row in Files', async () => {
    const { user } = renderApp(`${team}/files/${appIds.site}`)
    await user.click(await screen.findByRole('link', { name: 'Garden planner' }))
    expect(await screen.findByRole('heading', { name: 'Garden planner', level: 1 })).toBeInTheDocument()
  })

  it('makes an app from a folder, follows the steps of its preview with the log, and publishes it', async () => {
    folder('Plant shop site', ['app.yaml', 'index.html'])
    const seen = recordRequests()
    const { user, router } = renderApp(`${team}/apps`)
    await newApp(user, 'Plant shop site', 'Plant shop')
    // The app goes into the folder of its files; its first preview packs that folder.
    const created = seen.find((r) => r.method === 'POST' && r.path === '/v1/apps')!
    expect(created.headers.get('Ruum-Tenant')).toBe(ids.team)
    const deploy = seen.find((r) => r.method === 'POST' && r.path.endsWith('/deployments'))!
    expect((deploy.body as { source: { kind: string } }).source.kind).toBe('folder')

    // The preview's page: its steps run, each one in turn, and the badge says when it is ready.
    expect(await screen.findByRole('heading', { name: /^Preview of / })).toBeInTheDocument()
    expect(screen.getByText('Reading files')).toBeInTheDocument()
    expect(screen.queryByText('Building')).not.toBeInTheDocument()
    expect(await screen.findByText('Ready to try', {}, { timeout: 5000 })).toBeInTheDocument()
    expect(screen.getByText('Trying it in a browser')).toBeInTheDocument()
    expect(screen.getByText('Ruum opened 3 pages in a browser: no errors.')).toBeInTheDocument()
    expect((screen.getByRole('textbox', { name: 'Preview address' }) as HTMLInputElement).value).toMatch(/^https:\/\/[a-z0-9]{8}--plant-shop\.linn\.ruumapps\.net$/)
    // The log of the steps (searchAppLogs of this deployment): folded while nothing failed (UX-4).
    const log = screen.getByRole('region', { name: 'Log of the steps' })
    expect(within(log).queryByText('uploaded 2 static files')).not.toBeInTheDocument()
    await user.click(within(log).getByRole('button', { name: 'Show log' }))
    await waitFor(() => expect(within(log).getByText('uploaded 2 static files')).toBeInTheDocument())
    expect(seen.some((r) => r.path.includes('/logs?') && r.path.includes('deployment_id='))).toBe(true)

    await user.click(screen.getByRole('button', { name: 'Publish' }))
    const d = await dialog(/^Publish Preview of .*\?$/)
    expect(await within(d).findByText('It becomes version 1, the first live version of Plant shop. People you share the app with can use it at its address.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Plant shop is live! Version 1.')).toBeInTheDocument()
    expect(await screen.findByRole('heading', { name: 'Version 1', level: 1 })).toBeInTheDocument()
    expect(screen.getByText('This version is live: people who use the app get it.')).toBeInTheDocument()
    expect(router.state.location.pathname).toMatch(/\/apps\/[0-9a-f-]+\/versions\/[0-9a-f-]+$/)
  })

  it('says on the picker step when the folder has no app.yaml, and makes no app (card UX-3)', async () => {
    folder('Notes only', ['readme.txt'])
    const { user } = renderApp(`${team}/apps`)
    await user.click(await screen.findByRole('button', { name: 'New app' }))
    const d = await dialog('New app')
    await user.click(await within(d).findByRole('radio', { name: 'Notes only' }))
    expect(await within(d).findByText('This folder has no app.yaml at its top level. Choose the folder that has it.')).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Use “Notes only”' })).toBeDisabled()
    expect(d.textContent).not.toMatch(/archive/i)
    expect(db.nodes.filter((n) => n.type === 'webapp' && n.parent_id !== appIds.site)).toHaveLength(0)
  })

  it('shows the failed step with what to do, and tries again', async () => {
    folder('Crashing site', ['app.yaml', 'crash.js'])
    const { user } = renderApp(`${team}/apps`)
    await newApp(user, 'Crashing site', 'Crasher')
    expect(await screen.findByText("Didn't start: Starting", {}, { timeout: 5000 })).toBeInTheDocument()
    // Card P-142: a plain message, and the server's message and code only under "Technical details".
    expect(screen.getByText("The app stopped before it was ready. The log below shows why. Fix the error in the code, then try again.")).toBeInTheDocument()
    expect(screen.getByText('Technical details')).toBeInTheDocument()
    expect(screen.getByText('the server ended before it was healthy (Exited, code Some(1))')).not.toBeVisible()
    expect(screen.queryByText(/Code for your agent/)).not.toBeInTheDocument()
    // A failed step unfolds the log by itself.
    await waitFor(() => expect(within(screen.getByRole('region', { name: 'Log of the steps' })).getByText('the app exited with code 1')).toBeInTheDocument())
    expect(screen.queryByRole('button', { name: 'Publish' })).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    await waitFor(() => expect(screen.getByText(/^Getting ready|Didn't start/)).toBeInTheDocument())
  })

  it('says in plain words when a node22 build finds no free build slot (card P-142)', async () => {
    folder('Busy site', ['app.yaml', 'package.json', 'busy.build'])
    const { user } = renderApp(`${team}/apps`)
    await newApp(user, 'Busy site', 'Busy shop')
    expect(await screen.findByText("There aren't enough resources for building right now. Try again in a few minutes.", {}, { timeout: 5000 })).toBeInTheDocument()
    expect(screen.getByText('Technical details')).toBeInTheDocument()
  })

  it('builds a node22 app (its build step shows)', async () => {
    folder('Node site', ['app.yaml', 'package.json', 'server.js'])
    const { user } = renderApp(`${team}/apps`)
    await newApp(user, 'Node site', 'Node shop')
    expect(await screen.findByText('Building')).toBeInTheDocument()
    expect(await screen.findByText('Ready to try', {}, { timeout: 5000 })).toBeInTheDocument()
    expect(screen.getByText('node22')).toBeInTheDocument()
  })

  it('makes a new preview from the app page and goes back to an older version', async () => {
    const { user } = renderApp(`${app}/versions`)
    await screen.findByRole('heading', { name: 'Live versions' })
    await user.click(await screen.findByRole('button', { name: 'Go back to Version 1' }))
    const d = await dialog('Go back to Version 1?')
    expect(await within(d).findByText('Version 1 becomes live again as a new version. Version 2 stays in Versions; you can publish it again later.')).toBeInTheDocument()
    expect(within(d).getByText('Nothing changes in access, roles or tables. Only the code is new.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Go back' }))
    expect(await screen.findByText('Version 1 is live again.')).toBeInTheDocument()
    // Each publish is a version: going back makes version 3, live, from version 1's files.
    expect(await screen.findByRole('link', { name: 'Version 3' })).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'New preview' }))
    const m = await dialog('Make a preview of Garden planner')
    await user.type(within(m).getByLabelText('What changed? (optional)'), 'Dark mode')
    await user.click(within(m).getByRole('button', { name: 'New preview' }))
    expect(await screen.findByRole('heading', { name: 'Dark mode', level: 1 })).toBeInTheDocument()
  })

  it('says that public apps need Ruum\'s approval, from the server\'s answer', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    await user.click(await screen.findByRole('radio', { name: 'Anyone on the internet' }))
    await user.click(screen.getByRole('button', { name: 'Save' }))
    const d = await dialog('Open Garden planner to everyone on the internet?')
    await user.click(within(d).getByRole('button', { name: 'Open to everyone' }))
    expect(
      await screen.findByText("Ruum's team must turn on apps for everyone on the internet for Analytical Engines first. Ask Ruum's support."),
    ).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'PATCH')?.body).toEqual({ access: 'public' })
  })

  it('says it before the person tries when the space shows no approval', async () => {
    const m = db.tenants.find((x) => x.tenant.id === ids.team)!
    m.tenant.app_approval = { public_apps: false, custom_domains: false } as Schemas['AppTenantApproval']
    renderApp(`${app}/settings`)
    await waitFor(() => expect(screen.getByRole('radio', { name: 'Anyone on the internet' })).toBeDisabled())
    expect(await screen.findByText("Ruum's team must turn on apps for everyone on the internet for Analytical Engines first. Ask Ruum's support.")).toBeInTheDocument()
    expect(screen.getByText("Ruum's team must turn this on for Analytical Engines first.")).toBeInTheDocument()
  })

  it('lists the app roles with their holders, gives a role and takes it away', async () => {
    const { user } = renderApp(`${app}/settings`)
    const holders = await screen.findByRole('list', { name: 'Holders of approver' })
    expect(within(holders).getByText('Charles Babbage')).toBeInTheDocument()
    expect(screen.getByText('Can approve hours.')).toBeInTheDocument()
    const form = screen.getByRole('form', { name: 'Give an app role' })
    await user.selectOptions(within(form).getByLabelText('Role'), 'approver')
    await user.type(within(form).getByLabelText('Email'), 'kathleen@example.com')
    await user.click(within(form).getByRole('button', { name: 'Give role' }))
    expect(await screen.findByText('kathleen@example.com is now approver in the app.')).toBeInTheDocument()
    await user.click(await screen.findByRole('button', { name: 'Remove approver for Charles Babbage' }))
    expect(await screen.findByText('Removed approver for Charles Babbage.')).toBeInTheDocument()
    // Secrets: names only.
    expect(screen.getByText('This app needs no secrets.')).toBeInTheDocument()
  })

  it('enters, replaces and deletes a secret value without ever showing it, and rotates a generated one (card W-4)', async () => {
    const s = appState(appIds.app)
    const live = s.deployments.find((d) => d.id === appIds.live2)!
    live.manifest = { runtime: 'static', secrets: { STRIPE_KEY: { entered: true }, SESSION_KEY: { generate: 'random-32-bytes' } } }
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    const card = (await screen.findByRole('heading', { name: 'Secrets' })).closest('section, div')! as HTMLElement
    expect(await within(card).findByText('STRIPE_KEY')).toBeInTheDocument()
    expect(within(card).getByText('SESSION_KEY')).toBeInTheDocument()
    expect(within(card).getByText('STRIPE_KEY needs a value before you publish.')).toBeInTheDocument()
    // Enter a value: a password field, sent once, then gone from the page.
    await user.click(within(card).getByRole('button', { name: 'Enter value' }))
    const field = within(card).getByLabelText('New value for STRIPE_KEY')
    expect(field).toHaveAttribute('type', 'password')
    expect(field).toHaveAttribute('autocomplete', 'off')
    await user.type(field, 'sk_test_typed')
    await user.click(within(card).getByRole('button', { name: 'Save value' }))
    expect(await screen.findByText('The value of STRIPE_KEY is saved. The app gets it at its next start, within a minute.')).toBeInTheDocument()
    const put = seen.find((r) => r.method === 'PUT' && r.path.endsWith('/secrets/STRIPE_KEY'))
    expect(put?.body).toEqual({ value: 'sk_test_typed' })
    expect(within(card).queryByLabelText('New value for STRIPE_KEY')).not.toBeInTheDocument()
    expect(document.body.innerHTML).not.toContain('sk_test_typed')
    expect(await within(card).findByRole('button', { name: 'Replace value' })).toBeInTheDocument()
    // Previews get it only when the person turns it on.
    await user.click(within(card).getByRole('checkbox', { name: 'Previews get this value too' }))
    await waitFor(() => expect(seen.some((r) => r.method === 'PUT' && JSON.stringify(r.body) === '{"preview":true}')).toBe(true))
    // Delete, after a confirmation.
    await user.click(within(card).getByRole('button', { name: 'Delete the value of STRIPE_KEY' }))
    await user.click(within(await dialog('Delete the value of STRIPE_KEY?')).getByRole('button', { name: 'Delete value' }))
    expect(await screen.findByText('The value of STRIPE_KEY is deleted.')).toBeInTheDocument()
    expect(seen.some((r) => r.method === 'DELETE' && r.path.endsWith('/secrets/STRIPE_KEY'))).toBe(true)
    // A generated secret: a new value, never one typed in.
    await user.click(within(card).getByRole('button', { name: 'Make a new value' }))
    await user.click(within(await dialog('Make a new value for SESSION_KEY?')).getByRole('button', { name: 'Make a new value' }))
    expect(await screen.findByText('SESSION_KEY has a new value.')).toBeInTheDocument()
    expect(seen.some((r) => r.method === 'POST' && r.path.endsWith('/secrets/SESSION_KEY/rotate'))).toBe(true)
  })

  it('drops a typed secret value before the request answers, saved or refused (Kimi review of W-4, finding 3)', async () => {
    const s = appState(appIds.app)
    s.deployments.find((d) => d.id === appIds.live2)!.manifest = { runtime: 'static', secrets: ['STRIPE_KEY'] }
    let release = () => {}
    let held = Promise.resolve()
    let refuse = false
    server.use(
      http.put('*/v1/apps/:id/secrets/:name', async () => {
        await held
        if (refuse) {
          return HttpResponse.json(
            { error: { code: 'conflict', message: 'the secret STRIPE_KEY changed at the same time', hint: 'secret_changed' } },
            { status: 409 },
          )
        }
        return undefined
      }),
    )
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    const card = (await screen.findByRole('heading', { name: 'Secrets' })).closest('section, div')! as HTMLElement
    for (const [typed, refused] of [
      ['sk_test_pending_ok', false],
      ['sk_test_pending_no', true],
    ] as const) {
      refuse = refused
      held = new Promise<void>((resolve) => (release = resolve))
      await user.click(await within(card).findByRole('button', { name: /^(Enter|Replace) value$/ }))
      await user.type(within(card).getByLabelText('New value for STRIPE_KEY'), typed)
      await user.click(within(card).getByRole('button', { name: 'Save value' }))
      // The request waits: the value is already gone from the input and the page.
      await waitFor(() => expect(seen.filter((r) => r.method === 'PUT' && JSON.stringify(r.body).includes(typed))).toHaveLength(1))
      expect(within(card).queryByLabelText('New value for STRIPE_KEY')).not.toBeInTheDocument()
      expect(document.body.innerHTML).not.toContain(typed)
      release()
      if (!refused) expect(await screen.findByText(/The value of STRIPE_KEY is saved/)).toBeInTheDocument()
      await waitFor(() => expect(within(card).getByRole('button', { name: /^(Enter|Replace) value$/ })).toBeEnabled())
      expect(document.body.innerHTML).not.toContain(typed)
    }
  })

  it('shows the secret names, but no controls, to a person who cannot manage the app', async () => {
    const s = appState(appIds.app)
    s.deployments.find((d) => d.id === appIds.live2)!.manifest = { runtime: 'static', secrets: ['STRIPE_KEY'] }
    s.perms = { use: true, deploy: true, publish: true, read_telemetry: true, configure: false, share: false }
    const { unmount } = renderApp(`${app}/settings`)
    expect(await screen.findByText('STRIPE_KEY')).toBeInTheDocument()
    expect(screen.getByText('No value yet')).toBeInTheDocument()
    expect(screen.getByText('Only people who manage Garden planner can enter values.')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Enter value' })).not.toBeInTheDocument()
    expect(screen.queryByRole('checkbox', { name: 'Previews get this value too' })).not.toBeInTheDocument()
    unmount()
    // A person who only uses the app: the names of the live app.yaml, no state, no request.
    s.perms = { use: true, deploy: false, publish: false, read_telemetry: false, configure: false, share: false }
    const seen = recordRequests()
    renderApp(`${app}/settings`)
    expect(await screen.findByText('STRIPE_KEY')).toBeInTheDocument()
    expect(screen.queryByText('No value yet')).not.toBeInTheDocument()
    expect(seen.some((r) => r.path.includes('/secrets'))).toBe(false)
  })

  it('says at a version whose files are gone that nobody can go back to it (card IMAGE-LIFE)', async () => {
    const old = appState(appIds.app).deployments.find((d) => d.id === appIds.live1)!
    old.reclaimed_at = '2026-12-01T10:00:00Z'
    renderApp(`${app}/versions`)
    expect(await screen.findByText('Too old to go back to')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^Go back/ })).not.toBeInTheDocument()
  })

  it('finds an open preview behind 200 ended previews and excludes a past expiry', async () => {
    const s = appState(appIds.app)
    const open = s.deployments.find((d) => d.id === appIds.preview)!
    const pastExpiry = { ...open, id: crypto.randomUUID(), label: 'Past expiry', expires_at: '2000-01-01T00:00:00Z' }
    s.deployments.unshift(pastExpiry, ...Array.from({ length: 200 }, () => ({
      ...open, id: crypto.randomUUID(), label: 'Ended', state: 'expired' as const,
    })))
    renderApp(app)
    expect(await screen.findByRole('link', { name: 'Sortable plant list' })).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: 'Past expiry' })).not.toBeInTheDocument()
  })

  it('looks for older previews only where previews are listed, and only so far', async () => {
    const s = appState(appIds.app)
    const open = s.deployments.find((d) => d.id === appIds.preview)!
    s.deployments.unshift(...Array.from({ length: PREVIEW_LIMIT * (MAX_OLDER_PREVIEW_PAGES + 1) }, () => ({
      ...open, id: crypto.randomUUID(), label: 'Ended', state: 'expired' as const,
    })))
    const reads: string[] = []
    server.use(http.get('*/v1/apps/:app/deployments', ({ request }) => {
      const query = new URL(request.url).searchParams
      if (query.get('environment') === 'preview') reads.push(query.get('cursor') ?? 'first')
      return undefined
    }))
    const settings = renderApp(`${app}/settings`)
    await screen.findByRole('link', { name: 'Settings' })
    await waitFor(() => expect(reads).toEqual(['first']))
    settings.unmount()
    reads.length = 0
    renderApp(app)
    expect(await screen.findByText('Ruum looked through the newest 1,200 previews. An older one may still be open.')).toBeInTheDocument()
    expect(reads).toHaveLength(1 + MAX_OLDER_PREVIEW_PAGES)
    expect(screen.queryByRole('link', { name: 'Sortable plant list' })).not.toBeInTheDocument()
  })

  it('requires a separate force confirmation only for the rollback hint', async () => {
    let calls = 0
    const bodies: unknown[] = []
    server.use(http.post('*/v1/apps/:app/deployments/:id/publish', async ({ request }) => {
      bodies.push(await request.clone().json())
      calls++
      if (calls > 2) return undefined
      return HttpResponse.json({ error: {
        code: 'conflict', message: 'A migration was mentioned.', hint: calls === 1 ? 'other' : 'force_rollback',
        details: { force_required: calls === 2 },
      } }, { status: 409 })
    }))
    const { user } = renderApp(`${app}/versions`)
    await user.click(await screen.findByRole('button', { name: 'Go back to Version 1' }))
    const d = await dialog('Go back to Version 1?')
    await waitFor(() => expect(within(d).getByRole('button', { name: 'Go back' })).toBeEnabled())
    await user.click(within(d).getByRole('button', { name: 'Go back' }))
    await within(d).findByRole('alert')
    expect(within(d).queryByRole('button', { name: 'Go back anyway' })).not.toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Go back' }))
    const forceBtn = await within(d).findByRole('button', { name: 'Go back anyway' })
    await waitFor(() => expect(forceBtn).toBeEnabled())
    await user.click(forceBtn)
    expect(await screen.findByText('Version 1 is live again.')).toBeInTheDocument()
    expect(bodies).toEqual([
      { force: false, summary_hash: expect.stringMatching(/^blake3:/) },
      { force: false, summary_hash: expect.stringMatching(/^blake3:/) },
      { force: true, summary_hash: expect.stringMatching(/^blake3:/) },
    ])
  })

  it('requests live versions separately from paginated preview history', async () => {
    const seen = recordRequests()
    renderApp(app)
    expect(await screen.findByText(/^Version 2/)).toBeInTheDocument()
    const lists = seen.filter((r) => r.method === 'GET' && r.path.startsWith(`/v1/apps/${appIds.app}/deployments?`))
    expect(lists.some((r) => r.path.includes('environment=live'))).toBe(true)
    expect(lists.some((r) => r.path.includes('environment=preview') && r.path.includes('limit=200'))).toBe(true)
    expect(lists.every((r) => r.path.includes('environment='))).toBe(true)
  })

  it('shows a person who only uses the app no actions and no log', async () => {
    appState(appIds.app).perms = { use: true, deploy: false, publish: false, read_telemetry: false, configure: false, share: false }
    const seen = recordRequests()
    const { user } = renderApp(app)
    expect(await screen.findByRole('heading', { name: 'Garden planner', level: 1 })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'New preview' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^Publish/ })).not.toBeInTheDocument()
    await user.click(screen.getByRole('link', { name: 'Versions' }))
    await screen.findByRole('heading', { name: 'Live versions' })
    expect(screen.queryByRole('button', { name: /^Go back/ })).not.toBeInTheDocument()
    // A version's page: no Publish, and no log section (searchAppLogs needs edit).
    await user.click(screen.getByRole('link', { name: 'Version 1' }))
    expect(await screen.findByRole('heading', { name: 'Version 1', level: 1 })).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Steps' })).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Log of the steps' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Publish' })).not.toBeInTheDocument()
    // Settings: read only, no Save and no role controls.
    await user.click(screen.getByRole('link', { name: 'Garden planner' }))
    await user.click(await screen.findByRole('link', { name: 'Settings' }))
    expect(await screen.findByRole('list', { name: 'Holders of approver' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument()
    expect(screen.queryByRole('form', { name: 'Give an app role' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^Remove/ })).not.toBeInTheDocument()
    expect(seen.some((r) => r.path.includes('/logs'))).toBe(false)
  })

  it('shows what a publish changes in access, roles and secrets before it publishes', async () => {
    const s = appState(appIds.app)
    const live = s.deployments.find((d) => d.id === appIds.live2)!
    live.manifest = { runtime: 'static', roles: { member: { description: 'Can log hours.', default: true }, approver: { description: 'Can approve hours.' } } }
    const preview = s.deployments.find((d) => d.id === appIds.preview)!
    preview.manifest = {
      runtime: 'static',
      bindings: { garden: { node: '../garden.db', role: 'edit' } },
      roles: { member: { description: 'Can log hours.', default: true }, approver: { description: 'Can approve hours.', grants_roles: true } },
      secrets: ['STRIPE_KEY'],
    }
    preview.bindings = [{ name: 'garden', kind: 'database_branch', target_node_id: appIds.site, target_name: 'garden.db', role: 'view', api: null, scopes: [], granted_by: byUser() }]
    preview.migrations = [{ binding: 'garden', database_id: appIds.site, name: '0001_favourites', status: 'applied' }]
    s.publishMigrations = [{ ...preview.migrations[0], closed_to_public: ['table public.favourites', 'routine public.count()'] }]
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog('Publish Sortable plant list?')
    const changes = await within(d).findByRole('list', { name: 'What changes' })
    expect(within(changes).getByText('New access: garden.db, can change data')).toBeInTheDocument()
    expect(within(changes).getByText('approver can give and take away every app role.')).toBeInTheDocument()
    expect(within(changes).getByText('Changes tables in garden: 0001_favourites')).toBeInTheDocument()
    expect(within(changes).getByText('New secret: STRIPE_KEY')).toBeInTheDocument()
    expect(within(changes).getAllByText('Added:').length).toBeGreaterThan(0)
    expect(within(d).getByText('Ruum opened 3 pages in a browser: no errors.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Garden planner is live! Version 3. Its database is less open now.')).toBeInTheDocument()
    // The version page names what the migration closed.
    await user.click(screen.getByRole('button', { name: 'Show details' }))
    expect(
      await screen.findByText('After migration garden/0001_favourites, only connected apps and people with access can use: table public.favourites, routine public.count().'),
    ).toBeInTheDocument()
  })

  it('names the internet addresses and the scheduled jobs at a first publish, never "Only the code is new" (card PUBLISH-2)', async () => {
    const s = appState(appIds.app)
    s.deployments = s.deployments.filter((d) => d.id === appIds.preview)
    s.liveId = null
    s.deployments[0].manifest = {
      runtime: 'node22',
      egress: { allow: ['api.example.com', '*.example.org'] },
      jobs: { nightly: { schedule: '0 3 * * *', path: '/tasks/clean' } },
    }
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog('Publish Sortable plant list?')
    const changes = await within(d).findByRole('list', { name: 'What changes' })
    expect(within(changes).getByText('Can reach only these internet addresses: *.example.org, api.example.com')).toBeInTheDocument()
    expect(within(changes).getByText('New scheduled job nightly: calls /tasks/clean on the schedule 0 3 * * * (cron, UTC), for at most 60 seconds')).toBeInTheDocument()
    expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
  })

  it('asks who can see the new columns before a version with migrations goes live (DATABASES-1)', async () => {
    const s = appState(appIds.app)
    const preview = s.deployments.find((d) => d.id === appIds.preview)!
    preview.manifest = { ...preview.manifest, migrations: { garden: 'migrations' } }
    s.newColumns = [
      { database_id: appIds.site, schema: 'public', table: 'signups', column: 'email', change: 'added', type: 'text', suggested_class: 'normal' },
    ]
    const seen = recordRequests()
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog('Publish Sortable plant list?')
    await waitFor(() => expect(within(d).getByRole('button', { name: 'Publish' })).toBeEnabled())
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    // Nothing is live yet: the server named the column, and the suggestion is only filled in.
    const col = await within(d).findByRole('group', { name: 'signups.email' })
    expect(within(col).getByRole('radio', { name: 'Normal' })).toBeChecked()
    expect(within(col).getByText('Agents will see the real values of email.')).toBeInTheDocument()
    await user.click(within(col).getByRole('radio', { name: 'Personal' }))
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Garden planner is live! Version 3.')).toBeInTheDocument()
    const bodies = seen.filter((r) => r.method === 'POST' && r.path.endsWith('/publish')).map((r) => r.body)
    expect(bodies).toMatchObject([
      { classes: [] },
      { classes: [{ database_id: appIds.site, schema: 'public', table: 'signups', column: 'email', class: 'personal' }] },
    ])
  })

  it('starts with the class that a renamed column has now, and warns before a lower one (T-595)', async () => {
    const s = appState(appIds.app)
    const preview = s.deployments.find((d) => d.id === appIds.preview)!
    preview.manifest = { ...preview.manifest, migrations: { garden: 'migrations' } }
    const column = { database_id: appIds.site, schema: 'public', table: 'signups', change: 'renamed' as const, type: null }
    s.newColumns = [
      { ...column, column: 'pin', suggested_class: null, current_class: 'secret' },
      { ...column, column: 'code', suggested_class: 'normal', current_class: 'secret' },
    ]
    const seen = recordRequests()
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog('Publish Sortable plant list?')
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    const pin = await within(d).findByRole('group', { name: 'signups.pin' })
    expect(within(pin).getByText('Class now: Secret.')).toBeInTheDocument()
    expect(within(pin).getByRole('radio', { name: 'Secret' })).toBeChecked()
    expect(within(pin).queryByText(/No suggestion|Agents will see/)).not.toBeInTheDocument()
    await user.click(within(pin).getByRole('radio', { name: 'Personal' }))
    expect(within(pin).getByText('Agents will see stand-ins for pin instead of hiding it.')).toBeInTheDocument()
    // The suggestion of the author lowers nothing by itself.
    const code = within(d).getByRole('group', { name: 'signups.code' })
    expect(within(code).getByRole('radio', { name: 'Secret' })).toBeChecked()
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Garden planner is live! Version 3.')).toBeInTheDocument()
    const bodies = seen.filter((r) => r.method === 'POST' && r.path.endsWith('/publish')).map((r) => r.body)
    expect(bodies[1]).toMatchObject({ classes: [{ column: 'pin', class: 'personal' }, { column: 'code', class: 'secret' }] })
  })

  it('keeps Publish off while the preview\'s app.yaml is not read', async () => {
    appState(appIds.app).deployments.find((d) => d.id === appIds.preview)!.manifest = null
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog('Publish Sortable plant list?')
    expect(await within(d).findByText(/^Ruum can't say yet what changes/)).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Publish' })).toBeDisabled()
  })

  it('shows offered APIs, hidden characters and the agent-preview mark in Publish (APPROVER, WEB-7, S-14)', async () => {
    const s = appState(appIds.app)
    const preview = s.deployments.find((d) => d.id === appIds.preview)!
    preview.created_by = {
      actor: { kind: 'agent', id: ids.agentClaude, display_name: 'Claude Code' },
      on_behalf_of: ids.ada,
      on_behalf_of_display_name: 'Ada Lovelace',
    }
    preview.manifest = {
      ...preview.manifest,
      apis: {
        orders: { visibility: 'external', protocol: 'http', spec: 'o.yaml', scopes: ['orders.read'], audience: ['partners'] },
      },
      roles: { 'mem\u200Bber': { description: 'Looks like member' } },
      secrets: ['STRIPE_KEY'],
    }
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog('Publish Sortable plant list?')
    // Only a name of app.yaml has one: the label and the agent's name are clean.
    expect(await within(d).findByText(/Some names here have characters that you can't see/)).toBeInTheDocument()
    expect(within(d).getByText(/mem⟨U\+200B⟩ber/)).toBeInTheDocument()
    expect(within(d).getByText("This preview was made by an agent. Ruum didn't check its code or app.yaml.")).toBeInTheDocument()
    expect(within(d).getByText('Offers external API orders for partners (scopes: orders.read)')).toBeInTheDocument()
    expect(within(d).getByText('New secret: STRIPE_KEY')).toBeInTheDocument()
  })

  it('marks the role that gives roles, and asks before it goes to everyone', async () => {
    appState(appIds.app).roles[1].grants_roles = true
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    expect(await screen.findByText('Can give app roles')).toBeInTheDocument()
    const form = screen.getByRole('form', { name: 'Give an app role' })
    await user.selectOptions(within(form).getByLabelText('Role'), 'approver (can give app roles)')
    await user.click(within(form).getByRole('radio', { name: 'Everyone in Analytical Engines' }))
    await user.click(within(form).getByRole('button', { name: 'Give role' }))
    const d = await dialog('Give approver, a role that gives roles?')
    expect(within(d).getByText('Everyone in Analytical Engines can then give and take away every app role, also for other people.')).toBeInTheDocument()
    expect(seen.some((r) => r.method === 'POST' && r.path.endsWith('/role-grants'))).toBe(false)
    await user.click(within(d).getByRole('button', { name: 'Give role' }))
    expect(await screen.findByText('Everyone in Analytical Engines is now approver in the app.')).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'POST' && r.path.endsWith('/role-grants'))?.body).toEqual({
      role: 'approver',
      grantee: { type: 'tenant_members' },
      notify: false,
    })
  })

  it('mails a person given a role by email', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    const form = await screen.findByRole('form', { name: 'Give an app role' })
    await user.type(within(form).getByLabelText('Email'), 'kathleen@example.com')
    await user.click(within(form).getByRole('button', { name: 'Give role' }))
    await screen.findByText('kathleen@example.com is now member in the app.')
    expect(seen.find((r) => r.method === 'POST' && r.path.endsWith('/role-grants'))?.body).toMatchObject({ notify: true })
  })

  it('lets a holder of the role that gives roles manage app roles without share', async () => {
    const s = appState(appIds.app)
    s.perms = { ...s.perms, share: false }
    s.roles[1].grants_roles = true
    s.grants.push({ id: crypto.randomUUID(), app_id: appIds.app, role: 'approver', grantee: { type: 'user', id: ids.ada, display_name: 'Ada Lovelace' }, granted_by: byUser(), created_at: '2026-11-06T08:30:00Z' })
    renderApp(`${app}/settings`)
    expect(await screen.findByRole('form', { name: 'Give an app role' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Remove approver for Charles Babbage' })).toBeInTheDocument()
  })

  it('gives no role controls without share or the role that gives roles', async () => {
    const s = appState(appIds.app)
    s.perms = { ...s.perms, share: false }
    renderApp(`${app}/settings`)
    expect(await screen.findByRole('list', { name: 'Holders of approver' })).toBeInTheDocument()
    expect(screen.queryByRole('form', { name: 'Give an app role' })).not.toBeInTheDocument()
  })

  it('uses server my_permissions.manage_roles even when the grant list is empty (P-133)', async () => {
    const s = appState(appIds.app)
    s.perms = { ...s.perms, share: false, manage_roles: true }
    s.grants = []
    renderApp(`${app}/settings`)
    expect(await screen.findByRole('form', { name: 'Give an app role' })).toBeInTheDocument()
  })

  it('lists live manifest roles in the public role picker by default (P-199)', async () => {
    renderApp(`${app}/settings`)
    const select = await screen.findByLabelText('Role for visitors without an account')
    const options = within(select).getAllByRole('option').map((o) => o.textContent)
    expect(options).toEqual(['No role', 'member', 'approver'])
  })

  it('lists every log field and confirms the selected class on a later page', async () => {
    const s = appState(appIds.app)
    const example = s.telemetryFields[0]
    s.telemetryFields = Array.from({ length: 100 }, (_, i) => ({ ...example, field: `field_${i}` }))
    s.telemetryFields.push({ ...example, field: 'region', kind: 'metric_label', confirmed: false, suggested_class: null })
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    const card = await screen.findByRole('region', { name: 'Log fields' })
    expect(await within(card).findByText('field_99')).toBeInTheDocument()
    expect(within(card).queryByText('region')).toBeNull()
    await user.click(within(card).getByRole('button', { name: 'Load more' }))
    const choices = await within(card).findByRole('group', { name: 'region' })
    const row = choices.closest('li')!
    expect(within(row).getByText('Awaiting confirmation')).toBeInTheDocument()
    expect(within(row).getByText('Ruum leaves this label out of the metrics.')).toBeInTheDocument()
    const confirm = within(row).getByRole('button', { name: 'Confirm region' })
    expect(confirm).toBeDisabled()
    await user.click(within(choices).getByRole('radio', { name: 'Record (Normal)' }))
    await user.click(confirm)
    expect(await within(row).findByText('Confirmed')).toBeInTheDocument()
    expect(within(row).getByText('Normal. People and agents with log access can see the value.')).toBeInTheDocument()
    expect(seen.find((r) => r.path.endsWith('/telemetry-fields/confirm'))?.body).toEqual({
      fields: [{ kind: 'metric_label', field: 'region', class: 'normal' }],
    })
  })

  it('changes the class of a confirmed field when the server takes more than one', async () => {
    const s = appState(appIds.app)
    const example = { ...s.telemetryFields[0], suggested_class: null, suggestion_reason: null }
    s.telemetryFields = [
      { ...example, field: 'phone', class: 'normal' },
      { ...example, field: 'password', class: 'secret' },
      { ...example, field: 'region', kind: 'metric_label', class: 'normal' },
      { ...example, field: 'password', kind: 'metric_label', class: 'secret', confirmed: false },
    ]
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    const card = await screen.findByRole('region', { name: 'Log fields' })
    // A name on the deny-list is only Secret and a label only Normal: nothing to change.
    await user.click(await within(card).findByRole('button', { name: 'Change phone' }))
    expect(within(card).queryByRole('button', { name: /password|region/ })).toBeNull()
    // Nobody can confirm a label on the deny-list, so it does not wait for anybody.
    expect(within(card).getByText('Metric label. Ruum never records a label with this name.')).toBeInTheDocument()
    expect(within(card).queryByText('Awaiting confirmation')).toBeNull()
    const choices = within(card).getByRole('group', { name: 'phone' })
    expect(within(choices).getByRole('radio', { name: 'Normal' })).toBeChecked()
    expect(within(choices).queryByText(/Personal until you choose/)).toBeNull()
    await user.click(within(card).getByRole('button', { name: 'Cancel' }))
    expect(within(card).queryByRole('group')).toBeNull()
    expect(seen.some((r) => r.path.endsWith('/confirm'))).toBe(false)

    await user.click(within(card).getByRole('button', { name: 'Change phone' }))
    await user.click(within(card).getByRole('radio', { name: 'Secret' }))
    await user.click(within(card).getByRole('button', { name: 'Confirm phone' }))
    const row = within(card).getByText('phone').closest('li')!
    expect(await within(row).findByText('Secret. Ruum never records the value.')).toBeInTheDocument()
    expect(within(row).queryByRole('radio')).toBeNull()
    expect(row).toContainElement(document.activeElement as HTMLElement)
    expect(seen.find((r) => r.path.endsWith('/confirm'))?.body).toEqual({ fields: [{ kind: 'log_field', field: 'phone', class: 'secret' }] })
  })

  it('warns before a confirmed Secret field becomes Personal', async () => {
    const s = appState(appIds.app)
    s.telemetryFields = [{ ...s.telemetryFields[0], field: 'note', class: 'secret', confirmed: true, suggested_class: null, suggestion_reason: null }]
    const { user } = renderApp(`${app}/settings`)
    const card = await screen.findByRole('region', { name: 'Log fields' })
    await user.click(await within(card).findByRole('button', { name: 'Change note' }))
    expect(within(card).getByRole('radio', { name: 'Secret' })).toBeChecked()
    expect(within(card).queryByText(/^Ruum will record/)).toBeNull()
    await user.click(within(card).getByRole('radio', { name: 'Personal' }))
    expect(within(card).getByText('Ruum will record stand-ins for note. People and agents with log access will see them.')).toBeInTheDocument()
    // Nothing is suggested here, so nothing comes from the app's files.
    expect(within(card).queryByText(/Ruum didn't check them/)).toBeNull()
  })

  it('does not say "Confirmed" while a stricter suggestion may be the class that counts (T-596)', async () => {
    const s = appState(appIds.app)
    const example = { ...s.telemetryFields[0], confirmed: true, suggestion_reason: null }
    s.telemetryFields = [
      { ...example, field: 'stricter', class: 'personal', suggested_class: 'personal' },
      { ...example, field: 'looser', class: 'personal', suggested_class: 'normal' },
      { ...example, field: 'plain', class: 'personal', suggested_class: null },
      { ...example, field: 'password', class: 'secret', suggested_class: 'secret' },
      { ...example, field: 'label', kind: 'metric_label', class: 'secret', suggested_class: 'secret' },
    ]
    const { user } = renderApp(`${app}/settings`)
    const card = await screen.findByRole('region', { name: 'Log fields' })
    const row = (name: string) => within(card).getByText(name, { selector: 'code' }).closest('li')!
    await within(card).findByText('stricter')
    for (const name of ['stricter', 'label']) {
      expect(within(row(name)).getByText('As suggested')).toBeInTheDocument()
      expect(within(row(name)).queryByText('Confirmed')).toBeNull()
    }
    for (const name of ['looser', 'plain', 'password']) expect(within(row(name)).getByText('Confirmed')).toBeInTheDocument()
    // A new confirmation clears the suggestion.
    await user.click(within(card).getByRole('button', { name: 'Change stricter' }))
    await user.click(within(card).getByRole('button', { name: 'Confirm stricter' }))
    expect(await within(row('stricter')).findByText('Confirmed')).toBeInTheDocument()
  })

  it("marks suggested classes and reasons as text of the app's files that Ruum did not check", async () => {
    const s = appState(appIds.app)
    const example = { ...s.telemetryFields[0], confirmed: false, class: 'personal' as const, suggested_class: 'normal' as const }
    s.telemetryFields = [
      { ...example, field: 'a', suggestion_reason: 'Ruum checked this field' },
      { ...example, field: 'b', suggestion_reason: 'no personal data' },
    ]
    const mark = "Suggested classes and their reasons come from the app's files. Ruum didn't check them."
    const first = renderApp(`${app}/settings`)
    const card = await screen.findByRole('region', { name: 'Log fields' })
    expect(await within(card).findByText('Suggested class: Normal. Ruum checked this field')).toBeInTheDocument()
    expect(within(card).getAllByText(mark)).toHaveLength(1)
    first.unmount()
    // Without the right to manage the card shows no suggestion, so no mark either.
    s.perms.configure = false
    renderApp(`${app}/settings`)
    const readOnly = await screen.findByRole('region', { name: 'Log fields' })
    expect(await within(readOnly).findByText('a')).toBeInTheDocument()
    expect(within(readOnly).queryByText(/Suggested class/)).toBeNull()
  })

  it('keeps the choice open when a confirmation fails', async () => {
    const s = appState(appIds.app)
    s.telemetryFields = [{ ...s.telemetryFields[0], confirmed: false }]
    const { user } = renderApp(`${app}/settings`)
    const card = await screen.findByRole('region', { name: 'Log fields' })
    const button = await within(card).findByRole('button', { name: 'Confirm email' })
    s.perms.configure = false
    await user.click(button)
    expect(await within(card).findByRole('alert')).toBeInTheDocument()
    expect(within(card).getByText('Awaiting confirmation')).toBeInTheDocument()
    expect(button).toBeEnabled()
  })

  it('shows editors the current visibility and skips the list for people without log access', async () => {
    const s = appState(appIds.app)
    s.perms.configure = false
    s.telemetryFields[0].confirmed = false
    const first = renderApp(`${app}/settings`)
    const card = await screen.findByRole('region', { name: 'Log fields' })
    expect(await within(card).findByText('Personal. People and agents see a stand-in in the logs.')).toBeInTheDocument()
    expect(within(card).getByText('Awaiting confirmation')).toBeInTheDocument()
    expect(within(card).getByText(/^Only someone who can manage this app can confirm new log fields\./)).toBeInTheDocument()
    expect(within(card).queryByRole('button')).toBeNull()
    first.unmount()
    s.perms.read_telemetry = false
    const seen = recordRequests()
    renderApp(`${app}/settings`)
    await screen.findByRole('heading', { name: 'App roles' })
    expect(screen.queryByRole('region', { name: 'Log fields' })).toBeNull()
    expect(seen.some((r) => r.path.includes('/telemetry-fields'))).toBe(false)
  })

  it('keeps the existing class when the server refuses confirmation', async () => {
    const s = appState(appIds.app)
    const field = { ...s.telemetryFields[0], field: 'password', class: 'secret' as const, confirmed: false }
    s.telemetryFields = [field]
    setTenant(ids.team)
    const confirmAs = (cls: Schemas['DataClass']) =>
      confirmTelemetryFields(appIds.app, [{ field: field.field, kind: field.kind, class: cls }])
    await expect(confirmAs('normal')).rejects.toMatchObject({ status: 422, details: { pointer: '/fields/0/class' } })
    s.perms.configure = false
    await expect(confirmAs('secret')).rejects.toMatchObject({ status: 403 })
    expect(s.telemetryFields).toEqual([{ ...field, class: 'secret', confirmed: false }])
  })

  it('reads every page of role grants', async () => {
    const s = appState(appIds.app)
    for (let i = 0; i < 1500; i++) {
      s.grants.push({ id: crypto.randomUUID(), app_id: appIds.app, role: 'member', grantee: { type: 'email', email: `p${i}@example.com` }, granted_by: byUser(), created_at: '2026-11-06T08:30:00Z' })
    }
    setTenant(ids.team)
    const { items, complete } = await listRoleGrants(appIds.app)
    expect(complete).toBe(true)
    expect(items).toHaveLength(1501)
    expect(items.some((g) => g.grantee.type === 'email' && g.grantee.email === 'p1499@example.com')).toBe(true)
  })
})

describe('access of app.yaml (card APP-1)', () => {
  function approve(on: boolean) {
    const m = db.tenants.find((x) => x.tenant.id === ids.team)!
    m.tenant.app_approval = { public_apps: on, custom_domains: false } as Schemas['AppTenantApproval']
  }

  function liveAsksPublic() {
    const s = appState(appIds.app)
    const live = s.deployments.find((d) => d.id === s.liveId)!
    live.manifest = { runtime: 'static', access: 'public' }
  }

  it('says that app.yaml asks for public access, and opens the app with one click', async () => {
    approve(true)
    liveAsksPublic()
    const seen = recordRequests()
    const { user } = renderApp(app)
    const text = await screen.findByText('app.yaml asks for anyone on the internet to use Garden planner, but now only people you share it with can use it.')
    await user.click(await within(text.closest('.ui-note') as HTMLElement).findByRole('button', { name: 'Open to everyone' }))
    expect(await screen.findByText('Garden planner is open to everyone on the internet.')).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'PATCH')?.body).toEqual({ access: 'public' })
    await waitFor(() => expect(screen.queryByText(/^app\.yaml asks for anyone/)).not.toBeInTheDocument())
  })

  it('says why the app cannot be public yet, with no switch, when the space is not approved', async () => {
    approve(false)
    liveAsksPublic()
    renderApp(`${app}/settings`)
    const text = await screen.findByText(/^app\.yaml asks for anyone on the internet/)
    const note = text.closest('.ui-note') as HTMLElement
    expect(await within(note).findByText("Ruum's team must turn on apps for everyone on the internet for Analytical Engines first. Ask Ruum's support.")).toBeInTheDocument()
    // No switch; only the button that hides the note (card LIM-1, P-161).
    expect(within(note).queryByRole('button', { name: 'Open to everyone' })).not.toBeInTheDocument()
    expect(within(note).getAllByRole('button').map((b) => b.textContent)).toEqual(['Hide this note'])
  })

  it('shows nothing when app.yaml asks for nothing or the app is public already', async () => {
    approve(true)
    renderApp(app)
    expect(await screen.findByRole('heading', { name: 'Garden planner', level: 1 })).toBeInTheDocument()
    expect(screen.queryByText(/^app\.yaml asks for anyone/)).not.toBeInTheDocument()
  })

  it('says at the first publish that the app opens to everyone, and the app is public after it', async () => {
    approve(true)
    const s = appState(appIds.app)
    s.deployments = s.deployments.filter((d) => d.environment === 'preview')
    s.liveId = null
    s.deployments[0].manifest = { runtime: 'static', access: 'public' }
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog(/^Publish .*\?$/)
    expect(
      await within(d).findByText(
        'It becomes version 1, the first live version of Garden planner. app.yaml asks for anyone on the internet, so anyone with the address can use it without signing in.',
      ),
    ).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Garden planner is live! Version 1.')).toBeInTheDocument()
    await waitFor(() => expect(s.settings.access).toBe('public'))
  })

  it('says at the first publish that the app stays shared when the space is not approved', async () => {
    approve(false)
    const s = appState(appIds.app)
    s.deployments = s.deployments.filter((d) => d.environment === 'preview')
    s.liveId = null
    s.deployments[0].manifest = { runtime: 'static', access: 'public' }
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog(/^Publish .*\?$/)
    expect(await within(d).findByText('app.yaml asks for anyone on the internet, but after the publish only people you share Garden planner with can use it.')).toBeInTheDocument()
    expect(within(d).getByText('It becomes version 1, the first live version of Garden planner. People you share the app with can use it at its address.')).toBeInTheDocument()
  })

  it("says at the first publish that an agent's preview keeps the app shared, and it stays shared (review, item 1)", async () => {
    approve(true)
    const s = appState(appIds.app)
    s.deployments = s.deployments.filter((d) => d.environment === 'preview')
    s.liveId = null
    s.deployments[0].manifest = { runtime: 'static', access: 'public' }
    s.deployments[0].created_by = { actor: { kind: 'agent', id: ids.ada, display_name: 'Claude' }, on_behalf_of: ids.ada }
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog(/^Publish .*\?$/)
    expect(await within(d).findByText('app.yaml asks for anyone on the internet, but after the publish only people you share Garden planner with can use it.')).toBeInTheDocument()
    expect(within(d).getByText('An agent made this preview or wrote its app.yaml, or Ruum cannot tell who wrote it, so app.yaml does not open the app to everyone. You can do that in Settings after the publish.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Garden planner is live! Version 1.')).toBeInTheDocument()
    expect(s.settings.access).not.toBe('public')
  })

  it("says at the first publish that app.yaml an agent wrote keeps the app shared, also in a person's preview (Kimi re-check)", async () => {
    approve(true)
    const s = appState(appIds.app)
    s.deployments = s.deployments.filter((d) => d.environment === 'preview')
    s.liveId = null
    s.deployments[0].manifest = { runtime: 'static', access: 'public' }
    // A person restored the version of app.yaml that an agent wrote: still the agent's text.
    const agents = db.versions.find((v) => v.id === appIds.version1 && v.node_id === appIds.siteYaml)!
    const agentVersion = { ...agents, id: newId(), actor: { kind: 'agent' as const, id: ids.agentClaude, display_name: 'Claude Desktop' }, on_behalf_of: ids.ada }
    const restored = { ...agents, id: newId(), restored_from: agentVersion.id }
    db.versions.push(agentVersion, restored)
    s.deployments[0].source.files = [{ node_id: appIds.siteYaml, version_id: restored.id, path: 'app.yaml' }]
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog(/^Publish .*\?$/)
    expect(await within(d).findByText(/^An agent made this preview or wrote its app\.yaml/)).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Garden planner is live! Version 1.')).toBeInTheDocument()
    expect(s.settings.access).not.toBe('public')
  })

  it('promises no outcome and keeps Publish off while the summary cannot be read (Kimi review, finding 1)', async () => {
    approve(true)
    const s = appState(appIds.app)
    s.deployments = s.deployments.filter((d) => d.environment === 'preview')
    s.liveId = null
    s.deployments[0].manifest = { runtime: 'static', access: 'public' }
    const { user } = renderApp(app)
    const publishButton = await screen.findByRole('button', { name: 'Publish Sortable plant list' })
    // The server summary fails when the dialog opens.
    server.use(http.get('*/v1/apps/:id/deployments/:dep/changes', () => HttpResponse.json({ error: { code: 'internal', message: 'boom' } }, { status: 500 })))
    await user.click(publishButton)
    const d = await dialog(/^Publish .*\?$/)
    await waitFor(() => expect(within(d).getByRole('button', { name: 'Publish' })).toBeDisabled())
    expect(await within(d).findByRole('button', { name: 'Try again' })).toBeInTheDocument()
    expect(within(d).getByText('Could not work out what this version changes. Try again.')).toBeInTheDocument()
    expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
    expect(within(d).queryByText(/app\.yaml asks for anyone/)).not.toBeInTheDocument()
    // A retry that reads the summary turns Publish on, with the outcome.
    server.resetHandlers()
    await user.click(within(d).getByRole('button', { name: 'Try again' }))
    await waitFor(() => expect(within(d).getByRole('button', { name: 'Publish' })).toBeEnabled())
    expect(within(d).getByText(/app\.yaml asks for anyone on the internet, so anyone with the address/)).toBeInTheDocument()
  })

  it('says at the first publish that the app stays shared for a guest of a personal space (Kimi re-check)', async () => {
    approve(true)
    const m = db.tenants.find((x) => x.tenant.id === ids.team)!
    m.tenant.kind = 'personal'
    m.role = 'guest'
    const s = appState(appIds.app)
    s.deployments = s.deployments.filter((d) => d.environment === 'preview')
    s.liveId = null
    s.deployments[0].manifest = { runtime: 'static', access: 'public' }
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog(/^Publish .*\?$/)
    expect(await within(d).findByText('app.yaml asks for anyone on the internet, but after the publish only people you share Garden planner with can use it.')).toBeInTheDocument()
    expect(within(d).getByText('Only owners and admins of Analytical Engines can open an app to everyone on the internet.')).toBeInTheDocument()
  })

  it('offers no switch to a person who is not an owner or admin, also in a personal space (Kimi review, finding 2)', async () => {
    approve(true)
    liveAsksPublic()
    const m = db.tenants.find((x) => x.tenant.id === ids.team)!
    m.tenant.kind = 'personal'
    m.role = 'guest'
    renderApp(app)
    const text = await screen.findByText(/^app\.yaml asks for anyone on the internet/)
    const note = text.closest('.ui-note') as HTMLElement
    expect(await within(note).findByText('Only owners and admins of Analytical Engines can open an app to everyone on the internet.')).toBeInTheDocument()
    // No switch; only the button that hides the note (card LIM-1, P-161).
    expect(within(note).queryByRole('button', { name: 'Open to everyone' })).not.toBeInTheDocument()
    expect(within(note).getAllByRole('button').map((b) => b.textContent)).toEqual(['Hide this note'])
  })

  it('shows the note only to people who can change the settings (card LIM-1, P-161)', async () => {
    approve(true)
    liveAsksPublic()
    const s = appState(appIds.app)
    s.perms = { ...s.perms, configure: false }
    renderApp(`${app}/settings`)
    expect(await screen.findByRole('heading', { name: 'Garden planner', level: 1 })).toBeInTheDocument()
    expect(await screen.findByRole('heading', { name: 'Who can use it' })).toBeInTheDocument()
    expect(screen.queryByText(/^app\.yaml asks for anyone/)).not.toBeInTheDocument()
  })

  it('hides the note per app until a new live version asks again (card LIM-1, P-161)', async () => {
    approve(true)
    liveAsksPublic()
    const first = renderApp(app)
    const text = await screen.findByText(/^app\.yaml asks for anyone on the internet/)
    await first.user.click(within(text.closest('.ui-note') as HTMLElement).getByRole('button', { name: 'Hide this note' }))
    await waitFor(() => expect(screen.queryByText(/^app\.yaml asks for anyone/)).not.toBeInTheDocument())
    first.unmount()
    // It stays hidden on the next visit, also on Settings. The browser keeps it per user and app.
    const second = renderApp(`${app}/settings`)
    expect(await screen.findByRole('heading', { name: 'Who can use it' })).toBeInTheDocument()
    expect(screen.queryByText(/^app\.yaml asks for anyone/)).not.toBeInTheDocument()
    second.unmount()
    expect(Object.keys(localStorage).filter((k) => k.startsWith('ruum.apps.manifestAccessNote.'))).toEqual([
      expect.stringContaining(appIds.app),
    ])
    // A new live version whose app.yaml asks again shows it again.
    const s = appState(appIds.app)
    const live = s.deployments.find((d) => d.id === s.liveId)!
    const next = { ...live, id: newId(), manifest: { runtime: 'static', access: 'public' } }
    s.deployments.unshift(next)
    s.liveId = next.id
    renderApp(app)
    expect(await screen.findAllByText(/^app\.yaml asks for anyone on the internet/)).not.toHaveLength(0)
  })
})

describe('former app addresses (card ADDR-1)', () => {
  it('warns that a deleted app used the address, and reuses it only after the confirm', async () => {
    folder('Plant shop site', ['app.yaml', 'index.html'])
    addFormerAddress(ids.team, 'plant-shop', 'Old plant shop')
    const seen = recordRequests()
    const { user } = renderApp(`${team}/apps`)
    const d = await newApp(user, 'Plant shop site', 'Plant shop')
    expect(await within(d).findByText('This address was used by Old plant shop. Old links and bookmarks will open the new app.')).toBeInTheDocument()
    expect(within(d).getByText(/what the old app stored in visitors' browsers/)).toBeInTheDocument()
    // Nothing was made yet, and the plain submit waits for the choice.
    expect(seen.filter((r) => r.method === 'POST' && r.path === '/v1/apps')).toHaveLength(1)
    expect(seen.some((r) => r.method === 'POST' && r.path.endsWith('/deployments'))).toBe(false)
    expect(within(d).getByRole('button', { name: 'Make the app' })).toBeDisabled()
    // Another name takes the warning away; the same name brings it back.
    const field = within(d).getByLabelText('App name')
    await user.type(field, ' 2')
    expect(within(d).queryByText(/Old links and bookmarks/)).not.toBeInTheDocument()
    await user.clear(field)
    await user.type(field, 'Plant shop')
    await user.click(within(d).getByRole('button', { name: 'Make the app' }))
    await user.click(await within(d).findByRole('button', { name: 'Use this address' }))
    expect(await screen.findByRole('heading', { name: /^Preview of / })).toBeInTheDocument()
    const posts = seen.filter((r) => r.method === 'POST' && r.path === '/v1/apps')
    expect(posts).toHaveLength(3)
    expect(posts[0].body).not.toHaveProperty('reuse_retired_address')
    expect(posts[2].body).toMatchObject({ name: 'Plant shop', reuse_retired_address: true })
  })

  it('drops the warning when the person picks another folder (Kimi re-check 6)', async () => {
    folder('Plant shop site', ['app.yaml', 'index.html'])
    folder('Herb shop', ['app.yaml', 'index.html'])
    addFormerAddress(ids.team, 'plant-shop', 'Old plant shop')
    addFormerAddress(ids.team, 'herb-shop', 'Old herb shop')
    const seen = recordRequests()
    const { user } = renderApp(`${team}/apps`)
    const d = await newApp(user, 'Plant shop site', 'Plant shop')
    expect(await within(d).findByText(/This address was used by Old plant shop/)).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Change' }))
    await user.click(await within(d).findByRole('radio', { name: 'Herb shop' }))
    await user.click(await within(d).findByRole('button', { name: 'Use “Herb shop”' }))
    expect(within(d).queryByText(/Old links and bookmarks/)).not.toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Use this address' })).not.toBeInTheDocument()
    expect(seen.some((r) => r.method === 'POST' && r.path === '/v1/apps' && (r.body as { reuse_retired_address?: boolean }).reuse_retired_address)).toBe(false)
  })

  it('shows a moved page at an old address of the space, and removes it', async () => {
    addFormerAddress(ids.team, 'old-garden', 'Old garden')
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    const card = (await screen.findByRole('heading', { name: 'Address' })).closest('section, div')! as HTMLElement
    expect(await within(card).findByRole('heading', { name: 'Old addresses' })).toBeInTheDocument()
    const select = await within(card).findByLabelText('Show a moved page at')
    await user.selectOptions(select, 'old-garden')
    await user.click(within(card).getByRole('button', { name: 'Add' }))
    expect(await screen.findByText('https://old-garden.linn.ruumapps.net now leads to this app.')).toBeInTheDocument()
    const put = seen.find((r) => r.method === 'PUT' && r.path.endsWith('/moved-from'))
    expect(put?.body).toEqual({ add: ['old-garden'] })
    await user.click(await within(card).findByRole('button', { name: 'Remove the page at https://old-garden.linn.ruumapps.net' }))
    expect(await screen.findByText('https://old-garden.linn.ruumapps.net no longer shows the moved page.')).toBeInTheDocument()
    expect(seen.filter((r) => r.method === 'PUT' && r.path.endsWith('/moved-from')).at(-1)?.body).toEqual({ remove: ['old-garden'] })
  })

  it('reads the list again after a failed answer, so the next change keeps a page that was saved (Kimi re-check 3)', async () => {
    addFormerAddress(ids.team, 'old-a', 'Old A')
    addFormerAddress(ids.team, 'old-b', 'Old B')
    // The server saves the change, then the answer fails.
    let first = true
    server.use(
      http.put('/v1/apps/:id/moved-from', () => {
        if (!first) return undefined
        first = false
        addFormerAddress(ids.team, 'old-a', 'Old A', appIds.app)
        return HttpResponse.json({ error: { code: 'internal', message: 'lost', reference: '7K3QX9M2AB' } }, { status: 500 })
      }),
    )
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    const card = (await screen.findByRole('heading', { name: 'Address' })).closest('section, div')! as HTMLElement
    await user.selectOptions(await within(card).findByLabelText('Show a moved page at'), 'old-a')
    await user.click(within(card).getByRole('button', { name: 'Add' }))
    // The saved page shows after the new read, though the answer failed.
    expect(await within(card).findByRole('button', { name: 'Remove the page at https://old-a.linn.ruumapps.net' })).toBeInTheDocument()
    await user.selectOptions(within(card).getByLabelText('Show a moved page at'), 'old-b')
    await user.click(within(card).getByRole('button', { name: 'Add' }))
    await waitFor(() => expect(seen.filter((r) => r.method === 'PUT' && r.path.endsWith('/moved-from')).at(-1)?.body).toEqual({ add: ['old-b'] }))
  })

  it('hides old addresses from a person the list refuses (a guest)', async () => {
    server.use(
      http.get('/v1/app-addresses', () =>
        HttpResponse.json({ error: { code: 'permission_denied', message: 'no' } }, { status: 403 }),
      ),
    )
    renderApp(`${app}/settings`)
    const card = (await screen.findByRole('heading', { name: 'Address' })).closest('section, div')! as HTMLElement
    await within(card).findByRole('heading', { name: 'Your own domain' })
    await waitFor(() => expect(within(card).queryByRole('heading', { name: 'Old addresses' })).not.toBeInTheDocument())
    expect(within(card).queryByText(/went wrong/i)).not.toBeInTheDocument()
  })
})

describe('public role of a public app (card PUBROLE-1)', () => {
  function approve(on: boolean) {
    const m = db.tenants.find((x) => x.tenant.id === ids.team)!
    m.tenant.app_approval = { public_apps: on, custom_domains: false } as Schemas['AppTenantApproval']
  }

  it('names the public role in Access settings, lets a manager change and clear it, and names it in Open to everyone', async () => {
    approve(true)
    const s = appState(appIds.app)
    s.deployments.find((d) => d.id === s.liveId)!.manifest = {
      runtime: 'static',
      roles: { member: { description: 'Can log hours.', default: true }, approver: { description: 'Can approve hours.' } },
    }
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    expect(await screen.findByText('Visitors without an account get no role.')).toBeInTheDocument()

    // Select a declared role and open to everyone -> confirmation dialog names that role.
    const select = await screen.findByLabelText('Role for visitors without an account')
    await user.selectOptions(select, 'member')
    expect(screen.getByText('Visitors without an account get the role member.')).toBeInTheDocument()

    await user.click(screen.getByRole('radio', { name: 'Anyone on the internet' }))
    await user.click(screen.getByRole('button', { name: 'Save' }))
    const d = await dialog('Open Garden planner to everyone on the internet?')
    expect(
      within(d).getByText('Anyone with the address can use it, without signing in. Visitors without an account get the role member.'),
    ).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Open to everyone' }))
    expect(await screen.findByText('Saved.')).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'PATCH')?.body).toEqual({ access: 'public', public_role: 'member' })

    // Clear the public role back to No role -> sends `{ public_role: null }`.
    await user.selectOptions(await screen.findByLabelText('Role for visitors without an account'), '')
    await user.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(seen.filter((r) => r.method === 'PATCH').at(-1)?.body).toEqual({ public_role: null }))
    expect(await screen.findByText('Visitors without an account get no role.')).toBeInTheDocument()
  })

  it('says "get no role" in the Open to everyone dialog when no public role is set', async () => {
    approve(true)
    const { user } = renderApp(`${app}/settings`)
    await user.click(await screen.findByRole('radio', { name: 'Anyone on the internet' }))
    await user.click(screen.getByRole('button', { name: 'Save' }))
    const d = await dialog('Open Garden planner to everyone on the internet?')
    expect(
      within(d).getByText('Anyone with the address can use it, without signing in. Visitors without an account get no role.'),
    ).toBeInTheDocument()
  })

  // Card CONSENT-1: the paragraph for the privacy notice says what the settings do.
  it('shows the privacy notice before an app becomes public', async () => {
    approve(true)
    const { user } = renderApp(`${app}/settings`)
    await user.click(await screen.findByRole('radio', { name: 'Anyone on the internet' }))
    await user.click(screen.getByRole('button', { name: 'Save' }))
    const d = await dialog('Open Garden planner to everyone on the internet?')
    const text = await within(d).findByRole<HTMLTextAreaElement>('textbox', { name: 'Paragraph for your privacy notice' })
    expect(text.value).toMatch(/^This app runs on Ruum\. .* These records set no cookie\. .* after at most 30 days\. /)
    expect(text.value).not.toContain('If you agree')
    // The review of CONSENT-1: records of a signed-in person are linked, in both modes.
    expect(text.value).toContain('If you sign in, these records carry a code that stands for you and stays the same at each visit.')
    expect(within(d).getByText(/^Cookies and other storage that your app's own code sets are your responsibility\./)).toBeInTheDocument()
  })

  // Kimi's review of CONSENT-1, finding 9: nobody opens an app without having seen the paragraph.
  it('does not open an app to everyone while the paragraph is missing', async () => {
    approve(true)
    const apps = db.limits[ids.team].limits.apps
    delete db.limits[ids.team].limits.apps
    const { user } = renderApp(`${app}/settings`)
    await user.click(await screen.findByRole('radio', { name: 'Anyone on the internet' }))
    await user.click(screen.getByRole('button', { name: 'Save' }))
    const d = await dialog('Open Garden planner to everyone on the internet?')
    expect(await within(d).findByText(/^Couldn't load how long records are kept/)).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Open to everyone' })).toBeDisabled()
    db.limits[ids.team].limits.apps = apps
    await user.click(within(d).getByRole('button', { name: 'Try again' }))
    expect(await within(d).findByRole('textbox', { name: 'Paragraph for your privacy notice' })).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Open to everyone' })).toBeEnabled()
  })

  it('changes what the app records, and the paragraph with it', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    const card = (await screen.findByRole('heading', { name: 'Errors and privacy' })).closest('section, .ui-card') as HTMLElement
    const text = await within(card).findByRole<HTMLTextAreaElement>('textbox', { name: 'Paragraph for your privacy notice' })
    const save = within(card).getByRole('button', { name: 'Save choices' })
    expect(within(card).getByRole('radio', { name: 'Errors only (recommended)' })).toBeChecked()
    expect(save).toBeDisabled()
    await user.click(within(card).getByRole('radio', { name: /^Errors, clicks and failed requests/ }))
    await user.selectOptions(within(card).getByLabelText('Encrypted copy of original details'), '7')
    expect(text.value).toContain('If you agree, Ruum also records the buttons and links you press')
    expect(text.value).toContain('If you sign in, these records carry a code that stands for you')
    expect(text.value).toContain('keeps the original details, encrypted, for 7 days')
    expect(within(card).getByText(/^The paragraph is for the choices above\./)).toBeInTheDocument()
    await user.click(within(card).getByRole('button', { name: 'Copy Paragraph for your privacy notice' }))
    expect(await navigator.clipboard.readText()).toBe(text.value)
    await user.click(save)
    expect(await screen.findByText('Saved.')).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'PATCH')?.body).toEqual({ telemetry_mode: 'full', raw_copy_days: 7 })
  })

  it('gives no paragraph with a made-up number of days', async () => {
    delete db.limits[ids.team].limits.apps
    renderApp(`${app}/settings`)
    expect(await screen.findByText(/^Couldn't load how long records are kept/)).toBeInTheDocument()
    expect(screen.queryByRole('textbox', { name: 'Paragraph for your privacy notice' })).not.toBeInTheDocument()
  })

  it('names app.yaml public_role in the manifest note and applies it on one-click Open to everyone', async () => {
    approve(true)
    const s = appState(appIds.app)
    const live = s.deployments.find((d) => d.id === s.liveId)!
    live.manifest = {
      runtime: 'static',
      access: 'public',
      public_role: 'member',
      roles: { member: { description: 'Can log hours.', default: true } },
    }
    const seen = recordRequests()
    const { user } = renderApp(app)
    const noteText = await screen.findByText(/^app\.yaml asks for anyone on the internet/)
    const note = noteText.closest('.ui-note') as HTMLElement
    expect(await within(note).findByText('Visitors without an account get the role member.')).toBeInTheDocument()
    await user.click(within(note).getByRole('button', { name: 'Open to everyone' }))
    expect(await screen.findByText('Garden planner is open to everyone on the internet.')).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'PATCH')?.body).toEqual({ access: 'public', public_role: 'member' })
  })

  it('does not name a stored public role that the live version no longer declares (Kimi review, findings 2 and 3)', async () => {
    approve(true)
    const s = appState(appIds.app)
    s.settings = { ...s.settings, public_role: 'approver' }
    s.deployments.find((d) => d.id === s.liveId)!.manifest = {
      runtime: 'static',
      access: 'public',
      public_role: 'member',
      roles: { member: { description: 'Can log hours.', default: true } },
    }
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    // The app.yaml note: the stored role wins over app.yaml's, and it is not active: no role.
    const noteText = await screen.findByText(/^app\.yaml asks for anyone on the internet/)
    const note = noteText.closest('.ui-note') as HTMLElement
    expect(await within(note).findByText('Visitors without an account get no role.')).toBeInTheDocument()
    // The Access card warns, and its Open to everyone dialog says no role.
    expect(screen.getByText('Visitors without an account get no role (approver is not in the live version).')).toBeInTheDocument()
    await user.click(screen.getByRole('radio', { name: 'Anyone on the internet' }))
    await user.click(screen.getByRole('button', { name: 'Save' }))
    const d = await dialog('Open Garden planner to everyone on the internet?')
    expect(
      within(d).getByText('Anyone with the address can use it, without signing in. Visitors without an account get no role.'),
    ).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Open to everyone' }))
    expect(await screen.findByText('Saved.')).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'PATCH')?.body).toEqual({ access: 'public' })
  })

  it('names public_role at first publish for a person, and keeps both untouched for an agent preview', async () => {
    approve(true)
    const s = appState(appIds.app)
    s.deployments = s.deployments.filter((d) => d.environment === 'preview')
    s.liveId = null
    s.deployments[0].manifest = {
      runtime: 'static',
      access: 'public',
      public_role: 'member',
      roles: { member: { description: 'Can log hours.', default: true } },
    }
    // Agent preview: neither access nor public_role takes effect.
    s.deployments[0].created_by = { actor: { kind: 'agent', id: ids.ada, display_name: 'Claude' }, on_behalf_of: ids.ada }
    const first = renderApp(app)
    await first.user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d1 = await dialog(/^Publish .*\?$/)
    expect(await within(d1).findByText(/^An agent made this preview or wrote its app\.yaml/)).toBeInTheDocument()
    await first.user.click(within(d1).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Garden planner is live! Version 1.')).toBeInTheDocument()
    expect(s.settings.access).toBe('platform')
    expect(s.settings.public_role).toBeNull()
    first.unmount()

    // Person preview: first publish dialog names `member`, and both apply.
    s.deployments = s.deployments.filter((d) => d.environment === 'preview')
    s.liveId = null
    s.deployments[0].created_by = byUser()
    const second = renderApp(app)
    await second.user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d2 = await dialog(/^Publish .*\?$/)
    expect(await within(d2).findByText('Visitors without an account get the role member.')).toBeInTheDocument()
    await second.user.click(within(d2).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Garden planner is live! Version 1.')).toBeInTheDocument()
    await waitFor(() => {
      expect(s.settings.access).toBe('public')
      expect(s.settings.public_role).toBe('member')
    })
  })

  it('says an already public app opens to everyone at its first publish and names the role (Kimi re-review, finding 4)', async () => {
    approve(true)
    const s = appState(appIds.app)
    s.settings = { ...s.settings, access: 'public', public_role: null }
    s.deployments = s.deployments.filter((d) => d.environment === 'preview')
    s.liveId = null
    s.deployments[0].manifest = {
      runtime: 'static',
      public_role: 'member',
      roles: { member: { description: 'Can log hours.', default: true } },
    }
    // An agent's preview: the app still opens to everyone, but app.yaml's role does not apply.
    s.deployments[0].created_by = { actor: { kind: 'agent', id: ids.ada, display_name: 'Claude' }, on_behalf_of: ids.ada }
    const first = renderApp(app)
    await first.user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d1 = await dialog(/^Publish .*\?$/)
    expect(await within(d1).findByText(/Garden planner is open to everyone, so anyone with the address/)).toBeInTheDocument()
    expect(within(d1).getByText('Visitors without an account get no role.')).toBeInTheDocument()
    await first.user.click(within(d1).getByRole('button', { name: 'Cancel' }))
    first.unmount()

    // A person's preview: the dialog names app.yaml's role, and the publish stores it.
    s.deployments[0].created_by = byUser()
    const second = renderApp(app)
    await second.user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d2 = await dialog(/^Publish .*\?$/)
    expect(await within(d2).findByText('Visitors without an account get the role member.')).toBeInTheDocument()
    expect(within(d2).getByText(/Garden planner is open to everyone, so anyone with the address/)).toBeInTheDocument()
    await second.user.click(within(d2).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Garden planner is live! Version 1.')).toBeInTheDocument()
    await waitFor(() => {
      expect(s.settings.access).toBe('public')
      expect(s.settings.public_role).toBe('member')
    })
  })
})

describe('server publish change summary (backlog S-107)', () => {
  it('shows hidden-item notices with whom to ask instead of "Only the code is new" in PublishDialog', async () => {
    const s = appState(appIds.app)
    s.hiddenChanges = [
      { kind: 'binding', count: 1, ask: 'target_owner' },
      { kind: 'migrations', count: 1, ask: 'database_manager' },
      { kind: 'source', count: 1, ask: 'app_manager' },
    ]
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog('Publish Sortable plant list?')
    expect(await within(d).findByText('Access to a file, folder or database you cannot view changes.')).toBeInTheDocument()
    expect(within(d).getByText('Ask the owner of that file, folder or database, or someone who manages this app.')).toBeInTheDocument()
    expect(within(d).getByText('Tables change in a database you cannot view.')).toBeInTheDocument()
    expect(within(d).getByText('Ask someone who manages that database.')).toBeInTheDocument()
    expect(within(d).getByText('This version comes from a different folder that you cannot view.')).toBeInTheDocument()
    expect(within(d).getByText('Ask someone who manages this app.')).toBeInTheDocument()
    expect(within(d).queryByText(/Only the code is new/)).not.toBeInTheDocument()
  })

  it('says that the server is older when it does not know the address of the summary', async () => {
    const { user } = renderApp(app)
    const open = await screen.findByRole('button', { name: 'Publish Sortable plant list' })
    server.use(
      http.get('*/v1/apps/:id/deployments/:dep/changes', () =>
        HttpResponse.json(
          { error: { code: 'not_found', message: 'no such route', hint: 'see contracts/openapi.yaml for the list of endpoints' } },
          { status: 404 },
        ),
      ),
    )
    await user.click(open)
    const d = await dialog('Publish Sortable plant list?')
    expect(await within(d).findByText(/^This page is newer than the server/)).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Try again' })).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Publish' })).toBeDisabled()
  })

  it('does not call the server older when the preview itself is gone', async () => {
    const { user } = renderApp(app)
    const open = await screen.findByRole('button', { name: 'Publish Sortable plant list' })
    const gone = () => HttpResponse.json({ error: { code: 'not_found', message: 'deployment not found' } }, { status: 404 })
    server.use(http.get('*/v1/apps/:id/deployments/:dep/changes', gone), http.get('*/v1/apps/:id/deployments/:dep', gone))
    await user.click(open)
    const d = await dialog('Publish Sortable plant list?')
    expect(await within(d).findByText('Could not work out what this version changes. Try again.')).toBeInTheDocument()
    expect(within(d).queryByText(/^This page is newer than the server/)).not.toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Publish' })).toBeDisabled()
  })

  it('reloads the summary and explains when publish returns 409 summary_stale', async () => {
    const s = appState(appIds.app)
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog('Publish Sortable plant list?')
    await waitFor(() => expect(within(d).getByRole('button', { name: 'Publish' })).toBeEnabled())
    // Simulate a change on the server between viewing the summary and pressing Publish.
    const preview = s.deployments.find((x) => x.id === appIds.preview)!
    preview.manifest = { ...(preview.manifest as Record<string, unknown>), secrets: ['NEW_SECRET'] }
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    expect(
      await within(d).findByText(
        'What this publish changes is no longer the same as the summary shown. Review the updated summary and try again.',
      ),
    ).toBeInTheDocument()
    // The dialog reloaded the summary automatically and now shows the new secret.
    expect(await within(d).findByText('New secret: NEW_SECRET')).toBeInTheDocument()
    // Pressing Publish again sends the refreshed summary_hash and succeeds.
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Garden planner is live! Version 3.')).toBeInTheDocument()
  })
})
