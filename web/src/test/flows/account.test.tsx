import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { browser } from '../../app/browser'
import { db } from '../../mocks/db'
import { dialog, personal, renderApp } from '../render'

describe('account page', () => {
  it('shows the profile, sign-in methods and sessions', async () => {
    renderApp('/account')
    expect(await screen.findByRole('heading', { name: 'Account', level: 1 })).toBeInTheDocument()
    expect(screen.getByText('ada@example.com')).toBeInTheDocument()
    const methods = screen.getByRole('region', { name: 'Sign-in methods' })
    expect(await within(methods).findByText('Google')).toBeInTheDocument()
    expect(within(methods).getByText('Passkey')).toBeInTheDocument()
    const sessions = screen.getByRole('region', { name: 'Signed-in devices' })
    expect(await within(sessions).findByText('This device')).toBeInTheDocument()
  })

  it('adds a way to sign in and navigates to the authorize URL', async () => {
    const assign = vi.spyOn(browser, 'assign').mockImplementation(() => {})
    const { user } = renderApp(`${personal}/account`)
    const methods = await screen.findByRole('region', { name: 'Sign-in methods' })
    await user.click(within(methods).getByRole('button', { name: 'Add a way to sign in' }))
    const d = await dialog('Add a way to sign in')
    await user.click(within(d).getByRole('button', { name: 'Add Microsoft' }))
    await waitFor(() => expect(assign).toHaveBeenCalledTimes(1))
    expect(assign.mock.calls[0][0]).toContain('idp_hint=microsoft')
    assign.mockRestore()
  })

  it('asks for a fresh sign-in when the session is older than 10 minutes', async () => {
    db.freshSignIn = false
    const { user } = renderApp(`${personal}/account`)
    const methods = await screen.findByRole('region', { name: 'Sign-in methods' })
    await user.click(within(methods).getByRole('button', { name: 'Add a way to sign in' }))
    const d = await dialog('Add a way to sign in')
    await user.click(within(d).getByRole('button', { name: 'Add Google' }))
    const alert = await within(d).findByRole('alert')
    expect(alert).toHaveTextContent('sign in again before changing your ways to sign in')
    const link = within(alert).getByRole('link', { name: 'Sign in again' })
    expect(link).toHaveAttribute('href', '/v1/auth/login?return_to=%2Faccount')
  })

  it('shows a confirmation banner when returning from linking', async () => {
    const { router } = renderApp(`${personal}/account?linked=added`)
    expect(await screen.findByText('Added the new way to sign in.')).toBeInTheDocument()
    await waitFor(() => expect(router.state.location.search).toBe(''))
  })

  it('shows a notice when the linked method was already on the account', async () => {
    const { router } = renderApp(`${personal}/account?linked=already_linked`)
    expect(await screen.findByText('This way to sign in is already linked to your account.')).toBeInTheDocument()
    await waitFor(() => expect(router.state.location.search).toBe(''))
  })

  it('removes a sign-in method while keeping the last one', async () => {
    const { user } = renderApp(`${personal}/account`)
    const methods = await screen.findByRole('region', { name: 'Sign-in methods' })
    await user.click(await within(methods).findByRole('button', { name: 'Remove sign-in method Passkey' }))
    const d = await dialog('Remove this sign-in method?')
    await user.click(within(d).getByRole('button', { name: 'Remove sign-in method' }))
    expect(await screen.findByText('Removed the sign-in method.')).toBeInTheDocument()
    expect(db.identities).toHaveLength(1)
    expect(await within(methods).findByText('Keep at least one way to sign in. Add another one before removing this one.')).toBeInTheDocument()
    expect(within(methods).queryByRole('button', { name: /Remove sign-in method/ })).not.toBeInTheDocument()
  })

  it('says what a removal means before it happens', async () => {
    const { user } = renderApp(`${personal}/account`)
    const methods = await screen.findByRole('region', { name: 'Sign-in methods' })
    const address = 'This account stops holding the address ada@example.com. New shares and invitations to that address won\'t reach it.'
    await user.click(await within(methods).findByRole('button', { name: 'Remove sign-in method Passkey' }))
    let d = await dialog('Remove this sign-in method?')
    expect(within(d).getByText(/^Other devices that signed in with it are signed out, and so are devices where Ruum doesn't know/)).toBeInTheDocument()
    expect(within(d).getByText("It doesn't come back to this account by itself. Anyone who signs in with it later usually gets a new, empty account.")).toBeInTheDocument()
    expect(within(d).getByText(/^App passwords and agents keep their access/)).toBeInTheDocument()
    expect(within(d).queryByText(address)).not.toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Cancel' }))
    // The only method with the verified address of the account.
    await user.click(within(methods).getByRole('button', { name: 'Remove sign-in method Google' }))
    d = await dialog('Remove this sign-in method?')
    expect(within(d).getByText(address)).toBeInTheDocument()
  })

  it('does not name the address while another method still proves it', async () => {
    db.identities.push({ ...db.identities[0], id: '0190a000-0000-7000-8000-000000000c03', provider: undefined, email: 'ADA@example.com' })
    const { user } = renderApp(`${personal}/account`)
    const methods = await screen.findByRole('region', { name: 'Sign-in methods' })
    // Without a provider name the address is the name of the method.
    expect(await within(methods).findByRole('button', { name: 'Remove sign-in method ADA@example.com' })).toBeInTheDocument()
    await user.click(within(methods).getByRole('button', { name: 'Remove sign-in method Google' }))
    const d = await dialog('Remove this sign-in method?')
    expect(within(d).queryByText(/stops holding the address/)).not.toBeInTheDocument()
  })

  it('tells two methods with one address apart', async () => {
    const twin = { ...db.identities[0], provider: undefined }
    // The same minute: only the seconds differ.
    db.identities = [
      { ...twin, id: '0190a000-0000-7000-8000-000000000c04', linked_at: '2026-11-05T08:00:01Z', current_session: true },
      { ...twin, id: '0190a000-0000-7000-8000-000000000c05', email: 'Ada@example.com', linked_at: '2026-11-05T08:00:09Z', current_session: false },
    ]
    const { user } = renderApp(`${personal}/account`)
    const methods = await screen.findByRole('region', { name: 'Sign-in methods' })
    const buttons = await within(methods).findAllByRole('button', { name: /^Remove sign-in method ada@example.com \(linked /i })
    expect(buttons).toHaveLength(2)
    const names = buttons.map((b) => b.getAttribute('aria-label') ?? '')
    expect(names[0]).toContain(':01')
    expect(names[1]).toContain(':09')
    expect(within(methods).getAllByText('This device signed in with it.')).toHaveLength(1)

    await user.click(buttons[0])
    let d = await dialog('Remove this sign-in method?')
    expect(within(d).getByText('This device signed in with it.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Cancel' }))

    await user.click(buttons[1])
    d = await dialog('Remove this sign-in method?')
    const name = names[1].replace('Remove sign-in method ', '')
    expect(within(d).getByText(`You won't be able to sign in to this account with ${name} anymore.`)).toBeInTheDocument()
    expect(within(d).queryByText('This device signed in with it.')).not.toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Remove sign-in method' }))
    await waitFor(() => expect(db.identities.map((i) => i.id)).toEqual(['0190a000-0000-7000-8000-000000000c04']))
  })

  it('asks for a sign-in with another method when none is known to work', async () => {
    db.otherWayWorks = false
    const { user } = renderApp(`${personal}/account`)
    const methods = await screen.findByRole('region', { name: 'Sign-in methods' })
    await user.click(await within(methods).findByRole('button', { name: 'Remove sign-in method Passkey' }))
    const d = await dialog('Remove this sign-in method?')
    await user.click(within(d).getByRole('button', { name: 'Remove sign-in method' }))
    expect(await within(d).findByText(/^First show that you keep a way in/)).toBeInTheDocument()
    expect(db.identities).toHaveLength(2)
  })

  it('asks for a fresh sign-in when removing with an older session', async () => {
    db.freshSignIn = false
    const { user } = renderApp(`${personal}/account`)
    const methods = await screen.findByRole('region', { name: 'Sign-in methods' })
    await user.click(await within(methods).findByRole('button', { name: 'Remove sign-in method Passkey' }))
    const d = await dialog('Remove this sign-in method?')
    await user.click(within(d).getByRole('button', { name: 'Remove sign-in method' }))
    const alert = await within(d).findByRole('alert')
    expect(alert).toHaveTextContent('sign in again before changing your ways to sign in')
    expect(within(alert).getByRole('link', { name: 'Sign in again' })).toHaveAttribute('href', '/v1/auth/login?return_to=%2Faccount')
  })

  it('ends another session', async () => {
    const { user } = renderApp(`${personal}/account`)
    await user.click(await screen.findByRole('button', { name: 'Sign out device Safari on iPhone' }))
    await user.click(within(await dialog('Sign out this device?')).getByRole('button', { name: 'Sign out device' }))
    expect(await screen.findByText('Signed out the device.')).toBeInTheDocument()
    expect(db.sessions).toHaveLength(1)
  })

  it('creates an app password and shows it once', async () => {
    const { user } = renderApp(`${personal}/account`)
    const section = await screen.findByRole('region', { name: 'App passwords' })
    await user.click(within(section).getByRole('button', { name: 'New app password' }))
    const d = await dialog('New app password')
    await user.type(within(d).getByRole('textbox', { name: 'Name' }), 'Explorer{Enter}')
    const secret = await within(d).findByRole('textbox', { name: 'App password' })
    expect((secret as HTMLInputElement).value).toMatch(/^ruum_app_[A-Za-z0-9_-]{43}$/)
    // The WebDAV host to mount (decision 0002-3), not the platform origin.
    const address = within(d).getByRole('textbox', { name: 'Server address' })
    expect((address as HTMLInputElement).value).toBe('https://dav.ruum.localhost/')
    await user.click(within(d).getByRole('button', { name: 'Done' }))
    expect(await within(section).findByText('Explorer')).toBeInTheDocument()
  })

  it('starts a team space and opens its invitations', async () => {
    const { user, router } = renderApp(`${personal}/account`)
    await user.click(await screen.findByRole('button', { name: 'Start a team space' }))
    const d = await dialog('Start a team space')
    await user.type(within(d).getByRole('textbox', { name: 'Team name' }), 'Lab')
    await user.click(within(d).getByRole('button', { name: 'Create team space' }))
    await waitFor(() => expect(router.state.location.pathname).toMatch(/\/admin\/invitations$/))
    expect(await screen.findByRole('heading', { name: 'Space settings: Lab' })).toBeInTheDocument()
  })
})
