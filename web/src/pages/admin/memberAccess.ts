import type { Schemas } from '../../api/client'

export const assignable: Schemas['MemberRole'][] = ['guest', 'member', 'admin', 'owner']
export const contentRoles: Schemas['ContentRole'][] = ['view', 'comment', 'edit', 'manage']
export type MemberAccess = Pick<Schemas['Member'], 'role' | 'content_role'>

/** A removal leaves no role. Only two members need a content-role comparison. */
export function grantsMore(access: MemberAccess, target: MemberAccess | null): boolean {
  if (!target) return true
  if (access.role !== target.role) return assignable.indexOf(access.role) > assignable.indexOf(target.role)
  return access.role === 'member' && contentRoles.indexOf(access.content_role ?? 'manage') > contentRoles.indexOf(target.content_role ?? 'manage')
}

/** Match the server's trimmed, ASCII case-insensitive email comparison. */
export function invitationAddress(email: string): string {
  // i18n-ignore: an address to compare, never shown
  return email.trim().replace(/[A-Z]/g, (c) => c.toLowerCase())
}

type Invitation = Schemas['Invitation']

/** The invitation was made by the person or by one of their agents. */
export function sentBy(i: Invitation, member: Schemas['Member']): boolean {
  return (i.invited_by.on_behalf_of ?? i.invited_by.actor.id) === member.user_id
}

/** A person who leaves, or who may no longer invite, leaves no open invitation behind. */
export function endsSentInvitations(member: MemberAccess, target: MemberAccess | null): boolean {
  const invites = (role: Schemas['MemberRole']) => role === 'admin' || role === 'owner'
  return !target || (invites(member.role) && !invites(target.role))
}

/**
 * The open invitations to the member's address that end with a lower role or a removal, without
 * those that end because the person sent them. The server ends them only for a verified address,
 * and the member record does not say whether it is verified.
 */
export function waitingInvitations(items: Invitation[], member: Schemas['Member'], target: MemberAccess | null): Invitation[] {
  if (!grantsMore(member, target)) return []
  const address = invitationAddress(member.email)
  const endsSent = endsSentInvitations(member, target)
  return items.filter((i) => grantsMore(i, target) && invitationAddress(i.email) === address && !(endsSent && sentBy(i, member)))
}
