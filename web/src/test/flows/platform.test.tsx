// The Ruum admin console (card ADMIN-1): only platform admins see it; an admin changes the
// approvals of a space with a reason.

import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { db } from '../../mocks/db'
import { MOCK_SIGN_IN_ID, platformChanges, setPlatformAdmin, setStaleSignIn } from '../../mocks/platform'
import { dialog, ids, personal, renderApp } from '../render'
import { recordRequests } from '../requests'

describe('Ruum admin console', () => {
  it('is not in the navigation of a person who is not a platform admin, and says why', async () => {
    const seen = recordRequests()
    const { router } = renderApp(`${personal}/files`)
    expect(await screen.findByRole('link', { name: 'Space settings' })).toBeInTheDocument()
    // The shell asked, without the tenant header (the console spans spaces), and shows no link.
    await waitFor(() => expect(seen.some((r) => r.path === '/v1/platform/access')).toBe(true))
    expect(seen.find((r) => r.path === '/v1/platform/access')!.headers.has('Ruum-Tenant')).toBe(false)
    expect(await screen.findByRole('link', { name: 'Shared with me' })).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: 'Ruum admin' })).not.toBeInTheDocument()

    await router.navigate('/platform')
    await waitFor(() => expect(router.state.location.pathname).toBe(`${personal}/platform`))
    expect(await screen.findByRole('heading', { name: 'Ruum admin' })).toBeInTheDocument()
    expect(await screen.findByText(/You are not a Ruum admin/)).toBeInTheDocument()
    expect(screen.getByRole('textbox', { name: 'ID of this sign-in' })).toHaveValue(MOCK_SIGN_IN_ID)
    expect(screen.queryByRole('table')).not.toBeInTheDocument()
    expect(screen.queryByRole('link', { name: 'Ruum admin' })).not.toBeInTheDocument()
  })

  it('lets a platform admin turn public apps on for a space, with a reason', async () => {
    setPlatformAdmin(true)
    const { user } = renderApp(`${personal}/files`)
    await user.click(await screen.findByRole('link', { name: 'Ruum admin' }))
    const table = await screen.findByRole('table', { name: 'All spaces' })
    const bakery = within(table).getByRole('rowheader', { name: 'Tallinn Bakery' }).closest('tr')!
    expect(within(bakery).getAllByText('On')).toHaveLength(1)
    const team = within(table).getByRole('rowheader', { name: 'Analytical Engines' }).closest('tr')!
    expect(within(team).getAllByText('Off')).toHaveLength(2)

    await user.click(within(team).getByRole('button', { name: 'Change the approvals of Analytical Engines' }))
    const d = await dialog('Approvals of Analytical Engines')
    const save = within(d).getByRole('button', { name: 'Save' })
    // Nothing changed yet, and no reason: Save waits.
    expect(save).toBeDisabled()
    await user.click(within(d).getByRole('checkbox', { name: 'Public apps' }))
    expect(save).toBeDisabled()
    await user.type(within(d).getByRole('textbox', { name: 'Reason' }), '  Known customer, site checked ')
    await user.click(save)

    expect(await screen.findByText('Saved: the approvals of Analytical Engines.')).toBeInTheDocument()
    expect(platformChanges()).toEqual([{ tenant: ids.team, change: { public_apps: true, reason: 'Known customer, site checked' } }])
    await waitFor(() => {
      const row = within(screen.getByRole('table', { name: 'All spaces' })).getByRole('rowheader', { name: 'Analytical Engines' }).closest('tr')!
      expect(within(row).getAllByText('On')).toHaveLength(1)
    })
  })

  it('asks an admin with an old sign-in to sign in again', async () => {
    setPlatformAdmin(true)
    setStaleSignIn(true)
    const { user } = renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'All spaces' })
    await user.click(within(table).getByRole('button', { name: 'Change the approvals of Analytical Engines' }))
    const d = await dialog('Approvals of Analytical Engines')
    await user.click(within(d).getByRole('checkbox', { name: 'Custom domains' }))
    await user.type(within(d).getByRole('textbox', { name: 'Reason' }), 'checked')
    await user.click(within(d).getByRole('button', { name: 'Save' }))
    expect(await within(d).findByRole('alert')).toHaveTextContent('Changes need a sign-in from the last hour.')
    expect(within(d).getByRole('link', { name: 'Sign in again' })).toHaveAttribute('href', expect.stringContaining('/v1/auth/login?'))
    expect(within(d).getByRole('link', { name: 'Sign in again' }).getAttribute('href')).toContain(encodeURIComponent('/platform'))
    expect(platformChanges()).toEqual([])
  })

  it('shows the console in Estonian', async () => {
    setPlatformAdmin(true)
    db.preferences = { locale: 'et' }
    renderApp(`${personal}/platform`)
    expect(await screen.findByRole('heading', { name: 'Ruum-administraator' })).toBeInTheDocument()
    expect(await screen.findByRole('table', { name: 'Kõik ruumid' })).toBeInTheDocument()
    expect(screen.getByRole('columnheader', { name: 'Avalikud rakendused' })).toBeInTheDocument()
  })
})
