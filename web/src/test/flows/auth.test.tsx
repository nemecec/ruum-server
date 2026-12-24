import { screen, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it, vi } from 'vitest'
import { client, unwrap } from '../../api/client'
import { loginLanguage, loginUrl, safeReturnTo } from '../../app/auth'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
import { personal, renderApp } from '../render'
import { recordRequests } from '../requests'

describe('sign-in', () => {
  it('sends a visitor without a session to sign-in and keeps the page as return_to', async () => {
    db.signedIn = false
    const { router } = renderApp(`${personal}/agents`)
    expect(await screen.findByRole('heading', { name: 'Sign in to Ruum' })).toBeInTheDocument()
    expect(router.state.location.pathname).toBe('/signin')
    expect(router.state.location.search).toBe(`?return_to=${encodeURIComponent(`${personal}/agents`)}`)

    // Each provider starts loginStart with the same return_to and its idp hint.
    const google = screen.getByRole('link', { name: 'Continue with Google' })
    expect(google).toHaveAttribute('href', `/v1/auth/login?return_to=${encodeURIComponent(`${personal}/agents`)}&idp=google`)
    expect(screen.getByRole('link', { name: 'Sign in with email' }).getAttribute('href')).toContain('idp=passkey')
    expect(screen.getByRole('link', { name: 'Continue with Microsoft' }).getAttribute('href')).toContain('idp=microsoft')
  })

  it('shows an error that the callback passed back', async () => {
    renderApp('/signin?error=access_denied')
    expect(await screen.findByRole('alert')).toHaveTextContent('Sign-in was cancelled.')
  })

  it('asks the identity provider for the language of the person (ET1-6)', async () => {
    const browser = vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['et-EE', 'en'])
    try {
      db.signedIn = false
      renderApp('/signin?return_to=%2Ffiles')
      const google = await screen.findByRole('link', { name: "Jätka Google'iga" })
      expect(google).toHaveAttribute('href', '/v1/auth/login?return_to=%2Ffiles&idp=google&ui_locales=et')
      // English picked in an Estonian browser is said too; the pseudo-locale of the tests never is.
      expect(loginLanguage('en', 'en-GB')).toBe('en')
      expect(loginLanguage('en-XA', 'en-XA')).toBeUndefined()
      // A language that the UI does not have: the provider may have it, unless the person picked.
      browser.mockReturnValue(['de-DE', 'en'])
      expect(loginLanguage('en', null)).toBeUndefined()
      expect(loginLanguage('en', 'en')).toBe('en')
    } finally {
      browser.mockRestore()
    }
    expect(loginLanguage('en', 'en')).toBeUndefined()
  })

  it('never puts an absolute URL in return_to', () => {
    expect(safeReturnTo('https://evil.example/')).toBe('/')
    expect(safeReturnTo('//evil.example/')).toBe('/')
    expect(safeReturnTo('/\\evil.example')).toBe('/')
    expect(safeReturnTo('/t/x/files')).toBe('/t/x/files')
    expect(loginUrl('//evil.example')).toBe('/v1/auth/login?return_to=%2F')
  })

  it('opens the files of the home tenant after sign-in', async () => {
    const { router } = renderApp('/')
    expect(await screen.findByRole('heading', { name: 'Files' })).toBeInTheDocument()
    expect(router.state.location.pathname).toBe(`${personal}/files`)
    expect(await screen.findByRole('link', { name: 'Documents' })).toBeInTheDocument()
  })

  it('signs out with logout and follows the logout URL', async () => {
    const seen = recordRequests()
    const { user, assign } = renderApp(`${personal}/files`)
    const nav = await screen.findByRole('navigation', { name: 'Main' })
    await user.click(within(nav).getByRole('button', { name: 'Sign out' }))
    await vi.waitFor(() => expect(assign).toHaveBeenCalledWith('/signin?signed_out=1'))
    expect(seen.some((r) => r.method === 'POST' && r.path === '/v1/auth/logout')).toBe(true)
  })

  it('does not send the browser to sign-in when calls answer 401 while it signs out', async () => {
    // The server ends the session first; a call that is still under way answers 401 before the
    // logout answer arrives. The browser must only follow the logout URL (no race of two
    // navigations, no return_to to the page the person left).
    server.use(
      http.post('*/v1/auth/logout', async () => {
        db.signedIn = false
        await unwrap(client.GET('/v1/me')).catch(() => undefined)
        return HttpResponse.json({ logout_url: '/signin?signed_out=1' })
      }),
    )
    const { user, assign, router } = renderApp(`${personal}/files`)
    const paths: string[] = []
    router.subscribe((state) => paths.push(state.location.pathname))
    const nav = await screen.findByRole('navigation', { name: 'Main' })
    await user.click(within(nav).getByRole('button', { name: 'Sign out' }))
    await vi.waitFor(() => expect(assign).toHaveBeenCalledWith('/signin?signed_out=1'))
    expect(paths).not.toContain('/signin')
  })

  it('lands on sign-in when the session had ended before Sign out', async () => {
    const { user, assign, router } = renderApp(`${personal}/files`)
    const nav = await screen.findByRole('navigation', { name: 'Main' })
    db.signedIn = false
    await user.click(within(nav).getByRole('button', { name: 'Sign out' }))
    expect(await screen.findByRole('heading', { name: 'Sign in to Ruum' })).toBeInTheDocument()
    expect(router.state.location.pathname).toBe('/signin')
    expect(assign).not.toHaveBeenCalled()
  })

  it('goes to sign-in when a later call answers 401', async () => {
    const { user, router } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    db.signedIn = false
    await user.click(screen.getByRole('link', { name: 'Documents' }))
    await screen.findByRole('heading', { name: 'Sign in to Ruum' })
    expect(router.state.location.pathname).toBe('/signin')
  })
})
