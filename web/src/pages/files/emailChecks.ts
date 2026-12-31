/**
 * The items for which this page load already asked the server to check email grants. The check runs
 * once per item: a second `404` means the share is not for this account.
 */
export const checked = new Set<string>()

/** Forgets the checks (`clearSession`, tests). */
export function resetEmailShareChecks(): void {
  checked.clear()
}
