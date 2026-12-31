// Flow tests for the Database Backups tab (D-4, card U-4c).
import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { databaseState, dbIds } from '../../mocks/databases'
import { dialog, personal, renderApp } from '../render'
import { recordRequests } from '../requests'

const backups = `${personal}/databases/${dbIds.garden}/backups`

describe('database Backups tab (D-4, card U-4c)', () => {
  it('lists restore points, states point-in-time is unavailable, and creates a named restore point', async () => {
    const seen = recordRequests()
    const { user } = renderApp(backups)

    expect(
      await screen.findByText(
        "Point-in-time restore to an exact timestamp isn't available yet. You can restore from any restore point listed below.",
      ),
    ).toBeInTheDocument()
    expect(screen.getByText('Before plant import')).toBeInTheDocument()
    expect(screen.getByText('Before agent write access')).toBeInTheDocument()
    expect(screen.getByText('Restore points stay for 7 days.')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Name this moment' }))
    const d = await dialog('Name this moment')
    await user.type(within(d).getByLabelText('Name'), 'Before spring cleanup')
    await user.click(within(d).getByRole('button', { name: 'Save restore point' }))

    expect(await screen.findByText('Saved restore point Before spring cleanup.')).toBeInTheDocument()
    expect(await screen.findByText('Before spring cleanup')).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path.endsWith('/restore-points'))
    expect(post?.body).toEqual({ label: 'Before spring cleanup' })
  })

  it('restores a restore point into a new database and navigates to it', async () => {
    const seen = recordRequests()
    const { user, router } = renderApp(backups)
    await screen.findByText('Before plant import')

    const restoreBtns = screen.getAllByRole('button', { name: /^Restore from / })
    await user.click(restoreBtns[0])
    const d = await dialog('Restore garden')
    await user.type(within(d).getByLabelText('New database name (optional)'), 'garden copy')
    await user.click(within(d).getByRole('button', { name: 'Restore into new database' }))

    expect(await screen.findByText('Started restoring into garden copy.')).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path.endsWith('/restore'))
    expect(post?.body).toMatchObject({ target: 'new_node', name: 'garden copy' })
    await waitFor(() => expect(router.state.location.pathname).not.toBe(backups))
    expect(await screen.findByRole('heading', { name: 'garden copy', level: 1 })).toBeInTheDocument()
  })

  it('requires explicit confirmation before replacing the database in place', async () => {
    const seen = recordRequests()
    const { user } = renderApp(backups)
    await screen.findByText('Before plant import')

    const restoreBtns = screen.getAllByRole('button', { name: /^Restore from / })
    await user.click(restoreBtns[0])
    const d = await dialog('Restore garden')
    await user.click(within(d).getByRole('radio', { name: 'Replace garden in place' }))

    expect(
      within(d).getByText(
        "This replaces garden's current data. Queries pause while it runs. Ruum saves a safety restore point of the current state first.",
      ),
    ).toBeInTheDocument()
    const confirmBtn = within(d).getByRole('button', { name: 'Replace database' })
    expect(confirmBtn).toBeDisabled()

    await user.click(within(d).getByRole('checkbox', { name: "I understand this replaces garden's current data." }))
    expect(confirmBtn).toBeEnabled()
    await user.click(confirmBtn)

    expect(await screen.findByText('Started replacing garden from the restore point.')).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path.endsWith('/restore'))
    expect(post?.body).toMatchObject({ target: 'in_place' })
    expect(await screen.findByText('Before restore')).toBeInTheDocument()
  })

  it('hides actions the person cannot do', async () => {
    const s = databaseState()
    s.databases[0].my_permissions = { ...s.databases[0].my_permissions!, query_write: false, change_schema: false }
    renderApp(backups)
    await screen.findByText('Before plant import')
    expect(screen.queryByRole('button', { name: 'Name this moment' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^Restore from / })).not.toBeInTheDocument()
  })

  it('says restore points are unavailable for SQLite databases, without asking the server', async () => {
    const seen = recordRequests()
    const s = databaseState()
    s.databases[0].manifest.engine = 'sqlite'
    renderApp(backups)
    expect(await screen.findByText("Restore points aren't available for SQLite databases yet.")).toBeInTheDocument()
    // The server answers 409 for an engine without restore points: the tab never asks, so no error shows.
    expect(seen.some((r) => r.path.includes('/restore-points'))).toBe(false)
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Name this moment' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /^Restore from / })).not.toBeInTheDocument()
  })

  it('marks hidden and bidirectional characters in restore point labels and database names', async () => {
    const s = databaseState()
    s.databases[0].node.name = 'gar\u202Eden'
    s.restorePoints[0].label = 'Before \u202Eimport\u200B'
    const { user } = renderApp(backups)

    expect(await screen.findByText('Before \u27E8U+202E\u27E9import\u27E8U+200B\u27E9')).toBeInTheDocument()
    const tab = screen.getByRole('region', { name: 'Backups' })
    expect(tab.textContent).not.toMatch(/[\u202E\u200B]/)

    await user.click(screen.getByRole('button', { name: 'Name this moment' }))
    const createDialog = await dialog('Name this moment')
    expect(within(createDialog).getByText(/gar\u27E8U\+202E\u27E9den/)).toBeInTheDocument()
    expect(createDialog.textContent).not.toMatch(/[\u202E\u200B]/)
    await user.click(within(createDialog).getByRole('button', { name: 'Cancel' }))

    const restoreBtns = screen.getAllByRole('button', { name: /^Restore from / })
    await user.click(restoreBtns[0])
    const restoreDialog = await dialog('Restore gar\u27E8U+202E\u27E9den')
    expect(
      within(restoreDialog).getByText(/Before \u27E8U\+202E\u27E9import\u27E8U\+200B\u27E9/),
    ).toBeInTheDocument()
    await user.click(
      within(restoreDialog).getByRole('radio', { name: 'Replace gar\u27E8U+202E\u27E9den in place' }),
    )
    expect(
      within(restoreDialog).getByRole('checkbox', {
        name: "I understand this replaces gar\u27E8U+202E\u27E9den's current data.",
      }),
    ).toBeInTheDocument()
    expect(restoreDialog.textContent).not.toMatch(/[\u202E\u200B]/)
  })
})
