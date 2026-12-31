import type { paths } from '../api/client'
import { browserLanguages, catalogueFor, SOURCE_LANGUAGE } from '../i18n/config'

type LoginQuery = NonNullable<paths['/v1/auth/login']['get']['parameters']['query']>
export type Idp = NonNullable<LoginQuery['idp']>
type LoginLanguage = NonNullable<LoginQuery['ui_locales']>

/**
 * The language to ask the identity provider for (`ui_locales`): Estonian, and English that the
 * person picked in a browser with another first language. English that the UI only falls back to
 * is not sent: the provider can have the language of a German browser, which the UI has not.
 */
export function loginLanguage(language: string, preference: string | null): LoginLanguage | undefined {
  if (language === 'et') return 'et'
  if (language !== SOURCE_LANGUAGE || !preference || catalogueFor(preference) !== SOURCE_LANGUAGE) return undefined
  const first = browserLanguages()[0]
  return first && catalogueFor(first) === SOURCE_LANGUAGE ? undefined : 'en'
}

/** The contract allows only relative paths in the UI (`^/[^/\\]`) as `return_to`. */
export function safeReturnTo(value: string | null | undefined): string {
  return value && /^\/[^/\\]/.test(value) ? value : '/'
}

/**
 * The URL of `loginStart`. The browser goes there with a full page load; the server redirects to
 * the identity provider, which comes back to `loginCallback`, which sets the session cookie and
 * redirects to `return_to`.
 */
export function loginUrl(returnTo: string, idp?: Idp, language?: LoginLanguage): string {
  const q = new URLSearchParams({ return_to: safeReturnTo(returnTo) })
  if (idp) q.set('idp', idp)
  if (language) q.set('ui_locales', language)
  return `/v1/auth/login?${q}`
}

/** Where the accept page keeps an invitation token of the fragment while the person signs in. */
const INVITATION_TOKEN_KEY = 'ruum.invitationToken'

/** The invitation token of an accept link (`#token=`), from the fragment, which never reaches a server. */
export function fragmentToken(hash: string): string | null {
  return new URLSearchParams(hash.replace(/^#/, '')).get('token')
}

/** Keeps an invitation token while the person signs in. */
export function keepInvitationToken(token: string): void {
  try {
    sessionStorage.setItem(INVITATION_TOKEN_KEY, token)
  } catch {
    // Storage can be off: the person then opens the link of the email again after sign-in.
  }
}

/** The token kept over sign-in, or an empty string. */
export function keptInvitationToken(): string {
  try {
    return sessionStorage.getItem(INVITATION_TOKEN_KEY) ?? ''
  } catch {
    return ''
  }
}

/** Forgets the token kept over sign-in. */
export function forgetInvitationToken(): void {
  try {
    sessionStorage.removeItem(INVITATION_TOKEN_KEY)
  } catch {
    // Storage can be off.
  }
}

/** The page of an invitation link. */
export const INVITATION_PATH = '/invitations/accept'

/**
 * The sign-in page of the UI for the current location. The fragment never goes into `return_to`:
 * an invitation token of the fragment waits in this tab's session storage instead.
 */
export function signInPath(location: { pathname: string; search: string; hash?: string }): string {
  const token = location.hash ? fragmentToken(location.hash) : null
  if (token && location.pathname === INVITATION_PATH) keepInvitationToken(token)
  const here = location.pathname + location.search
  return here.startsWith('/signin') ? '/signin' : `/signin?return_to=${encodeURIComponent(here)}`
}
