import { screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { db, userRef } from '../../mocks/db'
import { server } from '../../mocks/node'
import { choose, dialog, ids, personal, renderApp, team } from '../render'
import { recordRequests } from '../requests'

describe('tenant admin', () => {
  it('opens on the members page and changes a role', async () => {
    const { user, router } = renderApp(`${team}/admin`)
    expect(await screen.findByRole('heading', { name: 'Members' })).toBeInTheDocument()
    expect(router.state.location.pathname).toBe(`${team}/admin/members`)
    // An admin cannot change the owner or themselves, and the page says why (journey J6).
    const owner = (await screen.findByRole('rowheader', { name: /^Charles Babbage/ })).closest('tr')!
    expect(within(owner).queryByRole('button', { name: /Role of/ })).not.toBeInTheDocument()
    expect(within(owner).getByText('Only an owner can change the role of an owner.')).toBeInTheDocument()
    const self = screen.getByRole('rowheader', { name: /^Ada Lovelace/ }).closest('tr')!
    expect(within(self).getByText("You can't change your own role. Another admin or owner can.")).toBeInTheDocument()
    // The role menu says what each role means.
    await user.click(screen.getByRole('button', { name: 'Member Role of Grace Hopper' }))
    expect(within(screen.getByRole('menu')).getByRole('menuitemradio', { name: /^Admin/ })).toHaveTextContent(/Admin.+/)
    await user.click(within(screen.getByRole('menu')).getByRole('menuitemradio', { name: /^Admin/ }))
    expect(await screen.findByText('Grace Hopper is now admin.')).toBeInTheDocument()
    expect(db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)?.role).toBe('admin')
  })

  it('asks before a member becomes a guest, and says what they lose', async () => {
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, 'Member Role of Grace Hopper', /^Guest/)
    const d = await dialog('Make Grace Hopper a guest?')
    expect(d).toHaveTextContent('Grace Hopper then sees only the items that are shared with them directly, and loses access to everything else in Analytical Engines at once.')
    // Nothing changed before the confirmation.
    expect(db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)?.role).toBe('member')
    await user.click(within(d).getByRole('button', { name: 'Make guest' }))
    expect(await screen.findByText('Grace Hopper is now guest.')).toBeInTheDocument()
    expect(db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)?.role).toBe('guest')
  })

  it('removes a member after a confirmation', async () => {
    let release!: () => void
    const waiting = new Promise<void>((resolve) => { release = resolve })
    server.use(http.get('*/v1/tenants/:id/invitations', async () => {
      await waiting
      return HttpResponse.json({ items: [], next_cursor: null })
    }))
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, 'More actions for Grace Hopper', 'Remove from Analytical Engines')
    const d = await dialog('Remove Grace Hopper from Analytical Engines?')
    expect(within(d).getByText(/Their files stay\./)).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Remove Grace Hopper' })).toBeEnabled()
    await user.click(within(d).getByRole('button', { name: 'Remove Grace Hopper' }))
    await waitFor(() => expect(screen.queryByRole('rowheader', { name: /^Grace Hopper/ })).not.toBeInTheDocument())
    release()
  })

  it('removes a member when the invitations cannot be counted', async () => {
    server.use(http.get('*/v1/tenants/:id/invitations', () => HttpResponse.json({ error: { code: 'unavailable', message: 'x' } }, { status: 503 })))
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, 'More actions for Grace Hopper', 'Remove from Analytical Engines')
    const d = await dialog('Remove Grace Hopper from Analytical Engines?')
    await within(d).findByText("We couldn't load the open invitations. Those they sent will still be cancelled.")
    await user.click(within(d).getByRole('button', { name: 'Remove Grace Hopper' }))
    await waitFor(() => expect(screen.queryByRole('rowheader', { name: /^Grace Hopper/ })).not.toBeInTheDocument())
  })

  it('lowers a role while the invitation list is still loading', async () => {
    db.members.find((m) => m.tenant_id === ids.team && m.user_id === ids.grace)!.role = 'admin'
    let release!: () => void
    const waiting = new Promise<void>((resolve) => { release = resolve })
    server.use(http.get('*/v1/tenants/:id/invitations', async () => {
      await waiting
      return HttpResponse.json({ items: [], next_cursor: null })
    }))
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, /Role of Grace Hopper/, /^Member/)
    const d = await dialog('Make Grace Hopper a member?')
    expect(within(d).getByText('Loading open invitations...')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Make member' }))
    await screen.findByText('Grace Hopper is now member.')
    release()
  })

  it('includes guest invitations on removal and counts a self-addressed invitation only once', async () => {
    const base = db.invitations[0]
    db.invitations.push(
      { ...base, id: crypto.randomUUID(), role: 'guest', email: 'grace@example.com' },
      { ...base, id: crypto.randomUUID(), email: 'GRACE@example.com', invited_by: { actor: { kind: 'agent', id: ids.agentClaude, display_name: 'Claude Desktop' }, on_behalf_of: ids.grace } },
      { ...base, id: crypto.randomUUID(), tenant_id: ids.personal, email: 'grace@example.com' },
    )
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, 'More actions for Grace Hopper', 'Remove from Analytical Engines')
    const d = await dialog('Remove Grace Hopper from Analytical Engines?')
    await within(d).findByText('1 open invitation they sent will also be cancelled.')
    expect(within(d).getByText('1 open invitation to grace@example.com will also be cancelled if that address is verified.')).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Cancel invitation: grace@example.com' })).toBeEnabled()
    await user.click(within(d).getByRole('button', { name: 'Remove Grace Hopper' }))
    await screen.findByText('Removed Grace Hopper from Analytical Engines.')
    expect(db.invitations.filter((i) => i.tenant_id === ids.team)).toEqual([base])
    expect(db.invitations.some((i) => i.tenant_id === ids.personal)).toBe(true)
  })

  it('updates the higher invitation list and recipient count as the new content role changes', async () => {
    db.members.find((m) => m.tenant_id === ids.team && m.user_id === ids.grace)!.role = 'admin'
    const base = db.invitations[0]
    db.invitations.push(
      { ...base, id: crypto.randomUUID(), email: 'GRACE@example.com', content_role: 'edit' },
      { ...base, id: crypto.randomUUID(), email: 'viewer@example.com', content_role: 'view' },
    )
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, /Role of Grace Hopper/, /^Member/)
    const d = await dialog('Make Grace Hopper a member?')
    await within(d).findByText('No open invitations from this person will be cancelled.')
    expect(within(d).queryByText(/invitations? to grace@example\.com/)).not.toBeInTheDocument()
    await user.click(within(d).getByRole('radio', { name: 'Can comment' }))
    expect(within(d).getByText('1 open invitation to grace@example.com will also be cancelled if that address is verified.')).toBeInTheDocument()
    expect(within(d).queryByText('viewer@example.com')).not.toBeInTheDocument()
    // Escape closes only the question about the invitation, and the focus goes back to its button.
    await user.click(within(d).getByRole('button', { name: 'Cancel invitation: alan@example.com' }))
    ;(await dialog('Cancel this invitation?')).dispatchEvent(new Event('cancel', { cancelable: true }))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Cancel this invitation?' })).not.toBeInTheDocument())
    expect(d).toBeInTheDocument()
    expect(within(d).getByRole('button', { name: 'Cancel invitation: alan@example.com' })).toHaveFocus()
    await user.click(within(d).getByRole('button', { name: 'Cancel invitation: alan@example.com' }))
    await user.click(within(await dialog('Cancel this invitation?')).getByRole('button', { name: 'Cancel invitation' }))
    await waitFor(() => {
      expect(within(d).getByRole('button', { name: 'Cancel invitation: GRACE@example.com' })).toBeEnabled()
      expect(within(d).queryByRole('button', { name: 'Cancel invitation: alan@example.com' })).not.toBeInTheDocument()
    })
    await waitFor(() => expect(d).toContainElement(document.activeElement as HTMLElement))
    await user.click(within(d).getByRole('button', { name: 'Make member' }))
    await screen.findByText('Grace Hopper is now member.')
    expect(db.invitations.map((i) => i.email)).toEqual(['viewer@example.com'])
  })

  it('asks before a lower content role only when an open invitation to the person ends', async () => {
    db.invitations.push({ ...db.invitations[0], id: crypto.randomUUID(), email: 'grace@example.com', content_role: 'comment' })
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, /what Grace Hopper can do/, /^Can comment/)
    // An invitation that gives no more than the new role stays: one click is enough.
    await screen.findByText('Grace Hopper: can comment in Analytical Engines now.')
    await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument())
    await choose(user, /what Grace Hopper can do/, /^Can view/)
    const d = await dialog('Lower access for Grace Hopper?')
    expect(within(d).getByText('New access for Grace Hopper: Can view.')).toBeInTheDocument()
    await within(d).findByText('1 open invitation to grace@example.com will also be cancelled if that address is verified.')
    await user.click(within(d).getByRole('button', { name: 'Lower access' }))
    await screen.findByText('Grace Hopper: can view in Analytical Engines now.')
    expect(db.invitations.some((i) => i.email === 'grace@example.com')).toBe(false)
  })

  it.each([
    ['loads', () => new Promise<never>(() => {})],
    ['fails', () => HttpResponse.json({ error: { code: 'internal', message: 'no' } }, { status: 500 })],
  ])('lowers a content role with one click while the invitation list %s', async (_what, answer) => {
    db.invitations.push({ ...db.invitations[0], id: crypto.randomUUID(), email: 'grace@example.com' })
    server.use(http.get('*/v1/tenants/:id/invitations', answer))
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, /what Grace Hopper can do/, /^Can view/)
    await screen.findByText('Grace Hopper: can view in Analytical Engines now.')
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it.each([
    ['the count', () => HttpResponse.json({ items: [], next_cursor: null }), 'No open invitations from this person will be cancelled.'],
    ['a failure', () => HttpResponse.json({ error: { code: 'unavailable', message: 'x' } }, { status: 503 }), "We couldn't load the open invitations. Those they sent will still be cancelled."],
  ])('tells %s in the status element that said the list loads', async (_what, answer, text) => {
    let release!: () => void
    const waiting = new Promise<void>((resolve) => { release = resolve })
    server.use(http.get('*/v1/tenants/:id/invitations', async () => {
      await waiting
      return answer()
    }))
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, 'More actions for Grace Hopper', 'Remove from Analytical Engines')
    const d = await dialog('Remove Grace Hopper from Analytical Engines?')
    const status = within(d).getByRole('status')
    expect(status).toHaveTextContent('Loading open invitations...')
    release()
    await waitFor(() => expect(status).toHaveTextContent(text))
    expect(status).toBeInTheDocument()
    expect(within(d).getAllByRole('status')).toEqual([status])
  })

  it.each([
    ['remove', 'member', 'More actions for Grace Hopper', 'Remove from Analytical Engines', 'Remove Grace Hopper from Analytical Engines?'],
    ['make guest', 'member', /Role of Grace Hopper/, /^Guest/, 'Make Grace Hopper a guest?'],
    ['make member', 'admin', /Role of Grace Hopper/, /^Member/, 'Make Grace Hopper a member?'],
  ] as const)('forgets an invitation that was cancelled in the dialog: %s', async (_what, role, menu, item, title) => {
    db.members.find((m) => m.tenant_id === ids.team && m.user_id === ids.grace)!.role = role
    db.invitations.push({ ...db.invitations[0], id: crypto.randomUUID(), email: 'grace@example.com', role: 'admin', content_role: null })
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, menu, item)
    const d = await dialog(title)
    await within(d).findByRole('button', { name: 'Cancel invitation: grace@example.com' })
    // From here on the list cannot be read again: the page has to forget the invitation at once.
    server.use(http.get('*/v1/tenants/:id/invitations', () => new Promise<never>(() => {})))
    await user.click(within(d).getByRole('button', { name: 'Cancel invitation: grace@example.com' }))
    await user.click(within(await dialog('Cancel this invitation?')).getByRole('button', { name: 'Cancel invitation' }))
    await waitFor(() => expect(within(d).queryByRole('button', { name: 'Cancel invitation: grace@example.com' })).not.toBeInTheDocument())
    // Only a member has a content role to lower: an admin becomes one first.
    await user.click(within(d).getByRole('button', { name: role === 'admin' ? 'Make member' : 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    await choose(user, /what Grace Hopper can do/, /^Can view/)
    await screen.findByText('Grace Hopper: can view in Analytical Engines now.')
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it('counts 200 invitations over all pages and shows three at first, so the button stays in view', async () => {
    const base = db.invitations[0]
    db.invitations = Array.from({ length: 200 }, (_, n) => ({ ...base, id: crypto.randomUUID(), email: `guest${n}@example.com`, invited_by: { actor: userRef(n % 2 ? ids.grace : ids.ada), on_behalf_of: null } }))
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, 'More actions for Grace Hopper', 'Remove from Analytical Engines')
    const d = await dialog('Remove Grace Hopper from Analytical Engines?')
    await within(d).findByText('100 open invitations they sent will also be cancelled.')
    // Those end anyway: the list has only the others.
    expect(within(d).getByRole('list', { name: 'Open invitations' })).toBeInTheDocument()
    expect(within(d).getAllByRole('listitem').map((x) => x.textContent?.split('@')[0])).toEqual(['guest0', 'guest2', 'guest4'])
    await user.click(within(d).getByRole('button', { name: 'Load more' }))
    expect(within(d).getAllByRole('listitem')).toHaveLength(28)
  })

  it('reads open invitations with limit=1000 and refreshes when a lower-role dialog closes without a change', async () => {
    const seen = recordRequests()
    const graceInv = { ...db.invitations[0], id: crypto.randomUUID(), email: 'grace@example.com', content_role: 'edit' as const }
    db.invitations.push(graceInv)
    const { user } = renderApp(`${team}/admin/members`)
    await screen.findByRole('rowheader', { name: /^Grace Hopper/ })
    const invGets = () => seen.filter((r) => r.method === 'GET' && r.path.startsWith(`/v1/tenants/${ids.team}/invitations`))
    await waitFor(() => expect(invGets().length).toBeGreaterThanOrEqual(1))
    expect(invGets()[0]?.path).toContain('limit=1000')
    // The invitation ends elsewhere before the admin opens the dialog.
    db.invitations = db.invitations.filter((i) => i.id !== graceInv.id)
    await choose(user, /what Grace Hopper can do/, /^Can view/)
    const d = await dialog('Lower access for Grace Hopper?')
    await waitFor(() => expect(within(d).queryByText('Loading open invitations...')).not.toBeInTheDocument())
    expect(within(d).queryByText(/grace@example\.com/)).not.toBeInTheDocument()
    const beforeClose = invGets().length
    await user.click(within(d).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    await waitFor(() => expect(invGets().length).toBeGreaterThan(beforeClose))
    // Now that the page refreshed its list on close, lowering goes through in one click.
    await choose(user, /what Grace Hopper can do/, /^Can view/)
    await screen.findByText('Grace Hopper: can view in Analytical Engines now.')
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it('does not read the open invitations again after a dialog that did not read them', async () => {
    db.members.find((m) => m.tenant_id === ids.team && m.user_id === ids.grace)!.role = 'guest'
    const seen = recordRequests()
    const { user } = renderApp(`${team}/admin/members`)
    await screen.findByRole('rowheader', { name: /^Grace Hopper/ })
    const invGets = () => seen.filter((r) => r.method === 'GET' && r.path.startsWith(`/v1/tenants/${ids.team}/invitations`))
    await waitFor(() => expect(invGets()).toHaveLength(1))
    await choose(user, /Role of Grace Hopper/, /^Member/)
    const d = await dialog('Make Grace Hopper a member?')
    await user.click(within(d).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    await new Promise((resolve) => setTimeout(resolve, 50))
    expect(invGets()).toHaveLength(1)
  })

  it('drops an invitation and refreshes when cancelling it returns 404', async () => {
    const graceInv = { ...db.invitations[0], id: crypto.randomUUID(), email: 'grace@example.com', role: 'admin' as const, content_role: null }
    db.invitations.push(graceInv)
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, 'More actions for Grace Hopper', 'Remove from Analytical Engines')
    const d = await dialog('Remove Grace Hopper from Analytical Engines?')
    await within(d).findByRole('button', { name: 'Cancel invitation: grace@example.com' })
    db.invitations = db.invitations.filter((i) => i.id !== graceInv.id)
    server.use(
      http.delete('*/v1/tenants/:id/invitations/:invId', () =>
        HttpResponse.json({ error: { code: 'not_found', message: 'Invitation not found.' } }, { status: 404 }),
      ),
    )
    await user.click(within(d).getByRole('button', { name: 'Cancel invitation: grace@example.com' }))
    await user.click(within(await dialog('Cancel this invitation?')).getByRole('button', { name: 'Cancel invitation' }))
    await waitFor(() => expect(within(d).queryByRole('button', { name: 'Cancel invitation: grace@example.com' })).not.toBeInTheDocument())
    await user.click(within(d).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    await choose(user, /what Grace Hopper can do/, /^Can view/)
    await screen.findByText('Grace Hopper: can view in Analytical Engines now.')
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it('invites someone and revokes an invitation', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${team}/admin/invitations`)
    expect(await screen.findByText('alan@example.com')).toBeInTheDocument()
    const form = screen.getByRole('form', { name: 'Invite people' })
    // A team space offers members; the role's meaning is under the menu.
    expect(within(form).getByText('Member: sees everything in the team space; what they can change depends on their access')).toBeInTheDocument()
    await user.type(within(form).getByRole('textbox', { name: 'Emails' }), 'kathleen@example.com, alan.t@example.com')
    await user.selectOptions(within(form).getByRole('combobox', { name: 'Role' }), 'guest')
    await user.click(within(form).getByRole('button', { name: 'Send invitations' }))
    expect(await screen.findByText('2 invitations are on their way.')).toBeInTheDocument()
    expect(seen.filter((r) => r.method === 'POST' && r.path.endsWith('/invitations')).map((r) => r.body)).toEqual([
      { email: 'kathleen@example.com', role: 'guest' },
      { email: 'alan.t@example.com', role: 'guest' },
    ])

    await user.click(screen.getByRole('button', { name: 'Cancel invitation: alan@example.com' }))
    await user.click(within(await dialog('Cancel this invitation?')).getByRole('button', { name: 'Cancel invitation' }))
    await waitFor(() => expect(screen.queryByText('alan@example.com')).not.toBeInTheDocument())
  })

  it('offers only guests in a personal space, and says why', async () => {
    const { user } = renderApp(`/t/${ids.personal}/admin/invitations`)
    const form = await screen.findByRole('form', { name: 'Invite people' })
    const role = within(form).getByRole('combobox', { name: 'Role' })
    await waitFor(() => expect(within(role).getAllByRole('option').map((o) => o.textContent)).toEqual(['Guest']))
    expect(within(form).getByText(/is a personal space, just for you/)).toBeInTheDocument()
    await user.click(within(form).getByRole('button', { name: 'Start a team space' }))
    expect(await dialog('Start a team space')).toBeInTheDocument()
  })

  it('saves the policy', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${team}/admin/policy`)
    await user.click(await screen.findByRole('checkbox', { name: 'Allow links' }))
    expect(screen.getByRole('checkbox', { name: 'Allow links that can edit' })).toBeDisabled()
    await user.click(screen.getByRole('button', { name: 'Save' }))
    expect(await screen.findByText('Saved the sharing rules.')).toBeInTheDocument()
    const patch = seen.find((r) => r.method === 'PATCH' && r.path === `/v1/tenants/${ids.team}`)
    expect(patch?.body).toMatchObject({ name: 'Analytical Engines', policy: { allow_share_links: false } })
  })

  it('lets a personal space choose the address of its apps once, after a warning (S-35)', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${personal}/admin/policy`)
    expect(await screen.findByRole('heading', { name: 'Address of your apps' })).toBeInTheDocument()
    expect(await screen.findByText(/Your first app gives this space a random address, like ws-7k2m9q/)).toBeInTheDocument()
    const field = screen.getByRole('textbox', { name: 'Choose an address' })
    expect(field).toHaveAccessibleDescription(/Anyone can see it, and you can't change it later/)
    // A slug against the rules is caught before the dialog.
    await user.type(field, 'a--b')
    await user.click(screen.getByRole('button', { name: 'Use this address' }))
    expect(await screen.findByText(/Use 3 to 40 lower-case letters/)).toBeInTheDocument()
    expect(seen.some((r) => r.method === 'PATCH')).toBe(false)
    // A good one: the dialog says it is public and permanent, then the choice is sent alone.
    await user.clear(field)
    await user.type(field, 'Ada-Apps')
    expect(field).toHaveValue('ada-apps')
    await user.click(screen.getByRole('button', { name: 'Use this address' }))
    const d = await dialog('Use ada-apps for good?')
    expect(d).toHaveTextContent('This address is public: it appears in DNS and in public certificate logs')
    expect(d).toHaveTextContent("You can't change it later")
    await user.click(within(d).getByRole('button', { name: 'Use ada-apps' }))
    expect(await screen.findByText('This space now has ada-apps in its app addresses.')).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'PATCH' && r.path === `/v1/tenants/${ids.personal}`)?.body).toEqual({ app_slug: 'ada-apps' })
    expect(await screen.findByText(/in its address. Anyone can see it, and it never changes./)).toBeInTheDocument()
    expect(screen.queryByRole('textbox', { name: 'Choose an address' })).not.toBeInTheDocument()
  })

  it('shows no address card in a team space (S-35)', async () => {
    renderApp(`${team}/admin/policy`)
    await screen.findByRole('checkbox', { name: 'Allow links' })
    expect(screen.queryByRole('heading', { name: 'Address of your apps' })).not.toBeInTheDocument()
  })

  it('says when the chosen address is taken (S-35)', async () => {
    Object.assign(db.tenants.find((t) => t.tenant.id === ids.team)!.tenant, { app_slug: 'taken-one' })
    const { user } = renderApp(`${personal}/admin/policy`)
    await user.type(await screen.findByRole('textbox', { name: 'Choose an address' }), 'taken-one')
    await user.click(screen.getByRole('button', { name: 'Use this address' }))
    const d = await dialog('Use taken-one for good?')
    await user.click(within(d).getByRole('button', { name: 'Use taken-one' }))
    expect(await screen.findByText('taken-one is taken. Try another one.')).toBeInTheDocument()
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(screen.getByRole('textbox', { name: 'Choose an address' })).toHaveAccessibleDescription(/taken-one is taken/)
  })

  it('says why a member with many agents cannot become a guest (T-333)', async () => {
    server.use(
      http.patch('*/v1/tenants/:tenant/members/:user', () =>
        HttpResponse.json(
          { error: { code: 'conflict', message: 'over', hint: 'guest_agents_over_limit', details: { over: [{ limit: 'guest_agents', used: 12, max: 10 }] } } },
          { status: 409 },
        ),
      ),
    )
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, /Role of Grace Hopper/, /^Guest/)
    await user.click(within(await dialog('Make Grace Hopper a guest?')).getByRole('button', { name: 'Make guest' }))
    expect(await screen.findByText(/^Grace Hopper has 12 active agents, and a guest can have at most 10\. Pause some/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /Role of Grace Hopper/ })).toHaveTextContent('Member')
  })

  it('gives a member a content role, and a guest who becomes a member one in the same step (0003-1)', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${team}/admin/members`)
    // The content role menu says what each one means.
    await user.click(await screen.findByRole('button', { name: 'Can edit what Grace Hopper can do' }))
    const menu = screen.getByRole('menu')
    expect(within(menu).getByRole('menuitemradio', { name: /^Can view/ })).toHaveTextContent(
      'Sees everything in Analytical Engines, changes nothing. To show only some folders, make them a guest.',
    )
    await user.click(within(menu).getByRole('menuitemradio', { name: /^Can view/ }))
    expect(await screen.findByText('Grace Hopper: can view in Analytical Engines now.')).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'PATCH' && r.path.endsWith(`/members/${ids.grace}`))?.body).toEqual({ role: 'member', content_role: 'view' })
    expect(await screen.findByText('Shares to everyone in the space still apply.')).toBeInTheDocument()

    // Guest to member asks for the content role (default Can manage).
    await choose(user, /Role of Grace Hopper/, /^Guest/)
    await user.click(within(await dialog('Make Grace Hopper a guest?')).getByRole('button', { name: 'Make guest' }))
    await screen.findByText('Grace Hopper is now guest.')
    await choose(user, 'Guest Role of Grace Hopper', /^Member/)
    const d = await dialog('Make Grace Hopper a member?')
    expect(within(d).getByRole('radio', { name: 'Can manage' })).toBeChecked()
    await user.click(within(d).getByRole('radio', { name: 'Can comment' }))
    await user.click(within(d).getByRole('button', { name: 'Make member' }))
    await screen.findByText('Grace Hopper is now member.')
    expect(seen.filter((r) => r.method === 'PATCH').at(-1)?.body).toEqual({ role: 'member', content_role: 'comment' })
  })

  it('invites a member with a content role, and leaves it out for other roles (0003-1)', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${team}/admin/invitations`)
    const form = await screen.findByRole('form', { name: 'Invite people' })
    const what = within(form).getByRole('combobox', { name: 'What they can do' })
    expect(what).toHaveValue('manage')
    await user.selectOptions(what, 'edit')
    expect(within(form).getByText(/Can edit: Changes files and folders in Analytical Engines/)).toBeInTheDocument()
    await user.type(within(form).getByRole('textbox', { name: 'Emails' }), 'kathleen@example.com')
    await user.click(within(form).getByRole('button', { name: 'Send invitations' }))
    await screen.findByText(/Invitation on its way|kathleen@example.com/)
    await user.selectOptions(within(form).getByRole('combobox', { name: 'Role' }), 'admin')
    expect(within(form).queryByRole('combobox', { name: 'What they can do' })).not.toBeInTheDocument()
    await user.type(within(form).getByRole('textbox', { name: 'Emails' }), 'alan.t@example.com')
    await user.click(within(form).getByRole('button', { name: 'Send invitations' }))
    await waitFor(() => expect(seen.filter((r) => r.method === 'POST' && r.path.endsWith('/invitations'))).toHaveLength(2))
    expect(seen.filter((r) => r.method === 'POST' && r.path.endsWith('/invitations')).map((r) => r.body)).toEqual([
      { email: 'kathleen@example.com', role: 'member', content_role: 'edit' },
      { email: 'alan.t@example.com', role: 'admin' },
    ])
  })

  it('shows calls between apps only when their filter is selected', async () => {
    db.audit.unshift({ ...db.audit[0], tenant_id: ids.team, id: crypto.randomUUID(), action: 'app.api_call', target_type: 'app', target_id: crypto.randomUUID(), data: {} })
    const { user } = renderApp(`${team}/admin/audit`)
    await screen.findByText('signed in')
    expect(screen.queryByText(/called an app/)).not.toBeInTheDocument()
    expect(screen.getByText(/1 call between apps is hidden\./)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Show calls between apps' }))
    expect(await screen.findByText(/called an app/)).toBeInTheDocument()
    expect(screen.getByRole('combobox', { name: 'Show' })).toHaveValue('app.api_call')
    expect(screen.queryByText(/is hidden/)).not.toBeInTheDocument()
  })

  it('says so when a page of the activity log holds only calls between apps, and goes on to the next page', async () => {
    const at = new Date(Date.now() + 60_000).toISOString()
    db.audit.unshift(...Array.from({ length: 100 }, () => (
      { ...db.audit[0], tenant_id: ids.team, id: crypto.randomUUID(), action: 'app.api_call', target_type: 'app', target_id: crypto.randomUUID(), at, data: {} }
    )))
    const { user } = renderApp(`${team}/admin/audit`)
    expect(await screen.findByText(/100 calls between apps are hidden\./)).toBeInTheDocument()
    expect(screen.queryByText('signed in')).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: /more/i }))
    expect(await screen.findByText('signed in')).toBeInTheDocument()
    expect(screen.getByText(/100 calls between apps are hidden\./)).toBeInTheDocument()
  })

  it('shows sign-ins in the activity log, with where they came from (0003-4)', async () => {
    const { user } = renderApp(`${team}/admin/audit`)
    await user.selectOptions(await screen.findByRole('combobox', { name: 'Show' }), 'auth.')
    expect(await screen.findByText("Sign-ins of members. Guests' sign-ins aren't shown here.")).toBeInTheDocument()
    const login = (await screen.findByText('signed in')).closest('li')!
    expect(login).toHaveTextContent('192.0.2.10 · Firefox on macOS')
    expect(screen.getByText('opened Analytical Engines (new sign-in)')).toBeInTheDocument()
    expect(screen.getByText('signed out')).toBeInTheDocument()
    await user.selectOptions(screen.getByRole('combobox', { name: 'Show' }), 'agent.')
    const refused = (await screen.findByText('was refused (key turned off)')).closest('li')!
    expect(within(refused).getByText('Refused')).toBeInTheDocument()
    expect(screen.getAllByText('started working').length).toBeGreaterThan(0)
  })

  it('says how a person joined through a share to their email (0003-2)', async () => {
    renderApp(`${team}/admin/audit`)
    expect(await screen.findByText(/joined as a guest through a share by Ada Lovelace/)).toBeInTheDocument()
    expect(screen.getByText(/\(view; may join as a guest\)/)).toBeInTheDocument()
  })

  it('shows the plan, limits and usage', async () => {
    renderApp(`${team}/admin/limits`)
    expect(await screen.findByText('Team')).toBeInTheDocument()
    expect(screen.getByRole('meter', { name: 'Agents' })).toHaveAttribute('value', '7')
    expect(screen.getByText('3, no limit')).toBeInTheDocument()
  })

  it('lists and filters the activity log in plain words', async () => {
    const { user } = renderApp(`${team}/admin/audit`)
    expect(await screen.findByText(/invited alan@example\.com/)).toBeInTheDocument()
    expect(screen.getByText(/created an agent: Claude Desktop/)).toBeInTheDocument()
    expect(screen.queryByText('agent.registered')).not.toBeInTheDocument()
    // The filter applies on change.
    await user.selectOptions(screen.getByRole('combobox', { name: 'Show' }), 'agent.')
    await waitFor(() => expect(screen.queryByText(/invited alan/)).not.toBeInTheDocument())
    expect(screen.getByText(/created an agent: Claude Desktop/)).toBeInTheDocument()
  })

  it('says who gave whom access to what, and the old and new values', async () => {
    renderApp(`${team}/admin/audit`)
    const access = (await screen.findByText(/gave Grace Hopper edit access to/)).closest('li')!
    // The item is a link to it.
    expect(await within(access).findByRole('link', { name: 'engine-specs.txt' })).toHaveAttribute('href', `${team}/item/${ids.teamSpecs}`)
    expect(access).toHaveTextContent('Ada Lovelace gave Grace Hopper edit access to engine-specs.txt')
    expect(screen.getByText(/changed Grace Hopper from Guest to Member/)).toBeInTheDocument()
    expect(
      await screen.findByText(/changed the sharing rule of/, { selector: 'span' }),
    ).toBeInTheDocument()
    expect(screen.getByText(/: people who can edit can also share, from same as the folder above to no/)).toBeInTheDocument()
  })

  it('names an item it cannot open once, in the words of the entry', async () => {
    db.audit.unshift({
      id: '0190a000-0000-7000-8000-000000000bff',
      tenant_id: ids.team,
      action: 'grant.removed',
      actor: userRef(),
      on_behalf_of: null,
      target_type: 'node',
      target_id: '0190a000-0000-7000-8000-00000000dead',
      ip: null,
      at: '2026-11-04T10:00:00Z',
      data: { grantee: { type: 'user', id: ids.grace }, role: 'edit' },
    })
    renderApp(`${team}/admin/audit`)
    const row = (await screen.findByText(/removed the edit access of Grace Hopper to/)).closest('li')!
    await waitFor(() => expect(row).toHaveTextContent('removed the edit access of Grace Hopper to a file or folder'))
    expect(row).not.toHaveTextContent('an item')
    expect(within(row).queryByRole('link')).not.toBeInTheDocument()
  })

  it('says the old app address entries in plain words, never the dotted name (ADDR-1)', async () => {
    const entry = (id: string, action: string, data: Record<string, unknown>) => ({
      id,
      tenant_id: ids.team,
      action,
      actor: userRef(),
      on_behalf_of: null,
      target_type: 'node',
      target_id: '0190a000-0000-7000-8000-00000000beef',
      ip: null,
      at: '2026-11-04T10:00:00Z',
      data,
    })
    db.audit.unshift(
      entry('0190a000-0000-7000-8000-000000000bfc', 'app.address_reused', { slug: 'planner' }),
      entry('0190a000-0000-7000-8000-000000000bfb', 'app.address_moved', { added: ['orchard', 'garden'], removed: ['shed'] }),
    )
    renderApp(`${team}/admin/audit`)
    expect(await screen.findByText(/gave an old app address to a new app: planner/)).toBeInTheDocument()
    expect(
      screen.getByText(/changed the moved pages at old app addresses: added orchard, garden; removed shed/),
    ).toBeInTheDocument()
    expect(screen.queryByText(/app address reused|app address moved/)).not.toBeInTheDocument()
  })

  it('says the access entries in Estonian: a file, a folder and an item it cannot open (et)', async () => {
    // Estonian inflects the kind of the item, the grantee and the role (the person's wording of
    // 2026-12-05): "andis kasutajale Grace Hopper õiguse muuta faili engine-specs.txt".
    const entry = (id: string, action: string, target: string, data: Record<string, unknown>) => ({
      id,
      tenant_id: ids.team,
      action,
      actor: userRef(),
      on_behalf_of: null,
      target_type: 'node',
      target_id: target,
      ip: null,
      at: '2026-11-04T10:00:00Z',
      data,
    })
    db.audit.unshift(
      entry('0190a000-0000-7000-8000-000000000bfe', 'grant.removed', '0190a000-0000-7000-8000-00000000dead', {
        grantee: { type: 'user', id: ids.grace },
        role: 'edit',
      }),
      entry('0190a000-0000-7000-8000-000000000bfd', 'grant.updated', ids.teamRoot, {
        grantee: { type: 'user', id: ids.grace },
        old_role: 'view',
        new_role: 'manage',
      }),
    )
    db.preferences = { locale: 'et' }
    renderApp(`${team}/admin/audit`)
    const file = (await screen.findByText(/andis kasutajale Grace Hopper/)).closest('li')!
    await waitFor(() => expect(file).toHaveTextContent('andis kasutajale Grace Hopper õiguse muuta faili engine-specs.txt'))
    expect(within(file).getByRole('link', { name: 'engine-specs.txt' })).toBeInTheDocument()
    const email = (await screen.findByText(/jagas aadressile kathleen@example.com/)).closest('li')!
    expect(email).toHaveTextContent('jagas aadressile kathleen@example.com õiguse vaadata faili engine-specs.txt; ta võib liituda külalisena')
    const folder = (await screen.findByText(/muutis kasutaja Grace Hopper ligipääsu/)).closest('li')!
    expect(folder).toHaveTextContent('muutis kasutaja Grace Hopper ligipääsu kaustale Failid: vaatamisõigus → haldamisõigus')
    const lost = (await screen.findByText(/võttis kasutajalt Grace Hopper/)).closest('li')!
    expect(lost).toHaveTextContent('võttis kasutajalt Grace Hopper õiguse muuta faili või kausta')
    expect(within(lost).queryByRole('link')).not.toBeInTheDocument()
  })

  it('keeps non-admins out', async () => {
    db.tenants[1].role = 'member'
    renderApp(`${team}/admin/audit`)
    expect(await screen.findByText('Only admins and owners of Analytical Engines can open these pages.')).toBeInTheDocument()
  })

  it('keeps guests out of the members page', async () => {
    db.tenants[1].role = 'guest'
    renderApp(`${team}/admin/members`)
    expect(await screen.findByText('Only admins and owners of Analytical Engines can open these pages.')).toBeInTheDocument()
  })

  it('shows members the people of the space read-only, with their content roles (0003-1)', async () => {
    db.tenants[1].role = 'member'
    renderApp(`${team}/admin/members`)
    expect(await screen.findByText('The people of Analytical Engines. Only admins can change roles.')).toBeInTheDocument()
    const row = (await screen.findByRole('rowheader', { name: /^Grace Hopper/ })).closest('tr')!
    expect(within(row).getByText('Can edit')).toBeInTheDocument()
    expect(within(row).queryByRole('button')).not.toBeInTheDocument()
    expect(screen.queryByRole('navigation', { name: 'Space settings' })).not.toBeInTheDocument()
  })

  it('shows how many open invitations end when removing or demoting an admin (AUTH-3)', async () => {
    const grace = db.members.find((m) => m.tenant_id === ids.team && m.user_id === ids.grace)!
    grace.role = 'admin'
    grace.content_role = null
    db.invitations.push({
      id: '0190a000-0000-7000-8000-000000000991',
      tenant_id: ids.team,
      email: 'pending-by-grace@example.com',
      role: 'admin',
      content_role: null,
      invited_by: { actor: { kind: 'user', id: ids.grace, display_name: 'Grace Hopper' }, on_behalf_of: null },
      created_at: '2026-11-05T10:00:00Z',
      expires_at: new Date(Date.now() + 86400_000).toISOString(),
      accepted_at: null,
    })
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, /Role of Grace Hopper/, /^Member/)
    const demote = await dialog('Make Grace Hopper a member?')
    expect(await within(demote).findByText('1 open invitation they sent will also be cancelled.')).toBeInTheDocument()
    await user.click(within(demote).getByRole('button', { name: 'Cancel' }))

    await user.click(screen.getByRole('button', { name: 'More actions for Grace Hopper' }))
    await user.click(screen.getByRole('menuitem', { name: 'Remove from Analytical Engines' }))
    const remove = await dialog('Remove Grace Hopper from Analytical Engines?')
    expect(await within(remove).findByText('1 open invitation they sent will also be cancelled.')).toBeInTheDocument()
    await user.click(within(remove).getByRole('button', { name: 'Remove Grace Hopper' }))
    expect(await screen.findByText('Removed Grace Hopper from Analytical Engines.')).toBeInTheDocument()
    expect(db.invitations.some((i) => i.id === '0190a000-0000-7000-8000-000000000991')).toBe(false)
  })

  it('counts the open invitations on all pages of the list (AUTH-3)', async () => {
    const grace = db.members.find((m) => m.tenant_id === ids.team && m.user_id === ids.grace)!
    grace.role = 'admin'
    grace.content_role = null
    // More than 20 pages of 100; the invitations of Grace are the first and the last.
    for (let n = 0; n <= 2100; n++) {
      const sender = n === 0 || n === 2100 ? ids.grace : ids.ada
      db.invitations.push({
        id: `0190a000-0000-7000-8000-${String(n).padStart(12, '0')}`,
        tenant_id: ids.team,
        email: `pending-${n}@example.com`,
        role: 'admin',
        content_role: null,
        invited_by: { actor: { kind: 'user', id: sender, display_name: 'Somebody' }, on_behalf_of: null },
        created_at: '2026-11-05T10:00:00Z',
        expires_at: new Date(Date.now() + 86400_000).toISOString(),
        accepted_at: null,
      })
    }
    const { user } = renderApp(`${team}/admin/members`)
    await choose(user, /Role of Grace Hopper/, /^Member/)
    const demote = await dialog('Make Grace Hopper a member?')
    expect(await within(demote).findByText('2 open invitations they sent will also be cancelled.', undefined, { timeout: 5000 })).toBeInTheDocument()
  })
})
