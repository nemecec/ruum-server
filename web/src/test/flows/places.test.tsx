// Where a page belongs and what is left of it when the server fails (card UXWALK2, rows O2, O3, O4,
// O6 and O7 of the walk through every page).
import { screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { appIds } from '../../mocks/apps'
import { databaseState, dbIds } from '../../mocks/databases'
import { db } from '../../mocks/db'
import { issueIds } from '../../mocks/issues'
import { server } from '../../mocks/node'
import { choose, ids, personal, renderApp, team } from '../render'

const guest = `/t/${ids.guest}`
const crumbs = () => screen.findByRole('navigation', { name: 'Breadcrumbs' })
const main = () => within(screen.getByRole('main'))

/** The items of the main navigation that are marked as the current one. */
function marked(): string[] {
  const nav = screen.getByRole('navigation', { name: 'Main' })
  return within(nav)
    .getAllByRole('link')
    .filter((a) => a.getAttribute('aria-current') === 'page')
    .map((a) => a.textContent ?? '')
}

/** The server fails for the GET calls whose path matches, while the returned switch is on. */
function failing(path: RegExp, status = 500) {
  const state = { on: true }
  server.use(
    http.get('*/v1/*', ({ request }) =>
      state.on && path.test(new URL(request.url).pathname)
        ? HttpResponse.json({ error: { code: status === 403 ? 'permission_denied' : 'internal', message: 'Down.' } }, { status })
        : undefined,
    ),
  )
  return state
}

/** The page shows one error note with one "Try again". */
async function oneNote() {
  await waitFor(() => expect(main().getAllByRole('alert')).toHaveLength(1))
  expect(main().getAllByRole('button', { name: 'Try again' })).toHaveLength(1)
}

describe('a file on its own page (O2, O4)', () => {
  it('goes back to its folder, and its name is the main heading', async () => {
    renderApp(`${personal}/item/${ids.report}`)
    expect(await screen.findByRole('heading', { level: 1, name: db.nodes.find((n) => n.id === ids.report)!.name })).toBeInTheDocument()
    expect(await within(await crumbs()).findByRole('link', { name: 'Documents' })).toHaveAttribute('href', `${personal}/files/${ids.documents}`)
    expect(main().queryByRole('link', { name: 'Shared with me' })).toBeNull()
    expect(marked()).toEqual(['Files'])
  })

  it('goes back to Files from the top folder, also from its versions', async () => {
    const { user } = renderApp(`${personal}/item/${ids.notes}`)
    expect(await within(await crumbs()).findByRole('link', { name: 'Files' })).toHaveAttribute('href', `${personal}/files`)
    await choose(user, 'More actions for notes.md', 'Versions')
    expect(await screen.findByRole('heading', { level: 1, name: /notes\.md/ })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Close details' })).toBeNull()
  })

  it('goes back to "Shared with me" when the person cannot open the folder, and does not name it', async () => {
    // "gears.txt" stands alone: its folder is not for this person.
    db.hidden.add(ids.guestDrawings)
    renderApp(`${guest}/item/${ids.guestGears}`)
    expect(await screen.findByRole('heading', { level: 1, name: 'gears.txt' })).toBeInTheDocument()
    const back = await within(await crumbs()).findByRole('link', { name: 'Shared with me' })
    expect(back).toHaveAttribute('href', `${guest}/shared`)
    expect(within(await crumbs()).getAllByRole('link')).toHaveLength(1)
    expect(main().queryByText(/Engine drawings|Projects/)).toBeNull()
    expect(document.body.innerHTML).not.toContain(ids.guestDrawings)
    expect(marked()).toEqual(['Shared with me'])
  })

  it('says nothing about the folder when the server cannot tell', async () => {
    failing(new RegExp(`/nodes/${ids.documents}$`))
    renderApp(`${personal}/item/${ids.report}`)
    expect(await within(await crumbs()).findByRole('link', { name: 'Files' })).toBeInTheDocument()
    expect(main().queryByRole('link', { name: 'Shared with me' })).toBeNull()
    expect(document.body.innerHTML).not.toContain(ids.documents)
  })
})

describe('the versions panel (O3)', () => {
  it('closes with the X of the details, and the focus is in the row again', async () => {
    const { user, router } = renderApp(`${personal}/files`)
    await user.click(await screen.findByRole('button', { name: 'notes.md' }))
    await choose(user, 'More actions for notes.md', 'Versions', await screen.findByRole('complementary', { name: 'Details' }))
    await screen.findByRole('heading', { level: 2, name: /notes\.md/ })
    expect(screen.getByRole('button', { name: 'Back to details' })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Close details' }))
    await waitFor(() => expect(screen.queryByRole('complementary', { name: 'Details' })).toBeNull())
    expect(router.state.location.search).toBe('')
    await waitFor(() => expect(screen.getByRole('button', { name: 'notes.md' })).toHaveFocus())
  })
})

describe('the current place in the navigation (O4)', () => {
  it('is Files for a database', async () => {
    renderApp(`${personal}/databases/${dbIds.garden}`)
    await within(await crumbs()).findByRole('link', { name: 'Documents' })
    expect(marked()).toEqual(['Files'])
  })

  it('is "Shared with me" for a database whose folder the person cannot open, and goes away with the page', async () => {
    db.hidden.add(ids.documents)
    const { user } = renderApp(`${personal}/databases/${dbIds.garden}`)
    await within(await crumbs()).findByRole('link', { name: 'Shared with me' })
    expect(marked()).toEqual(['Shared with me'])
    await user.click(within(screen.getByRole('navigation', { name: 'Main' })).getByRole('link', { name: 'Trash' }))
    await waitFor(() => expect(marked()).toEqual(['Trash']))
  })

  it('is Apps for an issue of an app', async () => {
    renderApp(`${team}/issues/${issueIds.error}`)
    await within(await crumbs()).findByRole('link', { name: 'Apps' })
    expect(marked()).toEqual(['Apps'])
  })
})

describe('the page of one thing when the server fails (O6)', () => {
  it('app: the way back, the title when the app answered, one "Try again" that loads the page', async () => {
    const down = failing(/\/deployments$/)
    const name = db.nodes.find((n) => n.id === appIds.app)?.name ?? 'Garden planner'
    const { user } = renderApp(`${team}/apps/${appIds.app}`)
    await oneNote()
    expect(within(await crumbs()).getByRole('link', { name: 'Apps' })).toHaveAttribute('href', `${team}/apps`)
    expect(screen.getByRole('heading', { level: 1, name })).toBeInTheDocument()
    down.on = false
    await user.click(main().getByRole('button', { name: 'Try again' }))
    expect(await screen.findByRole('navigation', { name: 'App pages' })).toBeInTheDocument()
    expect(main().queryByRole('alert')).toBeNull()
  })

  it('app: the way back stays when the app itself does not answer', async () => {
    failing(/\/v1\/apps\//)
    renderApp(`${team}/apps/${appIds.app}`)
    await oneNote()
    expect(within(await crumbs()).getByRole('link', { name: 'Apps' })).toBeInTheDocument()
    expect(main().queryByRole('heading', { level: 1 })).toBeNull()
  })

  it('database: the name and the folders come from the file tree', async () => {
    databaseState() // The mock puts the databases into the file tree.
    const down = failing(/\/v1\/databases\//)
    const { user } = renderApp(`${personal}/databases/${dbIds.garden}`)
    expect(await screen.findByRole('heading', { level: 1, name: 'garden' })).toBeInTheDocument()
    expect(await within(await crumbs()).findByRole('link', { name: 'Documents' })).toBeInTheDocument()
    await oneNote()
    down.on = false
    await user.click(main().getByRole('button', { name: 'Try again' }))
    expect(await screen.findByRole('navigation', { name: 'Database sections' })).toBeInTheDocument()
  })

  it('database: Files stays when nothing answers', async () => {
    failing(/\/v1\/(databases|nodes)\//)
    renderApp(`${personal}/databases/${dbIds.garden}`)
    await oneNote()
    expect(within(await crumbs()).getByRole('link', { name: 'Files' })).toBeInTheDocument()
  })

  it('folder: the title and the parents are known from the folder before', async () => {
    const { user } = renderApp(`${personal}/files`)
    const row = await screen.findByRole('link', { name: 'Documents' })
    const down = failing(new RegExp(`/nodes/${ids.documents}$`))
    await user.click(row)
    await oneNote()
    expect(screen.getByRole('heading', { level: 1, name: 'Documents' })).toBeInTheDocument()
    expect(within(await crumbs()).getByRole('link', { name: 'Files' })).toBeInTheDocument()
    down.on = false
    await user.click(main().getByRole('button', { name: 'Try again' }))
    expect(await screen.findByRole('button', { name: 'Upload' })).toBeInTheDocument()
    expect(main().queryByRole('alert')).toBeNull()
  })

  it('folder: a link to it keeps the way back to Files', async () => {
    failing(new RegExp(`/nodes/${ids.documents}$`))
    renderApp(`${personal}/files/${ids.documents}`)
    await oneNote()
    expect(within(await crumbs()).getByRole('link', { name: 'Files' })).toHaveAttribute('href', `${personal}/files`)
  })

  it('folder: one that the person may not open is not named', async () => {
    const { user } = renderApp(`${personal}/files`)
    const row = await screen.findByRole('link', { name: 'Documents' })
    failing(new RegExp(`/nodes/${ids.documents}$`), 403)
    await user.click(row)
    await waitFor(() => expect(main().getAllByRole('alert')).toHaveLength(1))
    expect(within(await crumbs()).getByRole('link', { name: 'Files' })).toBeInTheDocument()
    expect(main().queryByText('Documents')).toBeNull()
  })

  it('issue: the way back to the issues', async () => {
    const down = failing(/\/v1\/issues\//)
    const { user } = renderApp(`${team}/issues/${issueIds.error}`)
    await oneNote()
    expect(within(await crumbs()).getByRole('link', { name: 'Issues' })).toHaveAttribute('href', `${team}/issues`)
    down.on = false
    await user.click(main().getByRole('button', { name: 'Try again' }))
    expect(await screen.findByRole('heading', { level: 1 })).toBeInTheDocument()
  })

  it('issue: a failed reload after a change keeps the issue on the page', async () => {
    const { user } = renderApp(`${team}/issues/${issueIds.error}`)
    const title = (await screen.findByRole('heading', { level: 1 })).textContent!
    failing(new RegExp(`/v1/issues/${issueIds.error}$`))
    await user.selectOptions(await screen.findByRole('combobox', { name: 'Status' }), 'closed')
    await oneNote()
    expect(screen.getByRole('heading', { level: 1, name: title })).toBeInTheDocument()
  })
})

describe('the apps page when the server fails (O7)', () => {
  it('shows one note, and its "Try again" loads the apps and the trash again', async () => {
    const down = failing(/\/v1\/(apps|trash|search|nodes.*)$/)
    const { user } = renderApp(`${team}/apps`)
    await screen.findByRole('heading', { level: 1, name: 'Apps' })
    await waitFor(() => expect(main().getAllByRole('alert').length).toBeGreaterThan(0))
    // Both reads have failed by now: the second note would be there.
    await new Promise((r) => setTimeout(r, 200))
    await oneNote()
    down.on = false
    await user.click(main().getByRole('button', { name: 'Try again' }))
    expect(await screen.findByRole('link', { name: 'Garden planner' })).toBeInTheDocument()
    expect(main().queryByRole('alert')).toBeNull()
  })
})
