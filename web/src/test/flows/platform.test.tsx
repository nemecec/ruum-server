// The Ruum admin console (card ADMIN-1): only platform admins see it; an admin changes the
// approvals of a space with a reason. Card ADMIN-2: each row tells its space apart (the owner's
// verified email, the app address, the space ID with a copy button).

import { screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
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
    const bakery = within(table).getByRole('rowheader', { name: /^Tallinn Bakery/ }).closest('tr')!
    expect(within(bakery).getAllByText('On')).toHaveLength(1)
    const team = within(table).getByRole('rowheader', { name: /^Analytical Engines/ }).closest('tr')!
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
      const row = within(screen.getByRole('table', { name: 'All spaces' })).getByRole('rowheader', { name: /^Analytical Engines/ }).closest('tr')!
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

  it('tells two personal spaces with the same name apart (P-151)', async () => {
    setPlatformAdmin(true)
    const { user } = renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'All spaces' })
    expect(within(table).getByRole('columnheader', { name: 'App address' })).toBeInTheDocument()
    expect(within(table).getByRole('columnheader', { name: 'ID' })).toBeInTheDocument()
    const adas = within(table).getAllByRole('rowheader', { name: /^Ada Lovelace/ })
    expect(adas).toHaveLength(2)
    const [mine, other] = adas.map((h) => h.closest('tr')!)
    // The owner's verified email under the name, the app address and the end of the ID.
    expect(within(mine).getByText(/ada@example.com/)).toBeInTheDocument()
    expect(within(mine).getAllByText('ws-s65t4m').length).toBeGreaterThan(0)
    expect(within(mine).getAllByText(`…${ids.personal.slice(-8)}`).length).toBeGreaterThan(0)
    expect(within(other).getByText('Personal space · ada.lovelace@example.org')).toBeInTheDocument()
    expect(within(other).getAllByText('Not set yet').length).toBeGreaterThan(0)
    expect(within(other).getAllByText('…0000a9e2').length).toBeGreaterThan(0)
    // Both are personal spaces with the plain name; the kind is a column of its own.
    expect(within(mine).getByText('Personal space · ada@example.com')).toBeInTheDocument()
    // The copy button copies the whole ID.
    await user.click(within(other).getByRole('button', { name: 'Copy the ID of Ada Lovelace' }))
    expect(await navigator.clipboard.readText()).toBe('0190a000-0000-7000-8000-00000000a9e2')
    expect(await screen.findByText('Copied: 0190a000-0000-7000-8000-00000000a9e2')).toBeInTheDocument()
    // An email that is not verified is not shown; a team space says how many owners it has.
    const jaan = within(table).getByRole('rowheader', { name: /^Jaan Kask/ })
    expect(within(jaan).getByText('Personal space · Jaan Kask (email not verified)')).toBeInTheDocument()
    const bakery = within(table).getByRole('rowheader', { name: /^Tallinn Bakery/ })
    expect(within(bakery).getByText('Team space · mari@example.ee and 2 more owners')).toBeInTheDocument()
  })

  it('still lists the spaces when a server of the previous release answers without owners', async () => {
    // During a rolling update (design 12.7) a tab with this web app can reach a server that does
    // not send `owners` and `owner_count` yet: the row shows the kind only, the page does not fail.
    setPlatformAdmin(true)
    server.use(
      http.get('/v1/platform/tenants', () =>
        HttpResponse.json({
          items: [
            {
              id: '0190a000-0000-7000-8000-00000000b001',
              name: 'Old Answer Space',
              kind: 'team',
              plan: 'team',
              region: 'hel1',
              created_at: '2026-11-20T10:00:00Z',
              app_slug: null,
              app_approval: { public_apps: false, custom_domains: false },
            },
          ],
          next_cursor: null,
        }),
      ),
    )
    renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'All spaces' })
    const row = within(table).getByRole('rowheader', { name: /^Old Answer Space/ })
    expect(within(row).getByText('Team space')).toBeInTheDocument()
    expect(within(row).queryByText(/owner/)).not.toBeInTheDocument()
  })

  it('shows the console in Estonian', async () => {
    setPlatformAdmin(true)
    db.preferences = { locale: 'et' }
    renderApp(`${personal}/platform`)
    expect(await screen.findByRole('heading', { name: 'Ruum-administraator' })).toBeInTheDocument()
    expect(await screen.findByRole('table', { name: 'Kõik ruumid' })).toBeInTheDocument()
    expect(screen.getByRole('columnheader', { name: 'Avalikud rakendused' })).toBeInTheDocument()
    expect(screen.getByRole('columnheader', { name: 'Rakenduste aadress' })).toBeInTheDocument()
    const jaan = screen.getByRole('rowheader', { name: /^Jaan Kask/ })
    expect(within(jaan).getByText('Isiklik ruum · Jaan Kask (e-post kinnitamata)')).toBeInTheDocument()
  })
})
