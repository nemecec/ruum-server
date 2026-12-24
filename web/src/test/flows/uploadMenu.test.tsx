// Card UX-1: one action bar and one upload control on Files (docs/ux/design-system.md 4.0, rules
// R1 to R3; UX review findings C1, C2, C3).
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { db } from '../../mocks/db'
import { dialog, ids, personal, renderApp } from '../render'

/** The buttons of the page's action bar (the toolbar of the h1), by name, in order. */
function barButtons(): string[] {
  const bar = screen.getByRole('heading', { level: 1 }).parentElement!
  return within(bar)
    .queryAllByRole('button')
    .map((b) => b.textContent?.trim() ?? '')
}

/** jsdom has no `webkitdirectory`; a desktop browser has it. */
function folderPickSupported(on: boolean) {
  const proto = HTMLInputElement.prototype as unknown as Record<string, unknown>
  if (on) Object.defineProperty(proto, 'webkitdirectory', { configurable: true, get: () => false, set: () => {} })
  else delete proto.webkitdirectory
}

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

const emptyPersonal = () => {
  db.nodes = db.nodes.filter((n) => n.tenant_id !== ids.personal || !n.parent_id)
}

afterEach(() => {
  folderPickSupported(false)
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('one upload control (card UX-1)', () => {
  it('has exactly one Upload control on the empty root with the welcome card', async () => {
    emptyPersonal()
    renderApp(`${personal}/files`)
    const card = await screen.findByRole('region', { name: 'Welcome to Ruum, Ada' })
    await screen.findByText('Your files go here')
    expect(screen.getAllByRole('button', { name: /upload/i })).toHaveLength(1)
    expect(screen.getByRole('button', { name: 'Upload' })).toHaveAttribute('aria-haspopup', 'menu')
    // The welcome card explains and links; it does not repeat the action bar.
    expect(within(card).getAllByRole('button').map((b) => b.textContent)).toEqual(['Connect an agent', 'Hide welcome'])
    // The empty state is text only: no buttons of its own.
    expect(screen.getByText('Drag files or a folder here, or use Upload. Ruum keeps every change as a version, so nothing gets lost.')).toBeInTheDocument()
    expect(screen.getAllByRole('button', { name: 'New folder' })).toHaveLength(1)
  })

  it('has exactly one "Laadi üles" control in Estonian', async () => {
    emptyPersonal()
    renderApp(`${personal}/files`, { locale: 'et' })
    await screen.findByRole('region', { name: 'Tere tulemast, Ada!' })
    expect(screen.getAllByRole('button', { name: /laadi/i })).toHaveLength(1)
    expect(screen.getByRole('button', { name: 'Laadi üles' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Peida tervitus' })).toBeInTheDocument()
  })

  it('offers Files... and Folder...; Folder... opens the folder picker', async () => {
    folderPickSupported(true)
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    const folderInput = screen.getByLabelText('Upload a folder')
    const filesInput = screen.getByLabelText('Upload files')
    const pickFolder = vi.spyOn(folderInput, 'click').mockImplementation(() => {})
    const pickFiles = vi.spyOn(filesInput, 'click').mockImplementation(() => {})
    await user.click(screen.getByRole('button', { name: 'Upload' }))
    const menu = await screen.findByRole('menu')
    expect(within(menu).getAllByRole('menuitem').map((i) => i.textContent)).toEqual(['Files...', 'Folder...'])
    await user.click(within(menu).getByRole('menuitem', { name: 'Folder...' }))
    expect(pickFolder).toHaveBeenCalledTimes(1)
    expect(pickFiles).not.toHaveBeenCalled()
    await user.click(screen.getByRole('button', { name: 'Upload' }))
    await user.click(within(await screen.findByRole('menu')).getByRole('menuitem', { name: 'Files...' }))
    expect(pickFiles).toHaveBeenCalledTimes(1)
  })

  it('hides Folder... where the browser cannot pick a folder', async () => {
    folderPickSupported(false)
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    await user.click(screen.getByRole('button', { name: 'Upload' }))
    const menu = await screen.findByRole('menu')
    expect(within(menu).getAllByRole('menuitem').map((i) => i.textContent)).toEqual(['Files...'])
  })

  it('keeps one order in the root and a subfolder, and no actions in a view-only folder', async () => {
    const root = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    const atRoot = barButtons()
    root.unmount()
    const sub = renderApp(`${personal}/files/${ids.documents}`)
    await screen.findByRole('heading', { level: 1, name: 'Documents' })
    const inSub = barButtons()
    sub.unmount()
    db.nodes.find((n) => n.id === ids.photos)!.my_role = 'view'
    renderApp(`${personal}/files/${ids.photos}`)
    await screen.findByRole('heading', { level: 1, name: 'Photos' })
    await screen.findByText('This folder is empty')
    expect({ atRoot, inSub, viewOnly: barButtons() }).toMatchInlineSnapshot(`
      {
        "atRoot": [
          "New",
          "New folder",
          "Upload",
        ],
        "inSub": [
          "New",
          "New folder",
          "Upload",
        ],
        "viewOnly": [],
      }
    `)
  })

  it('shows one primary button with the details panel open', async () => {
    renderApp(`${personal}/files?node=${ids.notes}`)
    await screen.findByRole('heading', { level: 2, name: 'notes.md' })
    const primaries = document.querySelectorAll('.ui-button-primary, .ui-menu-button-primary')
    expect(Array.from(primaries).map((b) => b.textContent?.trim())).toEqual(['Upload'])
    // The details panel's buttons are secondary.
    expect(screen.getByRole('button', { name: 'Download' })).not.toHaveClass('ui-button-primary')
  })

  it('on the phone, Upload fills the row and New folder is in its menu', async () => {
    folderPickSupported(true)
    phone()
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    expect(barButtons()).toEqual(['Upload'])
    await user.click(screen.getByRole('button', { name: 'Upload' }))
    const menu = await screen.findByRole('menu')
    expect(within(menu).getAllByRole('menuitem').map((i) => i.textContent)).toEqual(['Files...', 'Folder...', 'New folder', 'New project from template'])
    await user.click(within(menu).getByRole('menuitem', { name: 'New folder' }))
    expect(await dialog('New folder')).toBeInTheDocument()
  })

  it('opens the project gallery with the current folder selected', async () => {
    const { user, router } = renderApp(`${personal}/files/${ids.documents}`)
    await user.click(await screen.findByRole('button', { name: 'New' }))
    await user.click(await screen.findByRole('menuitem', { name: 'New project from template' }))
    expect(router.state.location.pathname).toBe(`${personal}/templates`)
    expect(new URLSearchParams(router.state.location.search).get('parent')).toBe(ids.documents)
  })

  it('says files or folders on the drop target', async () => {
    renderApp(`${personal}/files/${ids.photos}`)
    const empty = await screen.findByText('Drag files or a folder here, or use Upload.')
    fireEvent.dragOver(empty, { dataTransfer: { types: ['Files'] } })
    await waitFor(() => expect(screen.getByText('Drop files or folders to upload to Photos')).toBeInTheDocument())
  })
})
