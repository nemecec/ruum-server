// The Ruum admin console (card ADMIN-1): only platform admins see it; an admin changes the
// approvals of a space with a reason. Card ADMIN-2: each row tells its space apart (the owner's
// verified email, the app address, the space ID with a copy button). Card PLAN-ADMIN: an admin
// sets a space's plan with a reason; a smaller plan is refused over a limit and needs the
// confirmation of its lower limits.

import { screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
import { MOCK_SIGN_IN_ID, platformChanges, platformPlanChanges, setNoVersionGrace, setPlatformAdmin, setPlatformTenantPlan, setStaleSignIn } from '../../mocks/platform'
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

  it('lets a platform admin set a larger plan, with a reason', async () => {
    setPlatformAdmin(true)
    const { user } = renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'All spaces' })
    const jaan = within(table).getByRole('rowheader', { name: /^Jaan Kask/ }).closest('tr')!
    await user.click(within(jaan).getAllByRole('button', { name: 'Change plan for Jaan Kask' })[0])
    const d = await dialog('Plan of Jaan Kask')
    expect(within(d).getByText('Current plan: Free. The new limits apply at once.')).toBeInTheDocument()
    const save = within(d).getByRole('button', { name: 'Save' })
    expect(save).toBeDisabled()
    await user.selectOptions(within(d).getByRole('combobox', { name: 'Plan' }), 'personal')
    expect(save).toBeDisabled()
    await user.type(within(d).getByRole('textbox', { name: 'Reason' }), ' Pays for Personal ')
    await user.click(save)
    // Free keeps versions without a count; Personal keeps at most 100 per file: the dialog says so first.
    const alert = await within(d).findByRole('alert')
    expect(within(alert).getByText('Versions kept per file: no limit → 100')).toBeInTheDocument()
    // Card PLAN-2: the old history stays for 30 days, and the dialog names the date.
    const kept = new Date(Date.now() + 30 * 24 * 60 * 60 * 1000)
    const day = new Intl.DateTimeFormat('en', { year: 'numeric', month: 'short', day: 'numeric' }).format(kept)
    expect(
      within(alert).getByText(`Older versions stay until ${day}; after that date, they are deleted at the next save of each file.`),
    ).toBeInTheDocument()
    expect(platformPlanChanges()).toEqual([])
    await user.click(within(d).getByRole('button', { name: 'Change anyway' }))
    expect(await screen.findByText('Saved: Jaan Kask is on the Personal plan now.')).toBeInTheDocument()
    expect(platformPlanChanges()).toEqual([
      { tenant: '0190a000-0000-7000-8000-00000000b7c3', change: { plan: 'personal', reason: 'Pays for Personal', confirmation: 'free>personal:version_count=null>100' } },
    ])
    await waitFor(() => {
      const row = within(screen.getByRole('table', { name: 'All spaces' })).getByRole('rowheader', { name: /^Jaan Kask/ }).closest('tr')!
      expect(within(row).getAllByText('Personal').length).toBeGreaterThan(0)
    })
  })

  it('refuses a smaller plan while the space holds more than it allows', async () => {
    setPlatformAdmin(true)
    const { user } = renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'All spaces' })
    const bakery = within(table).getByRole('rowheader', { name: /^Tallinn Bakery/ }).closest('tr')!
    await user.click(within(bakery).getAllByRole('button', { name: 'Change plan for Tallinn Bakery' })[0])
    const d = await dialog('Plan of Tallinn Bakery')
    await user.selectOptions(within(d).getByRole('combobox', { name: 'Plan' }), 'free')
    await user.type(within(d).getByRole('textbox', { name: 'Reason' }), 'stopped paying')
    await user.click(within(d).getByRole('button', { name: 'Save' }))
    const alert = await within(d).findByRole('alert')
    expect(alert).toHaveTextContent('Tallinn Bakery holds more than the Free plan allows.')
    expect(within(alert).getByText('Members: 3, the plan allows 1')).toBeInTheDocument()
    // No way past it: Save stays off until another plan is chosen.
    expect(within(d).getByRole('button', { name: 'Save' })).toBeDisabled()
    expect(within(d).queryByRole('button', { name: 'Change anyway' })).not.toBeInTheDocument()
    expect(platformPlanChanges()).toEqual([])
  })

  it('lists the lower limits of a smaller plan and changes it only when confirmed', async () => {
    setPlatformAdmin(true)
    const { user } = renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'All spaces' })
    const team = within(table).getByRole('rowheader', { name: /^Analytical Engines/ }).closest('tr')!
    await user.click(within(team).getAllByRole('button', { name: 'Change plan for Analytical Engines' })[0])
    const d = await dialog('Plan of Analytical Engines')
    await user.selectOptions(within(d).getByRole('combobox', { name: 'Plan' }), 'personal')
    await user.type(within(d).getByRole('textbox', { name: 'Reason' }), 'one person left')
    await user.click(within(d).getByRole('button', { name: 'Save' }))
    const alert = await within(d).findByRole('alert')
    expect(alert).toHaveTextContent('The Personal plan has lower limits.')
    expect(within(alert).getByText('Apps: 50 → 10')).toBeInTheDocument()
    expect(within(alert).getByText('Version history: 365 days → 180 days')).toBeInTheDocument()
    expect(within(alert).getByText('Members: no limit → 1')).toBeInTheDocument()
    // Card PLAN-2, T-317: each lower limit says when it acts.
    expect(alert).toHaveTextContent('Apps: 50 → 10 At once: new items over the limit are refused.')
    expect(alert).toHaveTextContent(/Version history: 365 days → 180 days Older versions stay until .+; after that date, they are deleted/)
    expect(platformPlanChanges()).toEqual([])
    await user.click(within(d).getByRole('button', { name: 'Change anyway' }))
    expect(await screen.findByText('Saved: Analytical Engines is on the Personal plan now.')).toBeInTheDocument()
    expect(platformPlanChanges()).toEqual([
      { tenant: ids.team, change: { plan: 'personal', reason: 'one person left', confirmation: expect.stringMatching(/^team>personal:/) } },
    ])
  })

  it('shows the new list when the plan changed before "Change anyway"', async () => {
    setPlatformAdmin(true)
    const { user } = renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'All spaces' })
    const jaan = within(table).getByRole('rowheader', { name: /^Jaan Kask/ }).closest('tr')!
    await user.click(within(jaan).getAllByRole('button', { name: 'Change plan for Jaan Kask' })[0])
    const d = await dialog('Plan of Jaan Kask')
    await user.selectOptions(within(d).getByRole('combobox', { name: 'Plan' }), 'personal')
    await user.type(within(d).getByRole('textbox', { name: 'Reason' }), 'Pays for Personal')
    await user.click(within(d).getByRole('button', { name: 'Save' }))
    expect(await within(d).findByText('Versions kept per file: no limit → 100')).toBeInTheDocument()
    // Another admin moves the space to Team first: the confirmation of Free to Personal does not
    // confirm Team to Personal, so the dialog shows the new list and changes nothing.
    setPlatformTenantPlan('0190a000-0000-7000-8000-00000000b7c3', 'team')
    await user.click(within(d).getByRole('button', { name: 'Change anyway' }))
    expect(await within(d).findByText('Apps: 50 → 10')).toBeInTheDocument()
    expect(platformPlanChanges()).toEqual([])
    await user.click(within(d).getByRole('button', { name: 'Change anyway' }))
    expect(await screen.findByText('Saved: Jaan Kask is on the Personal plan now.')).toBeInTheDocument()
    expect(platformPlanChanges()).toEqual([
      {
        tenant: '0190a000-0000-7000-8000-00000000b7c3',
        change: { plan: 'personal', reason: 'Pays for Personal', confirmation: expect.stringMatching(/^team>personal:/) },
      },
    ])
  })

  it('names no grace date when the server keeps none (an older release)', async () => {
    setPlatformAdmin(true)
    setNoVersionGrace(true)
    const { user } = renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'All spaces' })
    const jaan = within(table).getByRole('rowheader', { name: /^Jaan Kask/ }).closest('tr')!
    await user.click(within(jaan).getAllByRole('button', { name: 'Change plan for Jaan Kask' })[0])
    const d = await dialog('Plan of Jaan Kask')
    await user.selectOptions(within(d).getByRole('combobox', { name: 'Plan' }), 'personal')
    await user.type(within(d).getByRole('textbox', { name: 'Reason' }), 'Pays for Personal')
    await user.click(within(d).getByRole('button', { name: 'Save' }))
    const alert = await within(d).findByRole('alert')
    expect(within(alert).getByText('Older versions over the new limit are deleted at the next save of each file.')).toBeInTheDocument()
    expect(alert).not.toHaveTextContent('stay until')
  })

  it('names the agents of one guest, and says when lower limits are off (T-334)', async () => {
    setPlatformAdmin(true)
    const refusals = [
      { code: 'conflict', message: 'over', hint: 'plan_over_limits', details: { over: [{ limit: 'guest_agents', used: 3, max: 2 }] } },
      { code: 'conflict', message: 'plan changes that lower a limit are paused', hint: 'plan_downgrades_paused' },
    ]
    server.use(http.put('*/v1/platform/tenants/:tenant/plan', () => HttpResponse.json({ error: refusals.shift() }, { status: 409 })))
    const { user } = renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'All spaces' })
    const bakery = within(table).getByRole('rowheader', { name: /^Tallinn Bakery/ }).closest('tr')!
    await user.click(within(bakery).getAllByRole('button', { name: 'Change plan for Tallinn Bakery' })[0])
    const d = await dialog('Plan of Tallinn Bakery')
    const plan = within(d).getByRole('combobox', { name: 'Plan' })
    await user.selectOptions(plan, 'free')
    await user.type(within(d).getByRole('textbox', { name: 'Reason' }), 'stopped paying')
    await user.click(within(d).getByRole('button', { name: 'Save' }))
    expect(await within(d).findByText('Agents of one guest: 3, the plan allows 2')).toBeInTheDocument()
    await user.selectOptions(plan, 'personal')
    await user.click(within(d).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(within(d).getByRole('alert')).toHaveTextContent('An update is running, so changes that lower a limit are off for now.'))
    expect(within(d).getByRole('alert')).not.toHaveTextContent('paused')
  })

  it('shows the plan dialog in Estonian', async () => {
    setPlatformAdmin(true)
    db.preferences = { locale: 'et' }
    const { user } = renderApp(`${personal}/platform`)
    const table = await screen.findByRole('table', { name: 'Kõik ruumid' })
    const jaan = within(table).getByRole('rowheader', { name: /^Jaan Kask/ }).closest('tr')!
    await user.click(within(jaan).getAllByRole('button', { name: 'Muuda paketti: Jaan Kask' })[0])
    const d = await dialog('Pakett: Jaan Kask')
    expect(within(d).getByText('Praegune pakett: Free. Uued piirangud kehtivad kohe.')).toBeInTheDocument()
    expect(within(d).getByRole('combobox', { name: 'Pakett' })).toBeInTheDocument()
  })
})
