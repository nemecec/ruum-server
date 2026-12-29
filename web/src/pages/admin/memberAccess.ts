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
  return email.trim().replace(/[A-Z]/g, (c) => c.toLowerCase())
}
