// The picker selection pattern and the new-app flow that cannot strand the person (card UX-3,
// docs/ux/design-system.md 4.12.1, rule R4; docs/ux/apps/screens.md A2b).
import { screen, waitFor, within } from '@testing-library/react'
import axe from 'axe-core'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { appIds } from '../../mocks/apps'
import { byUser, db, ids } from '../../mocks/db'
import { server } from '../../mocks/node'
import { choose, dialog, personal, renderApp, team } from '../render'
import { recordRequests } from '../requests'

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

async function openNewApp(user: ReturnType<typeof renderApp>['user'], name = 'New app') {
  await user.click(await screen.findByRole('button', { name }))
  return dialog(name)
}

async function expectNoAxeViolations() {
  const result = await axe.run(document.body, { rules: { 'color-contrast': { enabled: false } } })
  const bad = result.violations.filter((v) => v.impact === 'serious' || v.impact === 'critical').map((v) => `${v.id}: ${v.help}`)
  expect(bad).toEqual([])
}

describe('new-app picker (card UX-3)', () => {
  it('selects a folder with a click and makes the app from it, not from the folder it is in', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${team}/apps`)
    const d = await openNewApp(user)
    // The folder you are in is the first row, and is selected.
    const here = await within(d).findByRole('radio', { name: 'Files (this folder)' })
    expect(here).toHaveAttribute('aria-checked', 'true')
    const site = await within(d).findByRole('radio', { name: 'Garden site' })
    await user.click(site)
    expect(site).toHaveAttribute('aria-checked', 'true')
    expect(here).toHaveAttribute('aria-checked', 'false')
    // A click selects: the picker is still at the top.
    expect(within(within(d).getByRole('navigation', { name: 'Folder path' })).getByText('Files')).toHaveAttribute('aria-current', 'location')
    await user.click(await within(d).findByRole('button', { name: 'Use “Garden site”' }))
    expect(await within(d).findByText('From the folder Garden site.')).toBeInTheDocument()
    // One folder, two apps: the person hears about the first one (finding C5).
    expect(within(d).getByText(/^This folder already has the app “Garden planner”/)).toBeInTheDocument()
    expect(within(d).getByRole('link', { name: 'Open “Garden planner”' })).toHaveAttribute('href', `${team}/apps/${appIds.app}`)
    await user.clear(within(d).getByLabelText('App name'))
    await user.type(within(d).getByLabelText('App name'), 'Garden copy')
    await user.click(within(d).getByRole('button', { name: 'Make the app' }))
    await waitFor(() => expect(d).not.toBeInTheDocument())
    const create = seen.find((r) => r.method === 'POST' && r.path === '/v1/apps')
    expect(create?.body).toEqual({ parent_id: appIds.site, name: 'Garden copy' })
    const deploy = seen.find((r) => r.method === 'POST' && r.path.endsWith('/deployments'))
    expect(deploy?.body).toEqual({ source: { kind: 'folder', node_id: appIds.site } })
  })

  it('marks folders with app.yaml and apps, and shows the files inside greyed', async () => {
    const { user } = renderApp(`${team}/apps`)
    const d = await openNewApp(user)
    const site = await within(d).findByRole('radio', { name: 'Garden site' })
    await waitFor(() => expect(site).toHaveTextContent('has app.yaml'))
    expect(site).toHaveTextContent('App “Garden planner”')
    await user.click(within(d).getByRole('button', { name: 'Open Garden site' }))
    expect(await within(d).findByText('app.yaml')).toBeInTheDocument()
    expect(within(d).getByText('index.html')).toBeInTheDocument()
    // Files are no choices.
    expect(within(d).queryByRole('radio', { name: /app\.yaml|index\.html/ })).not.toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: /app\.yaml|index\.html/ })).not.toBeInTheDocument()
    // The folder you are in now is selected, with its badges.
    const here = within(d).getByRole('radio', { name: 'Garden site (this folder)' })
    expect(here).toHaveAttribute('aria-checked', 'true')
    expect(here).toHaveTextContent('has app.yaml')
    expect(within(d).getByRole('button', { name: 'Use “Garden site”' })).toBeEnabled()
  })

  it('warns on the top folder of the space before the next step, and fills the name from the space', async () => {
    const root = db.nodes.find((n) => n.id === ids.teamRoot)!
    db.nodes.push({ ...root, id: crypto.randomUUID(), parent_id: ids.teamRoot, name: 'app.yaml', kind: 'file', type: 'application/yaml', head_version: crypto.randomUUID() })
    const { user } = renderApp(`${team}/apps`)
    const d = await openNewApp(user)
    expect(await within(d).findByText(/^This is the top folder of Analytical Engines/)).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Use “Files”' }))
    expect(await within(d).findByLabelText('App name')).toHaveValue('Analytical Engines')
  })

  it('checks the name on submit instead of turning the button off', async () => {
    folder('Plant site', ['app.yaml', 'index.html'])
    const seen = recordRequests()
    const { user } = renderApp(`${team}/apps`)
    const d = await openNewApp(user)
    await user.click(await within(d).findByRole('radio', { name: 'Plant site' }))
    await user.click(await within(d).findByRole('button', { name: 'Use “Plant site”' }))
    const field = await within(d).findByLabelText('App name')
    await user.clear(field)
    const submit = within(d).getByRole('button', { name: 'Make the app' })
    expect(submit).toBeEnabled()
    await user.click(submit)
    expect(await within(d).findByText('Give the app a name.')).toBeInTheDocument()
    expect(field).toHaveFocus()
    expect(field).toHaveAttribute('aria-invalid', 'true')
    expect(seen.some((r) => r.method === 'POST' && r.path === '/v1/apps')).toBe(false)
    // "Change" goes back to the picker.
    await user.click(within(d).getByRole('button', { name: 'Change' }))
    expect(await within(d).findByRole('radio', { name: 'Files (this folder)' })).toBeInTheDocument()
  })

  it('keeps an app whose first preview fails: the dialog closes, the app page opens, the list has the app', async () => {
    folder('Late site', ['app.yaml', 'index.html'])
    // The folder changed between the pick and the preview: the server finds no app.yaml.
    server.use(
      http.post('*/v1/apps/:id/deployments', () =>
        HttpResponse.json({ error: { code: 'validation_failed', message: 'the archive has no app.yaml at its root', hint: 'put app.yaml at the root of the archive or folder' } }, { status: 422 }),
      ),
    )
    const { user, router } = renderApp(`${team}/apps`)
    const d = await openNewApp(user)
    await user.click(await within(d).findByRole('radio', { name: 'Late site' }))
    await user.click(await within(d).findByRole('button', { name: 'Use “Late site”' }))
    await user.clear(await within(d).findByLabelText('App name'))
    await user.type(within(d).getByLabelText('App name'), 'Late app')
    await user.click(within(d).getByRole('button', { name: 'Make the app' }))
    await waitFor(() => expect(d).not.toBeInTheDocument())
    const made = db.nodes.find((n) => n.type === 'webapp' && n.name === 'Late app')!
    expect(router.state.location.pathname).toBe(`${team}/apps/${made.id}`)
    expect(await screen.findByRole('heading', { name: 'Late app', level: 1 })).toBeInTheDocument()
    expect(
      await screen.findByText(
        "Made “Late app”, but its preview didn't start. The folder “Late site” has no app.yaml at its top level. Fix the files in the folder, then make a preview on this page.",
      ),
    ).toBeInTheDocument()
    expect(document.body.textContent).not.toMatch(/archive/i)
    // The page offers the new try.
    expect(screen.getAllByRole('button', { name: 'Make a preview' }).length).toBeGreaterThan(0)
    // The list has the app.
    await user.click(within(screen.getByRole('navigation', { name: 'Main' })).getByRole('link', { name: 'Apps' }))
    expect(await screen.findByRole('link', { name: 'Late app' })).toBeInTheDocument()
  })

  it('gives the reference of a server error when the first preview fails', async () => {
    folder('Down site', ['app.yaml'])
    server.use(
      http.post('*/v1/apps/:id/deployments', () =>
        HttpResponse.json({ error: { code: 'internal', message: 'boom at line 3', reference: '01HZY3K7QW' } }, { status: 500 }),
      ),
    )
    const { user } = renderApp(`${team}/apps`)
    const d = await openNewApp(user)
    await user.click(await within(d).findByRole('radio', { name: 'Down site' }))
    await user.click(await within(d).findByRole('button', { name: 'Use “Down site”' }))
    await user.click(await within(d).findByRole('button', { name: 'Make the app' }))
    expect(await screen.findByText(/^Made “Down site”, but its preview didn't start\. .*01HZY3K7QW/)).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('boom at line 3')
  })

  it('keeps the button off when the chosen folder cannot be read (the check fails closed)', async () => {
    const id = folder('Unreadable site', ['app.yaml'])
    server.use(http.get(`*/v1/nodes/${id}/children`, () => HttpResponse.json({ error: { code: 'internal', message: 'down', reference: '01HZY3K7QW' } }, { status: 500 })))
    const { user } = renderApp(`${team}/apps`)
    const d = await openNewApp(user)
    await user.click(await within(d).findByRole('radio', { name: 'Unreadable site' }))
    expect(await within(d).findByText(/01HZY3K7QW/)).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Use “Unreadable site”' })).toBeDisabled()
    // Another folder's error does not count for the next one, nor the other way round.
    await user.click(within(d).getByRole('radio', { name: 'Garden site' }))
    expect(await within(d).findByRole('button', { name: 'Use “Garden site”' })).toBeEnabled()
    expect(within(d).queryByText(/01HZY3K7QW/)).not.toBeInTheDocument()
  })

  it('never puts the message of an unknown error code into the toast', async () => {
    folder('Odd site', ['app.yaml'])
    server.use(
      http.post('*/v1/apps/:id/deployments', () => HttpResponse.json({ error: { code: 'brand_new_code', message: 'internal detail xyz' } }, { status: 409 })),
    )
    const { user } = renderApp(`${team}/apps`)
    const d = await openNewApp(user)
    await user.click(await within(d).findByRole('radio', { name: 'Odd site' }))
    await user.click(await within(d).findByRole('button', { name: 'Use “Odd site”' }))
    await user.click(await within(d).findByRole('button', { name: 'Make the app' }))
    expect(await screen.findByText(/^Made “Odd site”, but its preview didn't start\. Ruum couldn't do this just now\./)).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('internal detail xyz')
  })

  it('speaks Estonian: the button names the folder', async () => {
    db.preferences = { locale: 'et' }
    const { user } = renderApp(`${team}/apps`)
    const d = await openNewApp(user, 'Uus rakendus')
    await user.click(await within(d).findByRole('radio', { name: 'Garden site' }))
    expect(await within(d).findByRole('button', { name: 'Kasuta kausta „Garden site“' })).toBeInTheDocument()
    await waitFor(() => expect(within(d).getByRole('radio', { name: 'Garden site' })).toHaveTextContent('app.yaml olemas'))
    expect(within(d).getByRole('radio', { name: 'Garden site' })).toHaveTextContent('Rakendus „Garden planner“')
  })
})

describe('move picker (card UX-3)', () => {
  async function openMove() {
    const app = renderApp(`${personal}/files`)
    await app.user.click(await screen.findByRole('button', { name: 'Details of notes.md' }))
    await choose(app.user, 'More actions for notes.md', 'Move', await screen.findByRole('region', { name: 'notes.md' }))
    return { ...app, d: await dialog('Move notes.md') }
  }

  it('names the target on the button; the folder the item is in can be chosen but says it is already there', async () => {
    const { user, d } = await openMove()
    const here = await within(d).findByRole('radio', { name: 'Files (this folder)' })
    expect(here).toHaveAttribute('aria-checked', 'true')
    expect(within(d).getByText("It's already here.")).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Move to “Files”' })).toBeDisabled()
    await user.click(within(d).getByRole('radio', { name: 'Photos' }))
    expect(within(d).queryByText("It's already here.")).not.toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Move to “Photos”' })).toBeEnabled()
    // Move shows no files.
    expect(within(d).queryByText('plan.txt')).not.toBeInTheDocument()
  })

  it('works with the keyboard: Tab reaches the list, arrows move, Space selects, Enter opens', async () => {
    const { user, d } = await openMove()
    const here = await within(d).findByRole('radio', { name: 'Files (this folder)' })
    for (let i = 0; i < 80 && document.activeElement !== here; i++) await user.tab()
    expect(here).toHaveFocus()
    const radios = within(d).getAllByRole('radio')
    await user.keyboard('{ArrowDown}')
    expect(radios[1]).toHaveFocus()
    expect(radios[1]).toHaveAttribute('aria-checked', 'false')
    // The tab stop moves with the focus (roving tabindex), not only with the selection.
    expect(radios[1]).toHaveAttribute('tabindex', '0')
    expect(here).toHaveAttribute('tabindex', '-1')
    await user.keyboard(' ')
    expect(radios[1]).toHaveAttribute('aria-checked', 'true')
    const name = radios[1].textContent!
    expect(within(d).getByRole('button', { name: `Move to “${name}”` })).toBeEnabled()
    await user.keyboard('{Enter}')
    expect(await within(d).findByRole('radio', { name: `${name} (this folder)` })).toHaveAttribute('aria-checked', 'true')
    await expectNoAxeViolations()
  })

  it('opens a folder with a double click', async () => {
    const { user, d } = await openMove()
    await user.dblClick(await within(d).findByRole('radio', { name: 'Photos' }))
    expect(await within(d).findByRole('radio', { name: 'Photos (this folder)' })).toBeInTheDocument()
  })

  it('speaks Estonian', async () => {
    db.preferences = { locale: 'et' }
    const app = renderApp(`${personal}/files`)
    await app.user.click(await screen.findByRole('button', { name: 'Üksikasjad: notes.md' }))
    const region = await screen.findByRole('region', { name: 'notes.md' })
    await choose(app.user, /^Veel/, 'Teisalda', region)
    const d = await dialog('Teisalda notes.md')
    await app.user.click(await within(d).findByRole('radio', { name: 'Photos' }))
    expect(within(d).getByRole('button', { name: 'Teisalda kausta „Photos“' })).toBeEnabled()
  })
})
