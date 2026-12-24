// Card APP-2: a new version of an existing app from another folder (the person's decision of
// 2026-12-05, item 5). "Update an app from this folder..." on a folder's menus, "Use another
// folder..." on the app page, the same review on both ways, and where each version came from.
import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { appIds, appState } from '../../mocks/apps'
import { byUser, db } from '../../mocks/db'
import { dialog, ids, renderApp, team } from '../render'
import { recordRequests } from '../requests'

const appPage = `${team}/apps/${appIds.app}`

/** A folder in the team's top folder with these files (names only), and its ID. */
function folder(name: string, files: string[]): string {
  const root = db.nodes.find((n) => n.id === ids.teamRoot)!
  const id = crypto.randomUUID()
  db.nodes.push({ ...root, id, parent_id: ids.teamRoot, name, kind: 'folder', created_by: byUser(), updated_by: byUser() })
  for (const f of files) {
    db.nodes.push({ ...root, id: crypto.randomUUID(), parent_id: id, name: f, kind: 'file', type: 'text/plain', head_version: crypto.randomUUID(), size_bytes: 10 })
  }
  return id
}

/** Another app node inside `parent` (the seed's app node with a new ID and name). */
function otherApp(parent: string, name: string) {
  appState(appIds.app)
  const seed = db.nodes.find((n) => n.id === appIds.app)!
  db.nodes.push({ ...seed, id: crypto.randomUUID(), parent_id: parent, name })
}

/** The row of the item named `name` in the file list. */
async function row(name: string): Promise<HTMLElement> {
  return (await screen.findByRole('link', { name })).closest('tr')!
}

/** The labels of the menu that is open now. */
async function menuItems(): Promise<string[]> {
  const menu = await screen.findByRole('menu')
  return within(menu)
    .getAllByRole('menuitem')
    .map((i) => i.textContent ?? '')
}

/** Opens "Update an app from this folder..." from the row menu of `name` and picks the app. */
async function updateFromRow(user: ReturnType<typeof renderApp>['user'], name: string, app = 'Garden planner') {
  await user.click(within(await row(name)).getByRole('button', { name: `Actions for ${name}` }))
  await user.click(await screen.findByRole('menuitem', { name: 'Update an app from this folder...' }))
  const pick = await dialog('Update an app from this folder')
  expect(within(pick).getByText(`Pick the app that gets a new version from the folder ${name}.`)).toBeInTheDocument()
  await user.click(await within(pick).findByRole('radio', { name: app }))
  await user.click(within(pick).getByRole('button', { name: `Use “${app}”` }))
  return dialog(`New version of ${app} from a folder`)
}

describe('update an app from a folder (card APP-2)', () => {
  it('makes a preview of the chosen app from the folder, from the row menu', async () => {
    const v2 = folder('Garden site v2', ['app.yaml', 'index.html', 'package.json'])
    const requests = recordRequests()
    const { user } = renderApp(`${team}/files`)
    const d = await updateFromRow(user, 'Garden site v2')
    // The review: the app, the new folder and the folder it comes from now (the live version's).
    expect(await within(d).findByRole('link', { name: '/Garden site v2' })).toBeInTheDocument()
    expect(await within(d).findByRole('link', { name: '/Garden site' })).toBeInTheDocument()
    expect(within(d).getByText(/The app keeps its name and address/)).toBeInTheDocument()
    await waitFor(() => expect(within(d).getByRole('button', { name: 'Make the preview' })).toBeEnabled())
    await user.click(within(d).getByRole('button', { name: 'Make the preview' }))
    expect(await screen.findByText('Ruum is getting a preview of Garden planner ready from the folder Garden site v2.')).toBeInTheDocument()
    const made = requests.find((r) => r.method === 'POST' && r.path === `/v1/apps/${appIds.app}/deployments`)
    expect(made?.body).toEqual({ source: { kind: 'folder', node_id: v2 } })
    // The new preview of the same app: the app keeps its node, name and address.
    const s = appState(appIds.app)
    expect(s.deployments[0].source.node_id).toBe(v2)
    expect(db.nodes.find((n) => n.id === appIds.app)!.name).toBe('Garden planner')
  })

  it('is in the More menu of the details panel too', async () => {
    const v2 = folder('Garden site v2', ['app.yaml'])
    const { user } = renderApp(`${team}/files?node=${v2}`)
    const details = await screen.findByRole('region', { name: 'Garden site v2' })
    await user.click(within(details).getByRole('button', { name: /^More/ }))
    expect(await menuItems()).toContain('Update an app from this folder...')
  })

  it('asks first when the folder holds another app, and never renames either app', async () => {
    const other = folder('Herb site', ['app.yaml', 'index.html'])
    otherApp(other, 'Herb planner')
    const { user } = renderApp(`${team}/files`)
    const d = await updateFromRow(user, 'Herb site')
    expect(await within(d).findByText(/This folder holds the app “Herb planner”: its app.yaml may be meant for “Herb planner”, not for “Garden planner”/)).toBeInTheDocument()
    const make = within(d).getByRole('button', { name: 'Make the preview' })
    expect(make).toBeDisabled()
    await user.click(within(d).getByRole('checkbox', { name: 'Use these files for “Garden planner” anyway' }))
    await waitFor(() => expect(make).toBeEnabled())
  })

  it('stops at a folder without app.yaml', async () => {
    folder('Loose files', ['index.html'])
    const { user } = renderApp(`${team}/files`)
    const d = await updateFromRow(user, 'Loose files')
    expect(await within(d).findByText(/The folder “Loose files” has no app.yaml at its top level/)).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Make the preview' })).toBeDisabled()
  })

  it('says so when the person may not make previews of the chosen app', async () => {
    folder('Garden site v2', ['app.yaml'])
    appState(appIds.app).perms = { use: true, deploy: false, publish: false, read_telemetry: false, configure: false, share: false }
    const { user } = renderApp(`${team}/files`)
    await user.click(within(await row('Garden site v2')).getByRole('button', { name: 'Actions for Garden site v2' }))
    await user.click(await screen.findByRole('menuitem', { name: 'Update an app from this folder...' }))
    const pick = await dialog('Update an app from this folder')
    await user.click(await within(pick).findByRole('radio', { name: 'Garden planner' }))
    await user.click(within(pick).getByRole('button', { name: 'Use “Garden planner”' }))
    expect(await within(pick).findByText(/You can't make previews of “Garden planner”/)).toBeInTheDocument()
    expect(within(pick).queryByRole('button', { name: 'Make the preview' })).not.toBeInTheDocument()
  })

  it('is not offered when the space has no app the person can update', async () => {
    folder('Garden site v2', ['app.yaml'])
    appState(appIds.app)
    db.nodes.find((n) => n.id === appIds.app)!.my_role = 'view'
    const { user } = renderApp(`${team}/files`)
    await user.click(within(await row('Garden site v2')).getByRole('button', { name: 'Actions for Garden site v2' }))
    const items = await menuItems()
    expect(items).toContain('Details')
    expect(items).not.toContain('Update an app from this folder...')
  })

  it('reads in Estonian', async () => {
    folder('Aed 2', ['app.yaml'])
    db.preferences = { locale: 'et' }
    const { user } = renderApp(`${team}/files`)
    // The Estonian catalogue loads after the first render: wait for the Estonian heading.
    await screen.findByRole('heading', { name: 'Failid', level: 1 })
    await user.click(await within(await row('Aed 2')).findByRole('button', { name: 'Tegevused: Aed 2' }))
    expect(await menuItems()).toContain('Uuenda rakendust sellest kaustast...')
  })
})

describe('use another folder from the app page (card APP-2)', () => {
  it('picks a folder and makes a preview of this app from it', async () => {
    const v2 = folder('Garden site v2', ['app.yaml', 'index.html'])
    const requests = recordRequests()
    const { user } = renderApp(appPage)
    await user.click(await screen.findByRole('button', { name: 'Use another folder...' }))
    const pick = await dialog('New version of Garden planner from a folder')
    expect(within(pick).getByText('Pick the folder with the new files of Garden planner. app.yaml must be at its top.')).toBeInTheDocument()
    // The picker starts in the folder the app is in: up one level to the top folder.
    await user.click(await within(pick).findByRole('button', { name: 'Files' }))
    await user.click(await within(pick).findByRole('radio', { name: /Garden site v2/ }))
    await user.click(await within(pick).findByRole('button', { name: 'Use “Garden site v2”' }))
    const d = await dialog('New version of Garden planner from a folder')
    expect(await within(d).findByRole('link', { name: '/Garden site v2' })).toBeInTheDocument()
    await user.type(within(d).getByLabelText('What changed? (optional)'), 'New layout')
    await waitFor(() => expect(within(d).getByRole('button', { name: 'Make the preview' })).toBeEnabled())
    await user.click(within(d).getByRole('button', { name: 'Make the preview' }))
    expect(await screen.findByRole('heading', { name: 'New layout', level: 1 })).toBeInTheDocument()
    const made = requests.find((r) => r.method === 'POST' && r.path === `/v1/apps/${appIds.app}/deployments`)
    expect(made?.body).toEqual({ source: { kind: 'folder', node_id: v2 }, label: 'New layout' })
  })

  it('says when the folder is the one the app comes from already', async () => {
    const { user } = renderApp(appPage)
    await user.click(await screen.findByRole('button', { name: 'Use another folder...' }))
    const pick = await dialog('New version of Garden planner from a folder')
    await user.click(await within(pick).findByRole('button', { name: 'Use “Garden site”' }))
    expect(await within(pick).findByText('This is already the folder of Garden planner. The preview takes its newest files.')).toBeInTheDocument()
  })

  it('is not offered to a person who cannot make previews', async () => {
    appState(appIds.app).perms = { use: true, deploy: false, publish: false, read_telemetry: false, configure: false, share: false }
    renderApp(appPage)
    await screen.findByRole('heading', { name: 'Garden planner', level: 1 })
    expect(screen.queryByRole('button', { name: 'Use another folder...' })).not.toBeInTheDocument()
  })

  it('shows the folder of each version, and a publish from another folder says so with the runtime change', async () => {
    const v2 = folder('Garden site v2', ['app.yaml', 'package.json'])
    const s = appState(appIds.app)
    const preview = s.deployments.find((d) => d.id === appIds.preview)!
    preview.source = { kind: 'folder', node_id: v2, version_id: null, files: [] }
    preview.manifest = { runtime: 'node22' }
    s.deployments.find((d) => d.id === appIds.live2)!.manifest = { runtime: 'static' }
    const { user } = renderApp(`${appPage}/versions`)
    await screen.findByRole('heading', { name: 'Live versions' })
    expect(await screen.findByRole('link', { name: '/Garden site v2' })).toBeInTheDocument()
    expect((await screen.findAllByRole('link', { name: '/Garden site' })).length).toBeGreaterThan(0)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog('Publish Sortable plant list?')
    expect(within(within(d).getByRole('list', { name: 'What changes' })).getByText('Runs as: node22, not static')).toBeInTheDocument()
    expect(await within(d).findByText(/This version comes from another folder/)).toBeInTheDocument()
  })

  it('marks hidden characters in the name of the other folder, and says what the marks are (S-106)', async () => {
    const v2 = folder('Garden\u202E site ⟨U+200B⟩', ['app.yaml'])
    const s = appState(appIds.app)
    s.deployments.find((d) => d.id === appIds.preview)!.source = { kind: 'folder', node_id: v2, version_id: null, files: [] }
    const { user } = renderApp(`${appPage}/versions`)
    await user.click(await screen.findByRole('button', { name: 'Publish Sortable plant list' }))
    const d = await dialog('Publish Sortable plant list?')
    // A name that writes a marker itself does not look like one.
    expect(await within(d).findByRole('link', { name: '/Garden⟨U+202E⟩ site ⟨U+27E8⟩U+200B⟩' })).toBeInTheDocument()
    expect(within(d).getByText(/Some names here have characters that you can't see/)).toBeInTheDocument()
  })
})
