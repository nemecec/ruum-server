import type { Schemas } from '../../api/client'
import { formatDay, memberRoleLabels } from '../../components/format'
import { t, type MessageKey } from '../../i18n'
import { shownName } from '../../ui'

/** Readable names of the activity log's actions (ia.md: "Activity log"; never the dotted name). */
const actions: Record<string, MessageKey> = {
  'app.api_call': 'audit.action.appCall',
  'app.address_reused': 'audit.action.app_address_reused',
  'app.address_moved': 'audit.action.app_address_moved',
  'auth.login': 'audit.action.auth_login',
  'auth.login_failed': 'audit.action.auth_login_failed',
  'auth.logout': 'audit.action.auth_logout',
  'auth.identity_linked': 'audit.action.auth_identity_linked',
  'auth.identity_removed': 'audit.action.auth_identity_removed',
  'auth.identity_email_changed': 'audit.action.auth_identity_email_changed',
  'auth.app_password_created': 'audit.action.auth_app_password_created',
  'auth.app_password_revoked': 'audit.action.auth_app_password_revoked',
  'auth.app_password_used': 'audit.action.auth_app_password_used',
  'app_password.created': 'audit.action.app_password_created',
  'app_password.revoked': 'audit.action.app_password_revoked',
  'agent.registered': 'audit.action.agent_registered',
  'agent.updated': 'audit.action.agent_updated',
  'agent.disabled': 'audit.action.agent_disabled',
  'agent.enabled': 'audit.action.agent_enabled',
  'agent.key_created': 'audit.action.agent_key_created',
  'agent.key_revoked': 'audit.action.agent_key_revoked',
  'agent.key_used': 'audit.action.agent_key_used',
  'agent.key_refused': 'audit.action.agent_key_refused',
  'agent.oauth_approved': 'audit.action.agent_oauth_approved',
  'agent.oauth_denied': 'audit.action.agent_oauth_denied',
  'agent.oauth_reuse_detected': 'audit.action.agent_oauth_reuse_detected',
  'agent.token_issued': 'audit.action.agent_token_issued',
  'agent.undo': 'audit.action.agent_undo',
  'email_grants.bound': 'audit.action.email_grants_bound',
  'grant.added': 'audit.action.grant_added',
  'grant.updated': 'audit.action.grant_updated',
  'grant.removed': 'audit.action.grant_removed',
  'invitation.created': 'audit.action.invitation_created',
  'invitation.accepted': 'audit.action.invitation_accepted',
  'invitation.revoked': 'audit.action.invitation_revoked',
  'member.added': 'audit.action.member_added',
  'member.updated': 'audit.action.member_updated',
  'member.role_changed': 'audit.action.member_role_changed',
  'member.removed': 'audit.action.member_removed',
  'node.created': 'audit.action.node_created',
  'node.copied': 'audit.action.node_copied',
  'node.moved': 'audit.action.node_moved',
  'node.renamed': 'audit.action.node_renamed',
  'node.trashed': 'audit.action.node_trashed',
  'node.restored': 'audit.action.node_restored',
  'node.purged': 'audit.action.node_purged',
  'node.exploded': 'audit.action.node_exploded',
  'node.sharing_updated': 'audit.action.node_sharing_updated',
  'platform.plan_changed': 'audit.action.platform_plan_changed',
  'share_link.created': 'audit.action.share_link_created',
  'share_link.revoked': 'audit.action.share_link_revoked',
  'tag.attached': 'audit.action.tag_attached',
  'tag.detached': 'audit.action.tag_detached',
  'tenant.created': 'audit.action.tenant_created',
  'tenant.updated': 'audit.action.tenant_updated',
  'version.created': 'audit.action.version_created',
  'version.labeled': 'audit.action.version_labeled',
  'version.restored': 'audit.action.version_restored',
}

const str = (v: unknown) => (typeof v === 'string' && v ? v : null)

/** The strings of a list in an entry's data ("planner, orchard"), or `null` when it has none. */
const strList = (v: unknown) => {
  const items = Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string' && x !== '') : []
  return items.length ? items.map(shownName).join(', ') : null
}

/**
 * The object of the old app address entries (card ADDR-1): the address given again
 * (`data.slug`), or the moved pages added and removed (`data.added`, `data.removed`).
 */
function addressObject(a: Schemas['AuditEntry'], d: Record<string, unknown>): string | null {
  if (a.action === 'app.address_reused') {
    const slug = str(d.slug)
    return slug ? shownName(slug) : null
  }
  if (a.action !== 'app.address_moved') return null
  const added = strList(d.added)
  const removed = strList(d.removed)
  const parts = [
    ...(added ? [t('audit.app.movedAdded', { slugs: added })] : []),
    ...(removed ? [t('audit.app.movedRemoved', { slugs: removed })] : []),
  ]
  return parts.length ? parts.join('; ') : null
}

/** The actions whose words take the object right after them ("moved Plan.pdf"); the others take a colon. */
const joined = new Set([
  'invitation.created',
  'node.created',
  'node.copied',
  'node.moved',
  'node.renamed',
  'node.exploded',
  'node.sharing_updated',
  'share_link.created',
  'share_link.revoked',
  'tag.attached',
  'tag.detached',
  'version.created',
  'version.labeled',
  'version.restored',
])

/** "Personal", or "Personal; older versions stay until 18 Jan 2027" when the change keeps older versions until a day. */
function planText(after: string, keptUntil: string | null): string {
  const plan = t('limits.plan.name', { plan: shownName(after) })
  if (!keptUntil || Number.isNaN(Date.parse(keptUntil))) return plan
  return t('audit.plan.versionsKept', { plan, date: formatDay(keptUntil) })
}

/** "moved Plan.pdf", "invited ann@example.com": the action and its object in plain words. */
export function auditText(a: Schemas['AuditEntry']): string {
  const key = actions[a.action]
  const verb = key ? t(key) : shownName(a.action.replace(/[._]/g, ' '))
  const d = a.data ?? {}
  // A Ruum admin's plan change (card PLAN-ADMIN): the new plan by its name, and the day until
  // which older versions stay when the plan keeps fewer (card PLAN-2, T-316: the notice before
  // versions are deleted).
  const plan = a.action === 'platform.plan_changed' && str(d.after) ? planText(str(d.after)!, str(d.versions_kept_until)) : null
  const rawObject =
    str(d.name) ?? str(d.new_name) ?? str(d.node_name) ?? str(d.email) ?? str(d.agent_name) ?? str(d.tag_name) ?? str(d.label) ?? null
  const object = plan ?? addressObject(a, d as Record<string, unknown>) ?? (rawObject ? shownName(rawObject) : null)
  const joins = joined.has(a.action)
  if (object) return t(joins ? 'audit.text.joined' : 'audit.text.colon', { verb, object })
  if (a.target_type === 'node') return t(joins ? 'audit.text.joined' : 'audit.text.colon', { verb, object: t('audit.anItem') })
  return verb
}

/** What the activity log knows about the items and people an entry names. */
export type AuditContext = {
  /** The name of a user, or `undefined` when unknown. */
  person: (id: string) => string | undefined
  /** The name of the space (for a grant to everyone in it). */
  spaceName: string
  /** The name of one of the caller's own app passwords, or `undefined`. */
  appPassword?: (id: string) => string | undefined
}

/** A detailed entry: a message of the catalogue, whose `{item}` the row fills with a link to the item. */
export type AuditDetail = { key: MessageKey; values: Record<string, string | number>; item: string | null }

const roleWords: Record<string, MessageKey> = {
  view: 'audit.role.view',
  comment: 'audit.role.comment',
  edit: 'audit.role.edit',
  manage: 'audit.role.manage',
}
const ruleWords = (v: unknown) => t(v === true ? 'audit.rule.yes' : v === false ? 'audit.rule.no' : 'audit.rule.inherit')

function granteeText(g: unknown, ctx: AuditContext): string | null {
  if (!g || typeof g !== 'object') return null
  const x = g as Record<string, unknown>
  switch (x.type) {
    case 'user': {
      const raw = (typeof x.id === 'string' ? ctx.person(x.id) : undefined) ?? str(x.display_name) ?? str(x.email)
      return raw ? shownName(raw) : t('audit.aPerson')
    }
    case 'email': {
      const raw = str(x.email)
      return raw ? shownName(raw) : null
    }
    case 'tenant_members':
      return t('audit.everyone', { space: shownName(ctx.spaceName) })
    default:
      return null
  }
}

/**
 * What kind of grantee `granteeText` named, so a translation can pick the word that carries the
 * case before the name (et "kasutajale {who}", "aadressile {who}", "kellelegi", "kõigile selle
 * ruumi liikmetele"): `user` (a named person), `email`, `someone` (a person whose name is
 * unknown) or `everyone` (everyone in the space).
 */
function granteeKind(g: unknown, ctx: AuditContext): string {
  const x = (g ?? {}) as Record<string, unknown>
  if (x.type === 'email') return 'email'
  if (x.type === 'tenant_members') return 'everyone'
  const named = (typeof x.id === 'string' ? ctx.person(x.id) : undefined) ?? str(x.display_name) ?? str(x.email)
  return named ? 'user' : 'someone'
}

/**
 * The detailed form of the entries an admin needs to answer "who gave whom access to what":
 * access, role and sharing rule changes name the item, the person and the old and new values.
 * `null` for other entries (they use `auditText`). The item is a separate value so the row can
 * link to it.
 */
export function auditDetail(a: Schemas['AuditEntry'], ctx: AuditContext): AuditDetail | null {
  const d = (a.data ?? {}) as Record<string, unknown>
  const item = a.target_id ?? ''
  const role = (v: unknown) => (typeof v === 'string' ? (roleWords[v] ? t(roleWords[v]) : shownName(v)) : t('audit.role.some'))
  // The role code (view, comment, edit, manage; `other` when unknown) beside the label, so a
  // translation can inflect the role itself (et "muutmise õiguse"); English uses the label.
  const code = (v: unknown) => (typeof v === 'string' && roleWords[v] ? v : 'other')
  // `whoKind` beside the name, so a translation can put the right case word before it.
  const whoValues = (g: unknown, who: string) => ({ who, whoKind: granteeKind(g, ctx) })
  const memberRole = (v: unknown) =>
    typeof v === 'string' ? ((memberRoleLabels as Record<string, string>)[v] ?? shownName(v)) : null
  switch (a.action) {
    case 'auth.login':
      // The first use of a session in a team space (decision 0003-4), or a sign-in at home.
      return d.via === 'session_first_use'
        ? { key: 'audit.auth.firstUse', values: { space: shownName(ctx.spaceName) }, item: null }
        : { key: 'audit.auth.login', values: {}, item: null }
    case 'auth.logout':
      return { key: 'audit.auth.logout', values: {}, item: null }
    case 'agent.token_issued':
      return { key: 'audit.agent.token', values: {}, item: null }
    case 'agent.key_used':
      return { key: 'audit.agent.keyUsed', values: {}, item: null }
    case 'agent.key_refused':
      return { key: 'audit.agent.keyRefused', values: { reason: str(d.reason) ?? 'other' }, item: null }
    case 'auth.app_password_used': {
      const name = (a.target_id && ctx.appPassword?.(a.target_id)) || null
      return name
        ? { key: 'audit.appPassword.used', values: { name: shownName(name) }, item: null }
        : { key: 'audit.appPassword.used.unknown', values: {}, item: null }
    }
    case 'member.added': {
      if (d.via !== 'email_grant') return null
      const by = Array.isArray(d.granted_by) ? d.granted_by : []
      const first = by[0] as Record<string, unknown> | undefined
      const rawWho = (first && typeof first.id === 'string' ? ctx.person(first.id) : undefined) ?? str(first?.display_name)
      const who = rawWho ? shownName(rawWho) : t('audit.aPerson')
      return { key: 'audit.member.viaEmailGrant', values: { who, more: Math.max(0, by.length - 1) }, item: null }
    }
    case 'grant.added': {
      const who = granteeText(d.grantee, ctx)
      if (!who || a.target_type !== 'node') return null
      const values = { ...whoValues(d.grantee, who), role: role(d.role), roleCode: code(d.role) }
      if (d.may_add_guest === true) return { key: 'audit.grant.added.mayJoin', values, item }
      return { key: 'audit.grant.added', values, item }
    }
    case 'grant.updated': {
      const who = granteeText(d.grantee, ctx)
      if (!who || a.target_type !== 'node') return null
      return { key: 'audit.grant.updated', values: { ...whoValues(d.grantee, who), old: role(d.old_role), new: role(d.new_role) }, item }
    }
    case 'grant.removed': {
      const who = granteeText(d.grantee, ctx)
      if (!who || a.target_type !== 'node') return null
      return { key: 'audit.grant.removed', values: { ...whoValues(d.grantee, who), role: role(d.role), roleCode: code(d.role) }, item }
    }
    case 'node.sharing_updated':
      if (a.target_type !== 'node') return null
      return {
        key: 'audit.sharing',
        values: { old: ruleWords(d.old_editors_can_share), new: ruleWords(d.new_editors_can_share) },
        item,
      }
    case 'member.role_changed': {
      const rawWho = a.target_id ? ctx.person(a.target_id) : undefined
      const who = rawWho ? shownName(rawWho) : t('audit.aMember')
      const from = memberRole(d.old_role)
      const to = memberRole(d.new_role)
      return from && to
        ? { key: 'audit.role.changed', values: { who, old: from, new: to }, item: null }
        : { key: 'audit.role.changed.unknown', values: { who }, item: null }
    }
    case 'member.removed': {
      const who = a.target_id ? ctx.person(a.target_id) : undefined
      return who ? { key: 'audit.member.removed', values: { who: shownName(who) }, item: null } : null
    }
    case 'share_link.created':
    case 'share_link.revoked':
      if (a.target_type !== 'node') return null
      return { key: a.action === 'share_link.created' ? 'audit.link.created' : 'audit.link.revoked', values: {}, item }
    default:
      return null
  }
}

/**
 * A short name of a browser and system from a user agent ("Firefox on macOS"), or `null`. Only for
 * the activity log; an unknown agent is shown as it is, cut to 60 characters.
 */
export function shortUserAgent(ua: string | null | undefined): string | null {
  if (!ua) return null
  const browser = /Edg\//.test(ua)
    ? 'Edge'
    : /Firefox\//.test(ua)
      ? 'Firefox'
      : /Chrome\//.test(ua)
        ? 'Chrome'
        : /Safari\//.test(ua)
          ? 'Safari'
          : null
  const system = /iPhone|iPad/.test(ua)
    ? 'iOS'
    : /Android/.test(ua)
      ? 'Android'
      : /Mac OS X|Macintosh/.test(ua)
        ? 'macOS'
        : /Windows/.test(ua)
          ? 'Windows'
          : /Linux/.test(ua)
            ? 'Linux'
            : null
  if (browser && system) return t('audit.client.browserOn', { browser, system })
  if (browser) return browser
  return shownName(ua.length > 60 ? `${ua.slice(0, 57)}...` : ua)
}

/** The second line of an entry: where it came from ("192.0.2.1 · Firefox on macOS"); nothing without an IP or agent. */
export function auditClient(a: Schemas['AuditEntry']): string | null {
  const ip = a.ip ? shownName(a.ip) : null
  const ua = shortUserAgent(a.user_agent)
  if (ip && ua) return t('audit.client', { ip, agent: ua })
  return ip ?? ua ?? null
}
