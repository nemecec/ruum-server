// What the page remembers: it belongs to one session, one space and one link.
import { act, render, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { platformAccess } from '../../api/admin'
import { client } from '../../api/client'
import { NamesProvider } from '../../app/names'
import { knownSpaceName, rememberSpaceNames } from '../../app/sharedSpaces'
import { useNames, type Names } from '../../app/useNames'
import { appIds } from '../../mocks/apps'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
import { setPlatformAdmin } from '../../mocks/platform'
import { checked } from '../../pages/files/emailChecks'
import { grantEmails, rememberGrantEmail } from '../../pages/files/grantEmails'
import { ids, personal, renderApp, team } from '../render'
import { recordRequests } from '../requests'

const KEPT = 'ruum.invitationToken'
const TYPED = 'ruum.grantEmails'

afterEach(() => {
  sessionStorage.clear()
  localStorage.removeItem(TYPED)
  checked.clear()
  window.history.replaceState(null, '', '/')
})

const signOutButton = async () => within(await screen.findByRole('navigation', { name: 'Main' })).getByRole('button', { name: 'Sign out' })

describe('the token of an invitation link', () => {
  it('leaves the address and the storage at once, and the invitation still works', async () => {
    const seen = recordRequests()
    sessionStorage.setItem(KEPT, 'demo-expired')
    window.history.replaceState(null, '', '/invitations/accept#token=demo-invite')
    const { user, router } = renderApp('/invitations/accept?token=demo-invite&from=mail#token=demo-invite')
    const join = await screen.findByRole('button', { name: 'Join Lovelace Lab' })
    await waitFor(() => expect(router.state.location).toMatchObject({ pathname: '/invitations/accept', search: '?from=mail', hash: '' }))
    expect(window.location.hash).toBe('')
    expect(sessionStorage.getItem(KEPT)).toBeNull()
    await user.click(join)
    await waitFor(() => expect(seen.find((r) => r.path === '/v1/invitations/accept')?.body).toEqual({ token: 'demo-invite' }))
  })

  it('takes the kept token after sign-in once', async () => {
    sessionStorage.setItem(KEPT, 'demo-invite')
    const first = renderApp('/invitations/accept')
    expect(await screen.findByRole('button', { name: 'Join Lovelace Lab' })).toBeInTheDocument()
    expect(sessionStorage.getItem(KEPT)).toBeNull()
    first.unmount()
    renderApp('/invitations/accept')
    expect(await screen.findByRole('heading', { name: 'Open the invitation link again' })).toBeInTheDocument()
  })

  it('prefers the token of the address over a kept one', async () => {
    sessionStorage.setItem(KEPT, 'demo-revoked')
    renderApp('/invitations/accept?token=demo-invite')
    expect(await screen.findByRole('button', { name: 'Join Lovelace Lab' })).toBeInTheDocument()
    expect(sessionStorage.getItem(KEPT)).toBeNull()
  })

  it('prefers the token of the address on the sign-in page too', async () => {
    db.signedIn = false
    sessionStorage.setItem(KEPT, 'demo-revoked')
    renderApp('/invitations/accept?token=demo-invite')
    expect(await screen.findByText(/^Sign in, or make a free account, to join Lovelace Lab\./)).toBeInTheDocument()
  })

  it('starts afresh for another link in the same tab', async () => {
    const { router } = renderApp('/invitations/accept#token=demo-expired')
    expect(await screen.findByRole('heading', { name: 'The invitation to Lovelace Lab has ended' })).toBeInTheDocument()
    await act(() => router.navigate('/invitations/accept#token=demo-invite'))
    expect(await screen.findByRole('button', { name: 'Join Lovelace Lab' })).toBeInTheDocument()
  })

  it.each([
    ['demo-expired', 'The invitation to Lovelace Lab has ended'],
    ['demo-revoked', "This invitation doesn't work any more"],
    ['unknown-token', "This invitation doesn't work any more"],
  ])('is forgotten at an ended invitation (%s)', async (token, title) => {
    sessionStorage.setItem(KEPT, token)
    const first = renderApp('/invitations/accept')
    expect(await screen.findByRole('heading', { name: title })).toBeInTheDocument()
    expect(sessionStorage.getItem(KEPT)).toBeNull()
    first.unmount()
    renderApp('/invitations/accept')
    expect(await screen.findByRole('heading', { name: 'Open the invitation link again' })).toBeInTheDocument()
  })

  it('still works after a sign-in when the page opened without a session', async () => {
    db.signedIn = false
    rememberGrantEmail(ids.charles, 'g1', 'typed@example.com')
    const first = renderApp('/invitations/accept#token=demo-invite')
    await screen.findByRole('heading', { name: 'Sign in to Ruum' })
    await waitFor(() => expect(localStorage.getItem(TYPED)).toBeNull())
    expect(sessionStorage.getItem(KEPT)).toBe('demo-invite')
    first.unmount()
    db.signedIn = true
    renderApp('/invitations/accept')
    expect(await screen.findByRole('button', { name: 'Join Lovelace Lab' })).toBeInTheDocument()
  })

  it('is forgotten at "Not now"', async () => {
    const seen = recordRequests()
    const { user, router } = renderApp('/invitations/accept#token=demo-invite')
    await user.click(await screen.findByRole('link', { name: 'Not now' }))
    await screen.findByRole('heading', { name: 'Files' })
    expect(sessionStorage.getItem(KEPT)).toBeNull()
    await act(() => router.navigate('/invitations/accept'))
    expect(await screen.findByRole('heading', { name: 'Open the invitation link again' })).toBeInTheDocument()
    expect(seen.filter((r) => r.path === '/v1/invitations/preview')).toHaveLength(1)
  })

  it('is forgotten when the sign-in leads to another page', async () => {
    sessionStorage.setItem(KEPT, 'demo-invite')
    renderApp(`${personal}/files`)
    await screen.findByRole('heading', { name: 'Files' })
    await waitFor(() => expect(sessionStorage.getItem(KEPT)).toBeNull())
  })

  it('waits for the sign-in when the session ends on the page', async () => {
    const { user, router } = renderApp('/invitations/accept#token=demo-invite')
    const join = await screen.findByRole('button', { name: 'Join Lovelace Lab' })
    db.signedIn = false
    window.history.replaceState(null, '', '/invitations/accept')
    await user.click(join)
    await screen.findByRole('heading', { name: 'Sign in to Ruum' })
    expect(sessionStorage.getItem(KEPT)).toBe('demo-invite')
    expect(router.state.location.search).toBe('?return_to=%2Finvitations%2Faccept')
  })
})

describe('the names of a space', () => {
  it('never show in another space, also from a late answer', async () => {
    let names!: Names
    const rendered: string[] = []
    function Probe({ space }: { space: string }) {
      names = useNames()
      const seen = [names.person(ids.charles)?.name, names.person(ids.charles)?.email, names.agent(ids.agentClaude)?.name]
      rendered.push(`${space}: ${seen.filter(Boolean).join(' ')}`)
      return null
    }
    let answer = () => {}
    const late = new Promise<void>((done) => (answer = done))
    server.use(
      http.get('*/v1/tenants/:id/members', async ({ params }) => {
        if (params.id === ids.team) {
          return HttpResponse.json({ items: [{ user_id: ids.charles, display_name: 'Charles Babbage', email: 'charles@example.com' }], next_cursor: null })
        }
        await late
        return HttpResponse.json({ items: [], next_cursor: null })
      }),
      http.get('*/v1/agents', ({ request }) =>
        HttpResponse.json({
          items: request.headers.get('Ruum-Tenant') === ids.team ? [{ id: ids.agentClaude, name: 'Team helper', owner_id: ids.charles }] : [],
          next_cursor: null,
        }),
      ),
    )
    const page = (space: string) => (
      <NamesProvider tenantId={space} canListMembers me={{ id: ids.ada, name: 'Ada', email: 'ada@example.com' }}>
        <Probe space={space} />
      </NamesProvider>
    )
    const view = render(page(ids.team))
    await waitFor(() => expect(rendered.at(-1)).toBe(`${ids.team}: Charles Babbage charles@example.com Team helper`))
    const learnInTeam = names.learn
    view.rerender(page(ids.personal))
    act(() => learnInTeam(ids.charles, { name: 'Charles Babbage' }))
    await act(async () => answer())
    await waitFor(() => expect(rendered.at(-1)).toBe(`${ids.personal}: `))
    expect(rendered.filter((r) => r.startsWith(ids.personal) && r !== `${ids.personal}: `)).toEqual([])
  })
})

describe('what a session leaves', () => {
  async function fill() {
    setPlatformAdmin(true)
    rememberSpaceNames([{ node: { tenant_id: ids.guest }, tenant_name: 'Engine Works' }] as never)
    checked.add(ids.notes)
    rememberGrantEmail(ids.ada, 'g1', 'charles@example.com')
    sessionStorage.setItem(KEPT, 'demo-invite')
  }
  async function expectClean() {
    expect(knownSpaceName(ids.guest)).toBeUndefined()
    expect(checked.size).toBe(0)
    expect(localStorage.getItem(TYPED)).toBeNull()
    expect(sessionStorage.getItem(KEPT)).toBeNull()
    expect(screen.queryByText('Moved notes.md to the trash.')).not.toBeInTheDocument()
    // The next person is asked for again, and no call names the space of the last one.
    const seen = recordRequests()
    await platformAccess().catch(() => {})
    expect(seen.some((r) => r.path === '/v1/platform/access')).toBe(true)
    await client.GET('/v1/agents', {}).catch(() => {})
    await waitFor(() => expect(seen.some((r) => r.path === '/v1/agents')).toBe(true))
    expect(seen.find((r) => r.path === '/v1/agents')!.headers.get('Ruum-Tenant')).toBeNull()
  }
  async function trashNotes(user: ReturnType<typeof renderApp>['user']) {
    await user.click(await screen.findByRole('checkbox', { name: 'Select notes.md' }))
    await user.click(within(screen.getByRole('region', { name: 'Selection' })).getByRole('button', { name: 'Move to trash' }))
    await screen.findByText('Moved notes.md to the trash.')
  }

  it('is cleared at sign-out', async () => {
    const { user, assign } = renderApp(`${personal}/files`)
    await trashNotes(user)
    await fill()
    await user.click(await signOutButton())
    await vi.waitFor(() => expect(assign).toHaveBeenCalledWith('/signin?signed_out=1'))
    // The contract check of the mock refuses a call without its space: this one is the test's own.
    server.use(http.get('*/v1/agents', () => HttpResponse.json({ items: [], next_cursor: null })))
    await expectClean()
  })

  it('is cleared when a call answers 401', async () => {
    const { user } = renderApp(`${personal}/files`)
    await trashNotes(user)
    await fill()
    db.signedIn = false
    await user.click(screen.getByRole('link', { name: 'Documents' }))
    await screen.findByRole('heading', { name: 'Sign in to Ruum' })
    server.use(http.get('*/v1/agents', () => HttpResponse.json({ items: [], next_cursor: null })))
    await expectClean()
  })

  it('is cleared at "Sign in with another account"', async () => {
    const lost = () => HttpResponse.json({ error: { code: 'not_found', message: 'Node not found.' } }, { status: 404 })
    server.use(http.get('*/v1/nodes/:id', ({ params }) => (params.id === ids.teamSpecs ? lost() : undefined)))
    const { user, assign } = renderApp(`${team}/item/${ids.teamSpecs}`)
    const again = await screen.findByRole('button', { name: 'Sign in with another account' })
    await fill()
    await user.click(again)
    await waitFor(() => expect(assign).toHaveBeenCalled())
    server.use(http.get('*/v1/agents', () => HttpResponse.json({ items: [], next_cursor: null })))
    await expectClean()
  })

  it('stays when the sign-out fails', async () => {
    server.use(http.post('*/v1/auth/logout', () => HttpResponse.json({ error: { code: 'internal', message: 'boom' } }, { status: 500 })))
    const { user, assign } = renderApp(`${personal}/files`)
    await signOutButton()
    rememberGrantEmail(ids.ada, 'g1', 'charles@example.com')
    await user.click(await signOutButton())
    expect((await screen.findAllByText(/went wrong|try again/i)).length).toBeGreaterThan(0)
    expect(assign).not.toHaveBeenCalled()
    expect(grantEmails(ids.ada)).toEqual({ g1: 'charles@example.com' })
  })
})

describe('the addresses that a person typed for a share', () => {
  const grantId = '0190a000-0000-7000-8000-000000000701'
  /** Opens the share dialog of a file whose share names nobody: the server left the person out. */
  async function openShare() {
    db.grants.find((g) => g.id === grantId)!.grantee = { type: 'user', id: '0190a000-0000-7000-8000-0000000000ff' }
    const { user } = renderApp(`${personal}/files`)
    await user.click(await screen.findByRole('button', { name: 'Details of notes.md' }))
    await user.click(within(await screen.findByRole('region', { name: 'notes.md' })).getByRole('button', { name: 'Share' }))
    const d = await screen.findByRole('dialog', { name: 'Share notes.md' })
    return within(d).findByRole('region', { name: 'People with access' })
  }

  it('show to that person', async () => {
    rememberGrantEmail(ids.ada, grantId, 'typed@example.com')
    expect(await within(await openShare()).findByText('typed@example.com')).toBeInTheDocument()
  })

  it.each([
    ['of another person', () => rememberGrantEmail(ids.charles, grantId, 'typed@example.com')],
    ['kept without a person', () => localStorage.setItem(TYPED, JSON.stringify({ [grantId]: 'typed@example.com' }))],
  ])('go when a person signs in: those %s', async (_, keep) => {
    keep()
    expect(await within(await openShare()).findByText('A person outside this space')).toBeInTheDocument()
    expect(screen.queryByText('typed@example.com')).not.toBeInTheDocument()
    expect(localStorage.getItem(TYPED)).toBeNull()
  })

  it('go when the session ended before the page opened', async () => {
    db.signedIn = false
    rememberGrantEmail(ids.ada, grantId, 'typed@example.com')
    renderApp(`${personal}/files`)
    await screen.findByRole('heading', { name: 'Sign in to Ruum' })
    expect(localStorage.getItem(TYPED)).toBeNull()
  })

  it('never mix with those of the person before', () => {
    rememberGrantEmail(ids.charles, 'g1', 'one@example.com')
    rememberGrantEmail(ids.ada, 'g2', 'two@example.com')
    expect(grantEmails(ids.ada)).toEqual({ g2: 'two@example.com' })
    expect(grantEmails(ids.charles)).toEqual({})
  })
})

describe('Undo after a change of space', () => {
  it('restores the version in the space of the file', async () => {
    const { user, router } = renderApp(`${personal}/files?node=${ids.notes}&panel=versions`)
    const panel = await screen.findByRole('region', { name: 'Versions of notes.md' })
    await user.click((await within(panel).findAllByRole('button', { name: /^Restore version/ }))[0])
    await user.click(within(await screen.findByRole('dialog', { name: /^Restore the version of / })).getByRole('button', { name: 'Restore' }))
    const undo = await screen.findByRole('button', { name: 'Undo' })
    await act(() => router.navigate(`${team}/files`))
    await screen.findByRole('button', { name: /^Analytical Engines \(change space\)/ })
    const seen = recordRequests()
    await user.click(undo)
    await waitFor(() => expect(seen.some((r) => r.method === 'POST' && r.path.endsWith('/restore'))).toBe(true))
    expect(screen.queryByText(/^Not undone/)).not.toBeInTheDocument()
    expect(seen.find((r) => r.method === 'POST' && r.path.endsWith('/restore'))!.headers.get('Ruum-Tenant')).toBe(ids.personal)
  })

  it('publishes the version again in the space of the app', async () => {
    const { user, router } = renderApp(`${team}/apps/${appIds.app}/versions`)
    await user.click(await screen.findByRole('button', { name: 'Go back to Version 1' }))
    await user.click(within(await screen.findByRole('dialog', { name: 'Go back to Version 1?' })).getByRole('button', { name: /^Go back/ }))
    await undoFrom(user, router, '/publish')
  })

  it('gives the role again in the space of the app', async () => {
    const { user, router } = renderApp(`${team}/apps/${appIds.app}/settings`)
    await user.click(await screen.findByRole('button', { name: 'Remove approver for Charles Babbage' }))
    await undoFrom(user, router, '/role-grants')
  })

  /** Goes to the personal space, clicks Undo there, and checks the space of the call. */
  async function undoFrom(user: ReturnType<typeof renderApp>['user'], router: ReturnType<typeof renderApp>['router'], path: string) {
    const undo = await screen.findByRole('button', { name: 'Undo' })
    await act(() => router.navigate(`${personal}/files`))
    await screen.findByRole('link', { name: 'Documents' })
    const seen = recordRequests()
    await user.click(undo)
    await waitFor(() => expect(seen.some((r) => r.method === 'POST' && r.path.endsWith(path))).toBe(true))
    expect(seen.find((r) => r.method === 'POST' && r.path.endsWith(path))!.headers.get('Ruum-Tenant')).toBe(ids.team)
  }

  it('says when it could not undo', async () => {
    server.use(http.post('*/v1/nodes/:id/restore', () => HttpResponse.json({ error: { code: 'internal', message: 'boom' } }, { status: 500 })))
    const { user } = renderApp(`${personal}/files`)
    await user.click(await screen.findByRole('checkbox', { name: 'Select notes.md' }))
    await user.click(within(screen.getByRole('region', { name: 'Selection' })).getByRole('button', { name: 'Move to trash' }))
    await user.click(await screen.findByRole('button', { name: 'Undo' }))
    expect(await screen.findByText(/^Not undone\. /)).toBeInTheDocument()
  })
})

describe('a share link page', () => {
  it('starts afresh for another link', async () => {
    const { router } = renderApp('/s#demo-folder')
    expect(await screen.findByRole('heading', { name: 'Documents', level: 1 })).toBeInTheDocument()
    await act(() => router.navigate('/s#demo-locked'))
    // Nothing of the first link stays while the second one opens.
    expect(screen.queryByRole('heading', { name: 'Documents' })).not.toBeInTheDocument()
    expect(await screen.findByRole('heading', { name: 'This link has a password' })).toBeInTheDocument()
  })

  it('drops a late answer for the link before', async () => {
    let answer = () => {}
    const late = new Promise<void>((done) => (answer = done))
    server.use(
      http.post('*/v1/share-links/resolve', async ({ request }) => {
        if (((await request.clone().json()) as { token: string }).token !== 'demo-folder') return undefined
        await late
        return HttpResponse.json({ error: { code: 'internal', message: 'boom' } }, { status: 500 })
      }),
    )
    const { router } = renderApp('/s#demo-folder')
    await act(() => router.navigate('/s#demo-locked'))
    expect(await screen.findByRole('heading', { name: 'This link has a password' })).toBeInTheDocument()
    await act(async () => {
      answer()
      await new Promise((r) => setTimeout(r, 50))
    })
    expect(screen.getByRole('heading', { name: 'This link has a password' })).toBeInTheDocument()
  })

  it('says that a damaged link does not work', async () => {
    renderApp('/s#%E0%A4%A')
    expect(await screen.findByRole('heading', { name: "This link doesn't work any more" })).toBeInTheDocument()
  })
})
