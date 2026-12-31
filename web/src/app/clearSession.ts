import { resetPlatformAccess } from '../api/admin'
import { setTenant } from '../api/client'
import { resetEmailShareChecks } from '../pages/files/emailChecks'
import { forgetGrantEmails } from '../pages/files/grantEmails'
import { clearToasts } from '../ui/toast/clear'
import { forgetInvitationToken } from './auth'
import { forgetSpaceNames } from './sharedSpaces'

/**
 * Clears what a session leaves in the page and in the browser's storage. Every way out of a session
 * calls it: sign-out, a `401`, and "sign in with another account" (`signOut`, `RequireSession`).
 * A new memory outside the React tree that holds something of a person or a space is cleared here.
 *
 * `keepInvitation` is for a page that opens without a session: an invitation token may already wait
 * there for the sign-in.
 *
 * What stays is no content of a space: the last used space (an ID), the closed cards and notes of a
 * person (keyed by the person's ID), the undone agent changes (numbers) and the language.
 */
export function clearSession({ keepInvitation = false } = {}): void {
  resetPlatformAccess()
  forgetSpaceNames()
  resetEmailShareChecks()
  forgetGrantEmails()
  if (!keepInvitation) forgetInvitationToken()
  setTenant(null)
  clearToasts()
}
