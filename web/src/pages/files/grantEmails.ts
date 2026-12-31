// The emails of email grants that this browser added. After the person signs in, the grant
// becomes a grant to their user, and `listGrants` gives no name or email for it (contract need
// C-7); the email the owner typed is then the best name the UI has. A per-viewer convenience, kept
// until the session ends (`clearSession`).
const GRANT_EMAILS = 'ruum.grantEmails'

export function grantEmails(): Record<string, string> {
  try {
    return JSON.parse(localStorage.getItem(GRANT_EMAILS) ?? '{}') as Record<string, string>
  } catch {
    return {}
  }
}

export function rememberGrantEmail(grantId: string, email: string): void {
  try {
    localStorage.setItem(GRANT_EMAILS, JSON.stringify({ ...grantEmails(), [grantId]: email }))
  } catch {
    // Storage can be off; the row then says "A person outside this space".
  }
}

export function forgetGrantEmails(): void {
  try {
    localStorage.removeItem(GRANT_EMAILS)
  } catch {
    // Storage can be off.
  }
}
