// The emails of email grants that this person added in this browser. After the grantee signs in, the
// grant becomes a grant to their user, and `listGrants` gives no name or email for it (contract need
// C-7); the email the owner typed is then the best name the UI has. A per-viewer convenience: it
// carries the ID of the person who typed the addresses, only that person's pages read it, and it is
// kept until the session ends (`clearSession`) or another person signs in.
const GRANT_EMAILS = 'ruum.grantEmails'

type Kept = { user: string; emails: Record<string, string> }

function read(): Partial<Kept> | null {
  try {
    return JSON.parse(localStorage.getItem(GRANT_EMAILS) ?? 'null') as Partial<Kept> | null
  } catch {
    return null
  }
}

/** The addresses that the person `userId` typed, by grant ID. */
export function grantEmails(userId: string): Record<string, string> {
  const kept = read()
  return kept?.user === userId ? (kept.emails ?? {}) : {}
}

export function rememberGrantEmail(userId: string, grantId: string, email: string): void {
  try {
    const kept: Kept = { user: userId, emails: { ...grantEmails(userId), [grantId]: email } }
    localStorage.setItem(GRANT_EMAILS, JSON.stringify(kept))
  } catch {
    // Storage can be off; the row then says "A person outside this space".
  }
}

/** Forgets the addresses unless `userId` typed them, also those kept without a person by an older page. */
export function keepOnlyGrantEmailsOf(userId: string): void {
  if (read()?.user !== userId) forgetGrantEmails()
}

export function forgetGrantEmails(): void {
  try {
    localStorage.removeItem(GRANT_EMAILS)
  } catch {
    // Storage can be off.
  }
}
