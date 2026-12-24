// Card UI-3: folders and apps in the file view. "Create an app from this folder" in a folder's
// menus (P-156), drops onto the list and onto a folder row (P-157, phone texts P-135), the
// question before a folder with an app goes to the trash, and apps in the trash on the Apps page.
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { appIds, appState } from '../../mocks/apps'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
import { dialog, ids, personal, renderApp, team } from '../render'

const guestSpace = `/t/${ids.guest}`

/** The phone layout (NARROW_QUERY matches). */
function phone() {
  vi.stubGlobal(
    'matchMedia',
    (query: string) =>
      ({
        matches: true,
        media: query,
        addEventListener: () => {},
        removeEventListener: () => {},
      }) as unknown as MediaQueryList,
  )
}

/** The row of the item named `name` in the file list. */
async function row(name: string): Promise<HTMLElement> {
  const link = await screen.findByRole('link', { name })
  return link.closest('tr')!
}

/** The labels of the menu that is open now. */
async function menuItems(): Promise<string[]> {
  const menu = await screen.findByRole('menu')
  return within(menu)
    .getAllByRole('menuitem')
    .map((i) => i.textContent ?? '')
}

function node(id: string) {
  // The app seed comes with the first call of the mock API; a test that changes it seeds it first.
  appState(appIds.app)
  return db.nodes.find((n) => n.id === id)!
}

afterEach(() => vi.unstubAllGlobals())

describe('create an app from a folder (P-156)', () => {
  it('opens New app on the name, with the folder chosen and no picker, from the row menu', async () => {
    const { user } = renderApp(`${team}/files`)
    const r = await row('Garden site')
    await user.click(within(r).getByRole('button', { name: 'Actions for Garden site' }))
    // Card APP-2 added "Update an app from this folder..." (the space has an app this person may update).
    expect(await menuItems()).toEqual(['Details', 'Create an app from this folder...', 'Update an app from this folder...', 'Move', 'Move to trash'])
    await user.click(screen.getByRole('menuitem', { name: 'Create an app from this folder...' }))
    const d = await dialog('New app')
    expect(within(d).getByText(/From the folder Garden site/)).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: /^Use / })).not.toBeInTheDocument()
    expect(within(d).getByRole('textbox')).toHaveValue('Garden site')
    // The folder already holds an app: the dialog says so, as after the picker.
    expect(await within(d).findByText(/This folder already has the app “Garden planner”/)).toBeInTheDocument()
    await waitFor(() => expect(within(d).getByRole('button', { name: 'Make the app' })).toBeEnabled())
  })

  it('opens the same menu with a right click on the row', async () => {
    const { user } = renderApp(`${team}/files`)
    const r = await row('Garden site')
    fireEvent.contextMenu(within(r).getByRole('link', { name: 'Garden site' }), { clientX: 200, clientY: 150 })
    expect(await menuItems()).toContain('Create an app from this folder...')
    await user.click(screen.getByRole('menuitem', { name: 'Create an app from this folder...' }))
    expect(await dialog('New app')).toBeInTheDocument()
  })

  it('is in the More menu of the details panel too', async () => {
    const { user } = renderApp(`${team}/files?node=${appIds.site}`)
    const details = await screen.findByRole('region', { name: 'Garden site' })
    await user.click(within(details).getByRole('button', { name: /^More/ }))
    expect(await menuItems()).toContain('Create an app from this folder...')
  })

  it('says when the folder has no app.yaml and offers the picker', async () => {
    const { user } = renderApp(`${personal}/files`)
    const r = await row('Documents')
    await user.click(within(r).getByRole('button', { name: 'Actions for Documents' }))
    await user.click(await screen.findByRole('menuitem', { name: 'Create an app from this folder...' }))
    const d = await dialog('New app')
    expect(await within(d).findByText(/The folder “Documents” has no app.yaml at its top level/)).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Make the app' })).toBeDisabled()
    await user.click(within(d).getByRole('button', { name: 'Choose another folder' }))
    expect(await within(d).findByText("Pick the folder with the app's files. app.yaml must be at its top.")).toBeInTheDocument()
  })

  it('is not offered to a guest when the space does not let guests make apps', async () => {
    const { user } = renderApp(`${guestSpace}/files/${ids.guestDrawings}`)
    const r = await row('Sketches')
    await user.click(within(r).getByRole('button', { name: 'Actions for Sketches' }))
    const items = await menuItems()
    expect(items).toContain('Details')
    expect(items).not.toContain('Create an app from this folder...')
  })

  it('is offered to a guest when the space lets guests make apps', async () => {
    const guest = db.tenants.find((m) => m.tenant.id === ids.guest)!
    guest.tenant.policy = { ...guest.tenant.policy, guests_create_resources: true }
    const { user } = renderApp(`${guestSpace}/files/${ids.guestDrawings}`)
    const r = await row('Sketches')
    await user.click(within(r).getByRole('button', { name: 'Actions for Sketches' }))
    expect(await menuItems()).toContain('Create an app from this folder...')
  })

  it('is not offered on a file', async () => {
    const { user } = renderApp(`${personal}/files`)
    const r = (await screen.findByRole('button', { name: 'notes.md' })).closest('tr')!
    await user.click(within(r).getByRole('button', { name: 'Actions for notes.md' }))
    expect(await menuItems()).not.toContain('Create an app from this folder...')
  })
})

describe('a folder with an app goes to the trash (card UI-3)', () => {
  it('asks first and says that the app stops and keeps its address', async () => {
    const { user } = renderApp(`${team}/files`)
    const r = await row('Garden site')
    await user.click(within(r).getByRole('button', { name: 'Actions for Garden site' }))
    await user.click(await screen.findByRole('menuitem', { name: 'Move to trash' }))
    const d = await dialog('Move Garden site to the trash?')
    expect(within(d).getByText(/Garden site holds the app Garden planner\. In the trash the app stops, but it keeps its address/)).toBeInTheDocument()
    expect(node(appIds.site).trashed_at).toBeNull()
    await user.click(within(d).getByRole('button', { name: 'Move to trash' }))
    await waitFor(() => expect(node(appIds.site).trashed_at).not.toBeNull())
    expect(await screen.findByText('Moved Garden site to the trash.')).toBeInTheDocument()
  })

  it('names only three apps and counts the others before moving a folder', async () => {
    const original = node(appIds.app)
    for (const name of ['App A', 'App B', 'App C', 'App D']) {
      db.nodes.push({ ...original, id: crypto.randomUUID(), name })
    }
    const { user } = renderApp(`${team}/files`)
    const r = await row('Garden site')
    await user.click(within(r).getByRole('button', { name: 'Actions for Garden site' }))
    await user.click(await screen.findByRole('menuitem', { name: 'Move to trash' }))
    const d = await dialog('Move Garden site to the trash?')
    expect(d).toHaveTextContent(/holds 5 apps: .* and 2 more/)
    const named = [original.name, 'App A', 'App B', 'App C', 'App D'].filter((name) => d.textContent?.includes(name))
    expect(named).toHaveLength(3)
  })

  it('moves nothing when it cannot tell whether apps go along (Kimi review)', async () => {
    server.use(http.get('*/v1/search', () => HttpResponse.json({ error: { code: 'internal', message: 'boom' } }, { status: 500 })))
    const { user } = renderApp(`${team}/files`)
    const r = await row('Garden site')
    await user.click(within(r).getByRole('button', { name: 'Actions for Garden site' }))
    await user.click(await screen.findByRole('menuitem', { name: 'Move to trash' }))
    expect(await screen.findByRole('alert')).toBeInTheDocument()
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(node(appIds.site).trashed_at).toBeNull()
  })

  it('moves a folder without apps at once, with Undo', async () => {
    const { user } = renderApp(`${personal}/files`)
    const r = await row('Photos')
    await user.click(within(r).getByRole('button', { name: 'Actions for Photos' }))
    await user.click(await screen.findByRole('menuitem', { name: 'Move to trash' }))
    expect(await screen.findByText('Moved Photos to the trash.')).toBeInTheDocument()
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })
})

describe('apps in the trash on the Apps page (card UI-3)', () => {
  it('lists an app that went to the trash with its folder, and restores the folder', async () => {
    node(appIds.site).trashed_at = '2026-11-06T09:00:00Z'
    const { user } = renderApp(`${team}/apps`)
    const name = await screen.findByText('Garden planner')
    const r = name.closest('tr')!
    expect(within(r).getByText('In the trash')).toBeInTheDocument()
    expect(within(r).getAllByText('In the trash with the folder Garden site').length).toBeGreaterThan(0)
    // Not a link: the app page needs a live app.
    expect(within(r).queryByRole('link', { name: 'Garden planner' })).not.toBeInTheDocument()
    await user.click(within(r).getByRole('button', { name: 'Restore Garden planner' }))
    expect(await screen.findByText('Garden planner is back with the folder Garden site.')).toBeInTheDocument()
    expect(node(appIds.site).trashed_at).toBeNull()
    expect(await screen.findByRole('link', { name: 'Garden planner' })).toBeInTheDocument()
  })

  it('deletes the folder for good after a question that names the folder and its files', async () => {
    node(appIds.site).trashed_at = '2026-11-06T09:00:00Z'
    const { user } = renderApp(`${team}/apps`)
    const r = (await screen.findByText('Garden planner')).closest('tr')!
    await user.click(within(r).getByRole('button', { name: 'More actions for Garden planner' }))
    await user.click(await screen.findByRole('menuitem', { name: 'Delete for good' }))
    const d = await dialog('Delete the folder Garden site for good?')
    expect(within(d).getByText(/the whole folder is deleted, with every file in it/)).toBeInTheDocument()
    expect(within(d).getByText(/address stays reserved/)).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Delete for good' }))
    await waitFor(() => expect(db.nodes.some((n) => n.id === appIds.app)).toBe(false))
    expect(await screen.findByText('Deleted Garden site for good.')).toBeInTheDocument()
  })

  it('shows no trashed row when its folder cannot be read, so Delete for good never hides the folder (Kimi review)', async () => {
    node(appIds.site).trashed_at = '2026-11-06T09:00:00Z'
    server.use(
      http.get(`*/v1/nodes/${appIds.site}`, () => HttpResponse.json({ error: { code: 'internal', message: 'boom' } }, { status: 500 })),
    )
    renderApp(`${team}/apps`)
    expect(await screen.findByRole('alert')).toBeInTheDocument()
    expect(screen.queryByText('Garden planner')).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'More actions for Garden planner' })).not.toBeInTheDocument()
  })

  it('lists an app trashed on its own; Delete for good names only the app', async () => {
    node(appIds.app).trashed_at = '2026-11-06T09:00:00Z'
    const { user } = renderApp(`${team}/apps`)
    const r = (await screen.findByText('Garden planner')).closest('tr')!
    expect(within(r).getByText('In the trash')).toBeInTheDocument()
    await user.click(within(r).getByRole('button', { name: 'More actions for Garden planner' }))
    await user.click(await screen.findByRole('menuitem', { name: 'Delete for good' }))
    const d = await dialog('Delete Garden planner for good?')
    expect(within(d).getByText(/Its versions are deleted too/)).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Cancel' }))
    await user.click(within(r).getByRole('button', { name: 'Restore Garden planner' }))
    expect(await screen.findByText('Garden planner is back.')).toBeInTheDocument()
  })
})

describe('drag and drop onto the list and a folder row (P-157)', () => {
  it('names the folder row under the pointer in the drop hint', async () => {
    renderApp(`${personal}/files`)
    const r = await row('Photos')
    fireEvent.dragOver(r, { dataTransfer: { types: ['Files'] } })
    expect(await screen.findByText('Drop files or folders to upload to Photos')).toBeInTheDocument()
    fireEvent.dragOver(await row('Documents'), { dataTransfer: { types: ['Files'] } })
    expect(await screen.findByText('Drop files or folders to upload to Documents')).toBeInTheDocument()
  })

  it('uploads files dropped onto a folder row into that folder', async () => {
    renderApp(`${personal}/files`)
    const r = await row('Photos')
    const file = new File(['sunset'], 'sunset.txt', { type: 'text/plain' })
    fireEvent.dragOver(r, { dataTransfer: { types: ['Files'] } })
    fireEvent.drop(r, { dataTransfer: { types: ['Files'], files: [file], items: [] } })
    await waitFor(() => expect(db.nodes.some((n) => n.parent_id === ids.photos && n.name === 'sunset.txt' && !n.trashed_at)).toBe(true))
  })

  it('says only "use Upload" on a phone', async () => {
    phone()
    renderApp(`${personal}/files/${ids.photos}`)
    expect(await screen.findByText('Use Upload to add files or a folder.')).toBeInTheDocument()
    expect(screen.queryByText(/Drag files/)).not.toBeInTheDocument()
  })
})
