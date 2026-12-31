import { screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
import { PEOPLE_MAX_AGE_MS } from '../../pages/files/spacePeople'
import { choose, dialog, ids, personal, renderApp, team } from '../render'
import { recordRequests } from '../requests'

async function openShare(path: string, name: string) {
  const app = renderApp(path)
  await app.user.click(await screen.findByRole('button', { name: `Details of ${name}` }))
  const details = await screen.findByRole('region', { name })
  await app.user.click(within(details).getByRole('button', { name: 'Share' }))
  return { ...app, d: await dialog(`Share ${name}`) }
}

describe('share dialog', () => {
  it('shares with a person by email and role, notifies them, and says what Ruum emailed (0003-3)', async () => {
    const seen = recordRequests()
    const { user, d } = await openShare(`${personal}/files`, 'notes.md')
    expect(await within(d).findByText('Charles Babbage')).toBeInTheDocument()
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'grace@example.com')
    await user.selectOptions(within(form).getByRole('combobox', { name: 'Access' }), 'comment')
    // The meaning of the role is under the menu.
    expect(within(d).getByText('Can comment: see and comment')).toBeInTheDocument()
    expect(within(form).getByText('They sign in with this address to open it.')).toBeInTheDocument()
    // "Notify people" is on by default, with an optional message; no invitation box any more.
    expect(within(form).getByRole('checkbox', { name: 'Notify people' })).toBeChecked()
    expect(within(form).queryByRole('checkbox', { name: /invitation/ })).not.toBeInTheDocument()
    await user.type(within(form).getByRole('textbox', { name: 'Message (optional)' }), 'The notes of Monday.')
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    expect(await within(d).findByText('Shared with grace@example.com. Ruum emailed them.')).toBeInTheDocument()
    expect(await within(d).findByText('grace@example.com')).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path === `/v1/nodes/${ids.notes}/grants`)
    expect(post?.body).toEqual({ grantee: { type: 'email', email: 'grace@example.com' }, role: 'comment', notify: true, message: 'The notes of Monday.' })
    // The share dialog never creates an invitation (decision 0003-3).
    expect(seen.some((r) => r.path.endsWith('/invitations'))).toBe(false)

    // A second share to the same person within 10 minutes sends no mail, and the dialog says so.
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'grace@example.com')
    await user.selectOptions(within(form).getByRole('combobox', { name: 'Access' }), 'view')
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    expect(
      await within(d).findByText("Shared with grace@example.com. Ruum didn't email them this time. They'll find it under Shared with me."),
    ).toBeInTheDocument()
  })

  it('shares with a person outside the space in plain words, without mail, and offers a link that needs no account', async () => {
    const seen = recordRequests()
    const { user, d } = await openShare(`${personal}/files`, 'notes.md')
    await within(d).findByText('Charles Babbage')
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'cara@example.com')
    expect(
      within(form).getByText(
        "cara@example.com isn't in your personal space. To open notes.md, they join it as a guest.",
      ),
    ).toBeInTheDocument()
    // Never "make an account".
    expect(within(form).queryByText(/make a free/)).not.toBeInTheDocument()
    // The way without an account is offered, and leads to the link form.
    await user.click(within(form).getByRole('button', { name: 'Use a link instead' }))
    expect(within(within(d).getByRole('form', { name: 'Create a link' })).getByRole('combobox', { name: 'Access' })).toHaveFocus()
    // Without "Notify people" there is no message field and no word about mail.
    await user.click(within(form).getByRole('checkbox', { name: 'Notify people' }))
    expect(within(form).queryByRole('textbox', { name: 'Message (optional)' })).not.toBeInTheDocument()
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    expect(await within(d).findByText('Shared with cara@example.com.')).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path === `/v1/nodes/${ids.notes}/grants`)
    expect(post?.body).toEqual({ grantee: { type: 'email', email: 'cara@example.com' }, role: 'view', notify: false })
    expect(seen.some((r) => r.path.endsWith('/invitations'))).toBe(false)
    // The new row is an email grant: invited, not joined yet.
    const row = (await within(d).findByText('cara@example.com', { selector: 'li *, li' })).closest('li')!
    expect(row).toHaveTextContent('Invited, not joined yet')
  })

  it('says when sharing is too fast (429)', async () => {
    server.use(
      http.post('*/v1/nodes/:id/grants', () =>
        HttpResponse.json({ error: { code: 'rate_limited', message: 'Too many grants.' } }, { status: 429 }),
      ),
    )
    const { user, d } = await openShare(`${personal}/files`, 'notes.md')
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'cara@example.com')
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    expect(
      await within(d).findByText('You shared with many people in a short time. Wait a few minutes, then try again.'),
    ).toBeInTheDocument()
  })

  it('shares with a person chosen from the space by user ID', async () => {
    const seen = recordRequests()
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'grace h')
    const choices = await within(form).findByRole('group', { name: 'People in Analytical Engines:' })
    await user.click(within(choices).getByRole('button', { name: 'Grace Hopper' }))
    expect(within(form).queryByRole('textbox', { name: 'Email' })).not.toBeInTheDocument()
    // Grace is a member who can edit: a share can't give her less than that, and the form says so.
    expect(within(form).getByRole('note')).toHaveTextContent(
      'Grace Hopper already has "Can edit" everywhere in Analytical Engines from their role there. A share can\'t give them less. To let them see only some folders, make them a guest under Members.',
    )
    // The way back to the email field.
    await user.click(within(form).getByRole('button', { name: 'Share with someone else instead' }))
    await user.click(within(form).getByRole('button', { name: 'Grace Hopper' }))
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    expect(
      await within(d).findByText(
        'Shared engine-specs.txt with Grace Hopper. They already have "Can edit" in Analytical Engines from their role there. Ruum emailed them.',
      ),
    ).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path === `/v1/nodes/${ids.teamSpecs}/grants`)
    expect(post?.body).toEqual({ grantee: { type: 'user', id: ids.grace }, role: 'view', notify: true })
    expect(seen.some((r) => r.path.endsWith('/invitations'))).toBe(false)
    // The row names her, never "Invited, not joined yet".
    const people = within(d).getByRole('region', { name: 'People with access' })
    const row = (await within(people).findByText('Grace Hopper')).closest('li')!
    expect(row).not.toHaveTextContent('Invited, not joined yet')
    expect(row).toHaveTextContent('Has "Can edit" everywhere in Analytical Engines from their role there; this share gives them nothing more.')
    // The form is ready for the next person.
    expect(within(form).getByRole('textbox', { name: 'Email' })).toHaveValue('')
  })

  it('sends a typed address of a member as an address, and names the person that the server answers', async () => {
    const seen = recordRequests()
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'Grace@Example.com')
    // The page does not say whose address it is.
    expect(within(form).queryByRole('button', { name: /Grace Hopper/ })).not.toBeInTheDocument()
    expect(within(form).queryByRole('note')).not.toBeInTheDocument()
    expect(within(form).getByText('They sign in with this address to open it.')).toBeInTheDocument()
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    expect(
      await within(d).findByText(
        'Shared engine-specs.txt with Grace Hopper. They already have "Can edit" in Analytical Engines from their role there. Ruum emailed them.',
      ),
    ).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path === `/v1/nodes/${ids.teamSpecs}/grants`)
    expect(post?.body).toEqual({ grantee: { type: 'email', email: 'Grace@Example.com' }, role: 'view', notify: true })
    // The browser remembers only addresses that wait.
    expect(localStorage.getItem('ruum.grantEmails') ?? '').not.toContain('Grace@Example.com')
  })

  it('offers nobody for an address, also when it is the name of a person', async () => {
    const inTeam = (id: string) => db.members.find((m) => m.user_id === id && m.tenant_id === ids.team)!
    inTeam(ids.grace).display_name = 'grace@example.com'
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    const field = within(form).getByRole('textbox', { name: 'Email' })
    await user.type(field, 'babb')
    expect(await within(form).findByRole('button', { name: 'Charles Babbage' })).toBeInTheDocument()
    await user.clear(field)
    await user.type(field, 'grace')
    expect(within(form).queryByRole('group')).not.toBeInTheDocument()
    await user.type(field, '@example.com')
    expect(within(form).queryByRole('group')).not.toBeInTheDocument()
  })

  it('does not offer two people with one name', async () => {
    db.members.find((m) => m.user_id === ids.charles && m.tenant_id === ids.team)!.display_name = 'Grace Hopper'
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const people = within(d).getByRole('region', { name: 'People with access' })
    await within(people).findByText('2 owners and admins of Analytical Engines')
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'hopper')
    expect(within(form).queryByRole('group')).not.toBeInTheDocument()
  })

  it.each([
    ['a character that does not show', 'Grace Hopper\u200b', 'grace hopper'],
    ['a second space', 'Grace  Hopper', 'grace hopper'],
    ['a blank that is no space', 'Grace\u2800Hopper', 'grace hopper'],
    ['blanks at the end', 'Grace Hopper\u2800\u{1D159}\uFFFC', 'grace hopper'],
    ['a mark on a space', 'Grace \u0301Hopper', 'grace hopper'],
    ['another form of its letters', 'Ｇrace Hopper', 'grace hopper'],
    ['a letter in two parts', 'Zo\u0065\u0308 Hopper', 'hopper', 'Zo\u00eb Hopper'],
  ])('offers neither of two people whose names differ only by %s', async (_what, guestName, text, memberName = 'Grace Hopper') => {
    const grace = db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!
    grace.display_name = memberName
    db.members.push({ ...grace, user_id: '0190a000-0000-7000-8000-0000000007e1', email: 'dana@example.com', display_name: guestName, role: 'guest', content_role: null })
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    const field = within(form).getByRole('textbox', { name: 'Email' })
    // The list of people is there.
    await user.type(field, 'babb')
    expect(await within(form).findByRole('button', { name: 'Charles Babbage' })).toBeInTheDocument()
    await user.clear(field)
    await user.type(field, text)
    expect(within(form).queryByRole('group')).not.toBeInTheDocument()
  })

  it('does not offer a name with characters that do not show, and shows them after a share', async () => {
    db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!.display_name = 'Grace\u200b Hopper'
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    const field = within(form).getByRole('textbox', { name: 'Email' })
    await user.type(field, 'babb')
    expect(await within(form).findByRole('button', { name: 'Charles Babbage' })).toBeInTheDocument()
    await user.clear(field)
    await user.type(field, 'hopper')
    expect(within(form).queryByRole('group')).not.toBeInTheDocument()
    await user.clear(field)
    await user.type(field, 'grace@example.com')
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    expect(await within(d).findByText(/^Shared engine-specs\.txt with Grace⟨U\+200B⟩ Hopper\./)).toBeInTheDocument()
    const people = within(d).getByRole('region', { name: 'People with access' })
    expect(await within(people).findByText('Grace⟨U+200B⟩ Hopper')).toBeInTheDocument()
  })

  it('does not offer a person with the name of the caller', async () => {
    db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!.display_name = 'Ada Lovelace'
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    const field = within(form).getByRole('textbox', { name: 'Email' })
    await user.type(field, 'babb')
    expect(await within(form).findByRole('button', { name: 'Charles Babbage' })).toBeInTheDocument()
    await user.clear(field)
    await user.type(field, 'lovelace')
    expect(within(form).queryByRole('group')).not.toBeInTheDocument()
  })

  it('marks a guest as one, before and after the choice', async () => {
    const grace = db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!
    // The first letter of the guest's surname is Cyrillic: the names look the same, so both marks show.
    const guest = '0190a000-0000-7000-8000-0000000007e1'
    db.members.push({ ...grace, user_id: guest, email: 'dana@example.com', display_name: 'Grace \u041dopper', role: 'guest', content_role: null })
    const seen = recordRequests()
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'grace')
    expect(await within(form).findByRole('button', { name: 'Grace Hopper' })).toBeInTheDocument()
    await user.click(within(form).getByRole('button', { name: 'Grace \u041dopper (guest, mixed alphabets)' }))
    expect(within(form).getByText('Grace \u041dopper (guest, mixed alphabets)')).toBeInTheDocument()
    // Also in the line under the choice.
    expect(within(form).getByText(/^Grace \u041dopper \(guest, mixed alphabets\) is in Analytical Engines\./)).toBeInTheDocument()
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    await waitFor(() => expect(seen.find((r) => r.method === 'POST' && r.path === `/v1/nodes/${ids.teamSpecs}/grants`)?.body).toMatchObject({ grantee: { type: 'user', id: guest } }))
    // In the notice, and in the list of people with access with the control of the row (T-659).
    expect(await within(d).findByText('Shared with Grace \u041dopper (guest, mixed alphabets). Ruum emailed them.')).toBeInTheDocument()
    const people = within(d).getByRole('region', { name: 'People with access' })
    const control = await within(people).findByRole('button', { name: /Access of Grace \u041dopper \(guest, mixed alphabets\)$/ })
    expect(control.closest('li')).toHaveTextContent(/^Grace \u041dopper \(guest, mixed alphabets\)/)
  })

  it('marks the owner of the item like everybody else in the list (T-659, T-660)', async () => {
    const grace = db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!
    grace.role = 'guest'
    grace.content_role = null
    const node = db.nodes.find((n) => n.id === ids.teamSpecs)!
    node.owner_id = ids.grace
    const { d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const people = within(d).getByRole('region', { name: 'People with access' })
    expect((await within(people).findByText('Grace Hopper (guest)')).closest('li')).toBe(within(people).getAllByRole('listitem')[0])
  })

  it('marks the owner in the line for a person who cannot share (T-660)', async () => {
    db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!.display_name = 'Grace \u041dopper'
    const node = db.nodes.find((n) => n.id === ids.teamSpecs)!
    Object.assign(node, { owner_id: ids.grace, my_can_share: false })
    const { d } = await openShare(`${team}/files`, 'engine-specs.txt')
    expect(await within(d).findByText("You can see who has access, but you can't share this. Ask Grace \u041dopper (mixed alphabets).")).toBeInTheDocument()
  })

  it('marks a member whose name mixes alphabets in a word, before and after the share (T-660)', async () => {
    const grace = db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!
    const other = '0190a000-0000-7000-8000-0000000007e1'
    db.members.push({ ...grace, user_id: other, email: 'dana@example.com', display_name: 'Grace \u041dopper' })
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'grace')
    expect(await within(form).findByRole('button', { name: 'Grace Hopper' })).toBeInTheDocument()
    await user.click(within(form).getByRole('button', { name: 'Grace \u041dopper (mixed alphabets)' }))
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    expect(await within(d).findByText(/with Grace \u041dopper \(mixed alphabets\)\./)).toBeInTheDocument()
    const people = within(d).getByRole('region', { name: 'People with access' })
    expect(await within(people).findByRole('button', { name: /Access of Grace \u041dopper \(mixed alphabets\)$/ })).toBeInTheDocument()
  })

  it('says what "Notify people" does for a person of the space (T-664)', async () => {
    const grace = db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!
    grace.role = 'guest'
    grace.content_role = null
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'grace')
    await user.click(await within(form).findByRole('button', { name: 'Grace Hopper (guest)' }))
    const line = 'Grace Hopper (guest) is in Analytical Engines. They find engine-specs.txt under Shared with me.'
    expect(within(form).getByText(`${line} Ruum emails them too.`)).toBeInTheDocument()
    await user.click(within(form).getByRole('checkbox', { name: 'Notify people' }))
    expect(within(form).getByText(`${line} Ruum sends no email.`)).toBeInTheDocument()
  })

  describe('reads the people of the space again (T-661)', () => {
    const joined = '0190a000-0000-7000-8000-0000000007e2'
    const join = (over: Partial<(typeof db.members)[number]>) => {
      const grace = db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!
      db.members.push({ ...grace, user_id: joined, email: 'dana@example.com', display_name: 'Dana Scott', ...over })
    }
    const reads = (seen: ReturnType<typeof recordRequests>) => seen.filter((r) => r.method === 'GET' && r.path.startsWith(`/v1/tenants/${ids.team}/members`)).length
    const open = async () => {
      const seen = recordRequests()
      const app = await openShare(`${team}/files`, 'engine-specs.txt')
      const form = within(app.d).getByRole('form', { name: 'Add people' })
      const field = within(form).getByRole('textbox', { name: 'Email' })
      // The first list is there.
      await within(app.d).findByText('2 owners and admins of Analytical Engines')
      return { ...app, seen, form, field, first: reads(seen) }
    }
    afterEach(() => vi.restoreAllMocks())
    const later = (ms: number) => {
      const now = Date.now()
      vi.spyOn(Date, 'now').mockImplementation(() => now + ms)
    }

    it('when an address is not found, once per address', async () => {
      const { user, form, field, seen, first } = await open()
      join({})
      await user.type(field, 'dana@example.com')
      expect(within(form).getByText(/^dana@example\.com isn't in Analytical Engines\./)).toBeInTheDocument()
      await waitFor(() => expect(within(form).queryByText(/isn't in Analytical Engines/)).not.toBeInTheDocument())
      expect(reads(seen)).toBe(first + 1)
      await user.clear(field)
      await user.type(field, 'nobody@example.com')
      await waitFor(() => expect(reads(seen)).toBe(first + 2))
      await new Promise((r) => setTimeout(r, 700))
      expect(reads(seen)).toBe(first + 2)
      expect(within(form).getByText(/^nobody@example\.com isn't in Analytical Engines\./)).toBeInTheDocument()
    })

    it('when it is old, and not while it is new', async () => {
      const { user, form, field, seen, first } = await open()
      join({})
      await user.type(field, 'scot')
      expect(reads(seen)).toBe(first)
      expect(within(form).queryByRole('group')).not.toBeInTheDocument()
      later(PEOPLE_MAX_AGE_MS)
      await user.type(field, 't')
      expect(await within(form).findByRole('button', { name: 'Dana Scott' })).toBeInTheDocument()
      expect(reads(seen)).toBe(first + 1)
    })

    it('keeps the last list when a new read fails', async () => {
      const { user, form, field, seen, first } = await open()
      server.use(http.get('*/v1/tenants/:id/members', () => HttpResponse.json({ error: { code: 'internal', message: 'x' } }, { status: 500 })))
      later(PEOPLE_MAX_AGE_MS)
      await user.type(field, 'babb')
      await waitFor(() => expect(reads(seen)).toBeGreaterThan(first))
      await new Promise((r) => setTimeout(r, 50))
      expect(within(form).getByRole('button', { name: 'Charles Babbage' })).toBeInTheDocument()
      expect(reads(seen)).toBe(first + 1)
    })

    it('moves no name under the pointer, and refuses one that is no choice any more', async () => {
      const { user, form, field } = await open()
      // "Amber" comes first in the new list, and a second Grace Hopper joined.
      join({ display_name: 'Grace  Hopper' })
      const amber = { ...db.members[0], user_id: '0190a000-0000-7000-8000-0000000007e3', email: 'amber@example.com', display_name: 'Amber Grac' }
      const people = [amber, ...db.members.filter((m) => m.tenant_id === ids.team)]
      let answer = () => {}
      const asked = new Promise<void>((r) => (answer = r))
      server.use(http.get('*/v1/tenants/:id/members', () => asked.then(() => HttpResponse.json({ items: people, next_cursor: null }))))
      const names = () => within(within(form).getByRole('group')).getAllByRole('button').map((b) => b.textContent)
      later(PEOPLE_MAX_AGE_MS)
      await user.type(field, 'grac')
      expect(names()).toEqual(['Grace Hopper'])
      answer()
      await waitFor(() => expect(names()).toEqual(['Grace Hopper', 'Amber Grac']))
      await user.click(within(form).getByRole('button', { name: 'Grace Hopper' }))
      expect(within(form).getByText('The list of people changed. Choose again.')).toBeInTheDocument()
      expect(field).toHaveFocus()
      expect(names()).toEqual(['Amber Grac'])
      await user.click(within(form).getByRole('button', { name: 'Amber Grac' }))
      expect(within(form).queryByText('The list of people changed. Choose again.')).not.toBeInTheDocument()
      expect(within(form).queryByRole('textbox', { name: 'Email' })).not.toBeInTheDocument()
    })

    it('to name a guest who joined after the first read, in the notice', async () => {
      const { user, d, form, field } = await open()
      join({ role: 'guest', content_role: null })
      await user.type(field, 'dana@example.com{Enter}')
      expect(await within(d).findByText('Shared with Dana Scott (guest). Ruum emailed them.')).toBeInTheDocument()
      expect(form).toBeInTheDocument()
    })

    it('after a share with a new read, not with one that began before it', async () => {
      const { user, d, field, seen, first } = await open()
      const before = db.members.filter((m) => m.tenant_id === ids.team)
      let answer = () => {}
      const held = new Promise<void>((r) => (answer = r))
      server.use(http.get('*/v1/tenants/:id/members', () => held.then(() => HttpResponse.json({ items: before, next_cursor: null })), { once: true }))
      await user.type(field, 'dana@example.com')
      await waitFor(() => expect(reads(seen)).toBe(first + 1))
      join({ role: 'guest', content_role: null })
      await user.type(field, '{Enter}')
      expect(await within(d).findByText('Shared with Dana Scott (guest). Ruum emailed them.')).toBeInTheDocument()
      // The late answer of the older read changes nothing.
      answer()
      await new Promise((r) => setTimeout(r, 50))
      expect(within(d).getByRole('button', { name: /Access of Dana Scott \(guest\)$/ })).toBeInTheDocument()
    })
  })


  it('shows a share to an address that a member holds no more as one that waits', async () => {
    db.moved.add(ids.grace)
    const seen = recordRequests()
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.type(within(form).getByRole('textbox', { name: 'Email' }), 'grace@example.com')
    expect(within(form).queryByRole('button', { name: /Grace Hopper/ })).not.toBeInTheDocument()
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    expect(await within(d).findByText('Shared with grace@example.com. Ruum emailed them.')).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path === `/v1/nodes/${ids.teamSpecs}/grants`)
    expect(post?.body).toEqual({ grantee: { type: 'email', email: 'grace@example.com' }, role: 'view', notify: true })
    const people = within(d).getByRole('region', { name: 'People with access' })
    const row = (await within(people).findByText('grace@example.com')).closest('li')!
    expect(row).toHaveTextContent('Invited, not joined yet')
    expect(row).not.toHaveTextContent('Grace Hopper')
  })

  it('shows the access that comes from the space, by content role, and the caller\'s own (0003-1)', async () => {
    const { d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const people = within(d).getByRole('region', { name: 'People with access' })
    const admins = (await within(people).findByText('2 owners and admins of Analytical Engines')).closest('li')!
    expect(admins).toHaveTextContent('Can manage')
    const members = within(people).getByText('1 member of Analytical Engines').closest('li')!
    expect(members).toHaveTextContent('Can edit')
    const mine = within(people).getByText('You, from your role in the space').closest('li')!
    expect(mine).toHaveTextContent('As admin of Analytical Engines. A share here can\'t give you less.')
    expect(mine).toHaveTextContent('Can manage')
    expect(within(people).queryByText('Only you can see this.')).not.toBeInTheDocument()
  })

  it('shows one row for the space while everyone in it manages', async () => {
    db.members.find((m) => m.user_id === ids.grace && m.tenant_id === ids.team)!.content_role = 'manage'
    const { d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const people = within(d).getByRole('region', { name: 'People with access' })
    const row = (await within(people).findByText(/Everyone in Analytical Engines except guests/)).closest('li')!
    expect(row).toHaveTextContent('Can manage')
    await waitFor(() => expect(row).toHaveTextContent('3 people. Owners, admins and members have this access everywhere in Analytical Engines, and can share.'))
  })

  it('shares with everyone in the space, and says that view members get the role too (0003-1)', async () => {
    const seen = recordRequests()
    const { user, d } = await openShare(`${team}/files`, 'engine-specs.txt')
    const form = within(d).getByRole('form', { name: 'Add people' })
    await user.click(within(form).getByRole('button', { name: 'Share with everyone in Analytical Engines instead' }))
    await user.selectOptions(within(form).getByRole('combobox', { name: 'Access' }), 'edit')
    expect(within(form).getByRole('note')).toHaveTextContent('Everyone in Analytical Engines gets Can edit, also members who can only view.')
    expect(within(form).queryByRole('checkbox', { name: 'Notify people' })).not.toBeInTheDocument()
    await user.click(within(form).getByRole('button', { name: 'Share' }))
    expect(await within(d).findByText('Shared with Everyone in Analytical Engines.')).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path === `/v1/nodes/${ids.teamSpecs}/grants`)
    expect(post?.body).toEqual({ grantee: { type: 'tenant_members' }, role: 'edit', notify: false })
  })

  it('does not let a person change their own row, and says who added a grant', async () => {
    db.grants.push({
      id: '0190a000-0000-7000-8000-0000000007f1',
      node_id: ids.notes,
      grantee: { type: 'user', id: ids.ada },
      role: 'edit',
      inherited_from: null,
      created_by: { actor: { kind: 'user', id: ids.charles, display_name: 'Charles Babbage' }, on_behalf_of: null },
      created_at: '2026-11-01T10:00:00Z',
    })
    const { d } = await openShare(`${personal}/files`, 'notes.md')
    const people = within(d).getByRole('region', { name: 'People with access' })
    const mine = (await within(people).findByText(/\(you\)/)).closest('li')!
    expect(within(mine).queryByRole('combobox')).not.toBeInTheDocument()
    expect(within(mine).queryByRole('button', { name: /^Remove/ })).not.toBeInTheDocument()
    expect(mine).toHaveTextContent('added by Charles Babbage')
  })

  it('changes and removes access', async () => {
    const { user, d } = await openShare(`${personal}/files`, 'notes.md')
    // The owner is the first row.
    const people = within(d).getByRole('region', { name: 'People with access' })
    expect(within(people).getAllByRole('listitem')[0]).toHaveTextContent(/Ada Lovelace.*Can manage/)
    // The role menu of a row says what each role means, and ends with "Remove access" (design-system 4.8).
    await choose(user, /Access of Charles Babbage$/, /^Can view/, d)
    await waitFor(() => expect(db.grants.find((g) => g.node_id === ids.notes)?.role).toBe('view'))
    await choose(user, /Access of Charles Babbage$/, 'Remove access', d)
    expect(await within(d).findByText('Only you can see this.')).toBeInTheDocument()
  })

  it('creates a share link and shows its URL once', async () => {
    const { user, d } = await openShare(`${personal}/files`, 'notes.md')
    expect(await within(d).findByText('Anyone with the link: off')).toBeInTheDocument()
    // The policy of the personal space has no edit links.
    const form = within(d).getByRole('form', { name: 'Create a link' })
    const role = within(form).getByRole('combobox', { name: 'Access' })
    expect(within(role).queryByRole('option', { name: 'Can edit' })).not.toBeInTheDocument()
    // The default end is visible: 7 days.
    expect(within(form).getByRole('spinbutton', { name: 'Works for (days)' })).toHaveValue(7)
    await user.click(within(d).getByRole('button', { name: 'Create link' }))
    const url = await within(d).findByRole('textbox', { name: 'New link' })
    expect((url as HTMLInputElement).value).toMatch(/\/s#[0-9A-Za-z_-]+$/)
    expect(await within(d).findByText('Anyone with the link: can view')).toBeInTheDocument()
  })

  it('revokes a share link after a confirmation', async () => {
    const { user } = await openShare(`${personal}/files/${ids.documents}`, 'report.txt')
    await user.click(await screen.findByRole('button', { name: 'Turn off the can view link' }))
    const confirm = await dialog('Turn off this link?')
    await user.click(within(confirm).getByRole('button', { name: 'Turn off link' }))
    const d = await dialog('Share report.txt')
    expect(await within(d).findByText('Anyone with the link: off')).toBeInTheDocument()
  })

  it('does not list revoked links', async () => {
    db.shareLinks[0].revoked_at = '2026-11-02T00:00:00Z'
    const { d } = await openShare(`${personal}/files/${ids.documents}`, 'report.txt')
    expect(await within(d).findByText('Anyone with the link: off')).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Turn off the can view link' })).not.toBeInTheDocument()
  })

  it('offers only roles up to the caller\'s own role', async () => {
    const notes = db.nodes.find((n) => n.id === ids.notes)!
    notes.my_role = 'edit'
    const { user, d } = await openShare(`${personal}/files`, 'notes.md')
    const add = within(within(d).getByRole('form', { name: 'Add people' })).getByRole('combobox', { name: 'Access' })
    expect(within(add).getAllByRole('option').map((o) => o.textContent)).toEqual(['Can view', 'Can comment', 'Can edit'])
    await user.click(await within(d).findByRole('button', { name: /Access of Charles Babbage$/ }))
    const menu = screen.getByRole('menu')
    expect(within(menu).getAllByRole('menuitemradio').map((o) => o.firstChild?.nextSibling?.firstChild?.textContent)).toEqual([
      'Can view',
      'Can comment',
      'Can edit',
    ])
  })

  it('shows a grant above the caller\'s role without controls', async () => {
    const notes = db.nodes.find((n) => n.id === ids.notes)!
    notes.my_role = 'comment'
    const { d } = await openShare(`${personal}/files`, 'notes.md')
    expect(await within(d).findByText('Charles Babbage')).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: /Access of Charles Babbage$/ })).not.toBeInTheDocument()
    const link = within(within(d).getByRole('form', { name: 'Create a link' })).getByRole('combobox', { name: 'Access' })
    expect(within(link).getAllByRole('option').map((o) => o.textContent)).toEqual(['Can view', 'Can comment'])
  })

  it('sets "editors can share" back to inherit', async () => {
    const seen = recordRequests()
    db.nodes.find((n) => n.id === ids.documents)!.editors_can_share = false
    const { user, d } = await openShare(`${personal}/files`, 'Documents')
    const setting = within(d).getByRole('combobox', { name: /People who can edit can also share/ })
    expect(setting).toHaveValue('false')
    // The inherit choice shows the value above this folder (the top: yes), not the folder's own "no".
    expect(await within(setting).findByRole('option', { name: 'Standard (now: yes)' })).toBeInTheDocument()
    await user.selectOptions(setting, 'inherit')
    await waitFor(() => expect(seen.find((r) => r.method === 'PATCH' && r.path === `/v1/nodes/${ids.documents}/sharing`)?.body).toEqual({ editors_can_share: null }))
    // The save is confirmed next to the rule.
    expect(await within(within(d).getByRole('region', { name: 'Sharing rule' })).findByText('Saved.')).toBeInTheDocument()
  })

  it('shows inherited access without controls', async () => {
    const { d } = await openShare(`${personal}/files/${ids.documents}`, 'report.txt')
    expect(await within(d).findByText('grace@example.com')).toBeInTheDocument()
    // The row names the folder the access comes from, with a link to it.
    expect(await within(d).findByRole('link', { name: 'Documents' })).toBeInTheDocument()
    expect(within(d).getByText(/from folder/)).toBeInTheDocument()
    expect(within(d).queryByRole('combobox', { name: 'Access of grace@example.com' })).not.toBeInTheDocument()
  })
})
