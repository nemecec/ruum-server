import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import type { Schemas } from '../../api/client'
import { appIds } from '../../mocks/apps'
import { byUser, db, ids } from '../../mocks/db'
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
  await user.click(await within(d).findByRole('button', { name: folderName }))
  await user.click(await within(d).findByRole('button', { name: 'Use this folder' }))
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
    // The log of the steps (searchAppLogs of this deployment).
    const log = screen.getByRole('list', { name: 'Log of the steps' })
    await waitFor(() => expect(within(log).getByText('uploaded 2 static files')).toBeInTheDocument())
    expect(seen.some((r) => r.path.includes('/logs?') && r.path.includes('deployment_id='))).toBe(true)

    await user.click(screen.getByRole('button', { name: 'Publish' }))
    const d = await dialog(/^Publish Preview of .*\?$/)
    expect(within(d).getByText('It becomes version 1, the first live version of Plant shop. People you share the app with can use it at its address.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Publish' }))
    expect(await screen.findByText('Plant shop is live! Version 1.')).toBeInTheDocument()
    expect(await screen.findByRole('heading', { name: 'Version 1', level: 1 })).toBeInTheDocument()
    expect(screen.getByText('This version is live: people who use the app get it.')).toBeInTheDocument()
    expect(router.state.location.pathname).toMatch(/\/apps\/[0-9a-f-]+\/versions\/[0-9a-f-]+$/)
  })

  it('says what is wrong when the folder has no app.yaml, and keeps the app for a second try', async () => {
    folder('Notes only', ['readme.txt'])
    const { user } = renderApp(`${team}/apps`)
    const d = await newApp(user, 'Notes only', 'Notes app')
    expect(
      await within(d).findByText("The app's files aren't right: the archive has no app.yaml at its root. Fix app.yaml or the folder, then make a new preview."),
    ).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Try the preview again' })).toBeInTheDocument()
    expect(db.nodes.filter((n) => n.type === 'webapp' && n.name === 'Notes app')).toHaveLength(1)
  })

  it('shows the failed step with what to do, and tries again', async () => {
    folder('Crashing site', ['app.yaml', 'crash.js'])
    const { user } = renderApp(`${team}/apps`)
    await newApp(user, 'Crashing site', 'Crasher')
    expect(await screen.findByText("Didn't start: Starting", {}, { timeout: 5000 })).toBeInTheDocument()
    expect(screen.getByText("The app didn't start. The log below says why.")).toBeInTheDocument()
    expect(screen.getByText('the app exited with code 1 before it answered on /')).toBeInTheDocument()
    expect(screen.getByText('Code for your agent: start_failed')).toBeInTheDocument()
    await waitFor(() => expect(within(screen.getByRole('list', { name: 'Log of the steps' })).getByText('the app exited with code 1')).toBeInTheDocument())
    expect(screen.queryByRole('button', { name: 'Publish' })).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    await waitFor(() => expect(screen.getByText(/^Getting ready|Didn't start/)).toBeInTheDocument())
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
    expect(within(d).getByText('Version 1 becomes live again as a new version. Version 2 stays in Versions; you can publish it again later.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Go back' }))
    expect(await screen.findByText('Version 1 is live again.')).toBeInTheDocument()
    // Each publish is a version: going back makes version 3, live, from version 1's files.
    expect(await screen.findByRole('link', { name: 'Version 3' })).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Make a preview' }))
    const m = await dialog('Make a preview of Garden planner')
    await user.type(within(m).getByLabelText('What changed? (optional)'), 'Dark mode')
    await user.click(within(m).getByRole('button', { name: 'Make a preview' }))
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
})
