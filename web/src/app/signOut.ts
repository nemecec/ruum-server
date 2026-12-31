import { client, RuumApiError, setSigningOut, unwrap } from '../api/client'
import { browser } from './browser'
import { clearSession } from './clearSession'

/**
 * Ends the session, clears what it leaves (`clearSession`) and goes to the identity provider's
 * end-session page. `onEnded` runs instead when the session had ended already: that is signed out
 * too. Another error is thrown, and the person is still signed in.
 */
export async function signOut(onEnded: () => void): Promise<void> {
  // Calls still under way answer 401 once the session ends: they must not race the browser's way to
  // the end-session page with a navigation to sign-in.
  setSigningOut(true)
  try {
    const res = await unwrap(client.POST('/v1/auth/logout'))
    clearSession()
    browser.assign(res.logout_url)
  } catch (e) {
    setSigningOut(false)
    if (!(e instanceof RuumApiError && e.status === 401)) throw e
    clearSession()
    onEnded()
  }
}
