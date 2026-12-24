// Small rules of the database pages: who may decide a request, the words of a request, durations,
// the prefill of the give-access link; the countdown helpers come from components/countdown.ts.

import type { Schemas } from '../../api/client'
import { tenantPath } from '../../app/tenant'
import { t, type MessageKey } from '../../i18n'
import type { Agent, Approval, Database, Grant, GrantKind } from './api'

/** True for a node that the database page shows (`kind: typed`, `type: database`). */
export function isDatabaseNode(node: { kind: string; type?: string | null }): boolean {
  return node.kind === 'typed' && node.type === 'database'
}

/** The page of a database node. */
export function databasePath(tenantId: string, nodeId: string, tab?: 'access' | 'backups'): string {
  return tab ? tenantPath(tenantId, 'databases', nodeId, tab) : tenantPath(tenantId, 'databases', nodeId)
}

/** The durations of the give-access prompt, in minutes (copy.md 3.8). */
export const DURATIONS = [15, 60, 240, 480, 1440] as const
export const DEFAULT_MINUTES = 60
/** The server's most for `read_personal` (`CreateDatabaseAccessGrantRequest`). */
export const PERSONAL_MAX_MINUTES = 480
export const REASON_MAX = 500

export function maxMinutes(kind: GrantKind): number {
  return kind === 'read_personal' ? PERSONAL_MAX_MINUTES : 1440
}

/** "15 minutes", "1 hour", "24 hours". */
export function durationText(minutes: number): string {
  return t('database.forDuration', { minutes })
}

// The countdown helpers live in components/countdown.ts (the app pages use them too).
export { timeLeft, useNow } from '../../components/countdown'

/** The prefill of `?give=<kind>&agent=<id>&minutes=<n>`. Values outside the allowed range are dropped. */
export type GivePrefill = {
  kind: GrantKind
  agentId: string | null
  /** The link has an `agent` parameter, valid or not: a bad one is never replaced by another agent. */
  agentGiven: boolean
  minutes: number
  fromLink: boolean
  minutesFromLink: boolean
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

export function readGivePrefill(params: URLSearchParams): GivePrefill {
  const give = params.get('give')
  const kind: GrantKind = give === 'read_personal' ? 'read_personal' : 'write_live'
  const agent = params.get('agent')
  const asked = Number(params.get('minutes'))
  // Any whole number of minutes the server allows: the prompt offers exactly what the agent asked,
  // never a longer time from the fixed list (least privilege, review U-2a).
  const allowed = Number.isInteger(asked) && asked >= 1 && asked <= maxMinutes(kind)
  return {
    kind,
    agentId: agent && UUID.test(agent) ? agent : null,
    agentGiven: agent !== null,
    minutes: allowed ? asked : DEFAULT_MINUTES,
    minutesFromLink: allowed,
    fromLink: give === 'write_live' || give === 'read_personal',
  }
}

/** The durations the prompt offers: the fixed list and, when it is not in it, the time a link asked for. */
export function durationChoices(asked: number | null): number[] {
  const list: number[] = [...DURATIONS]
  if (asked !== null && !list.includes(asked)) list.push(asked)
  return list.sort((x, y) => x - y)
}

/**
 * Characters that change how text reads without being seen (Trojan Source, review U-2a): format
 * and direction controls (U+202A..U+202E, U+2066..U+2069, U+200E/F), zero-width characters and
 * the other default-ignorable characters (fillers, variation selectors), control characters,
 * separators, and spaces other than U+0020.
 * U+27E8, the bracket of the marker below, is in the list so that agent text cannot fake a marker.
 */
const HIDDEN_ALL = /[\p{Default_Ignorable_Code_Point}\p{Cf}\p{Cc}\p{Zl}\p{Zp}\p{Zs}\u27E8]/gu
const HIDDEN_ONE = /[\p{Default_Ignorable_Code_Point}\p{Cf}\p{Cc}\p{Zl}\p{Zp}\p{Zs}\u27E8]/u
const KEEP = new Set([' ', '\n', '\t'])
/** In a name (`strict`), only a single space between other characters stays as it is. */
const KEEP_NAME = new Set([' '])
const MARKER = (c: string) => `\u27E8U+${c.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}\u27E9` // i18n-ignore
/** Spaces a page would collapse or hide in a name: all but the last of a run, a leading or trailing one. */
const LOOSE_SPACE = / (?= )|^ | $/g

/**
 * Agent text as it is shown: each hidden character (see `HIDDEN_ALL`) as a visible marker
 * "⟨U+200B⟩", so that two names that differ only in such a character look different and the
 * shown SQL reads in the order it is stored. A carriage return is marked too: inside a quoted SQL
 * string it is part of the value. For display only: requests send the server's values.
 */
export function revealHidden(text: string, strict = false): string {
  const keep = strict ? KEEP_NAME : KEEP
  const shown = text.replace(HIDDEN_ALL, (c) => (keep.has(c) ? c : MARKER(c)))
  // A name shows in one line of normal text, where tabs, line breaks and runs of spaces collapse:
  // there they are marked too, so `a<TAB>b`, `a  b` and `a b` look different.
  return strict ? shown.replace(LOOSE_SPACE, MARKER) : shown
}

/** True when `revealHidden(text, strict)` would mark something in `text`. */
export function hasHidden(text: string | null | undefined, strict = false): boolean {
  if (!text) return false
  const keep = strict ? KEEP_NAME : KEEP
  return [...text].some((c) => !keep.has(c) && HIDDEN_ONE.test(c)) || (strict && new RegExp(LOOSE_SPACE.source).test(text))
}

/** A name written by an agent or its user, as shown: hidden characters and loose spaces marked. */
export function shownName(name: string): string {
  return revealHidden(name, true)
}

/** The agent's name of a request, from the server's names (never an ID), hidden characters shown. */
export function agentName(a: Approval): string {
  return shownName(a.requested_by.actor.display_name ?? t('actor.anAgent'))
}

/** The person the agent of a request acts for. */
export function agentPerson(a: Approval): string | null {
  const name = a.requested_by.on_behalf_of_display_name
  return name ? shownName(name) : null
}

/** The reasons that need `manage` (`ApprovalReason::changes_schema` of the server); `truncate` is a data write. */
const SCHEMA_REASONS = new Set(['drop', 'schema_change', 'migration'])

/** The first reason of a request, in the order that matters most to a person. */
export function mainReason(a: Approval): string {
  const order = ['drop', 'truncate', 'delete_without_where', 'update_without_where', 'schema_change', 'migration', 'grant']
  if (a.subject === 'grant') return 'grant'
  if (a.subject === 'migration') return 'migration'
  return order.find((r) => a.reasons.includes(r as Approval['reasons'][number])) ?? 'other'
}

/**
 * Table names as a list, written as in SQL, so `a, b` is one table. The server gives `schema.name`
 * and puts a part with a dot or a quote in it in quotes; here every other part gets them too, but
 * for small letters, digits and `_` that do not start with a digit.
 */
export function tableNames(names: string[]): string {
  const part = (p: string) => (p.startsWith('"') || /^(?!\p{N})(?!.*[A-Z])[\p{L}\p{N}_]+$/u.test(p) ? p : `"${p}"`)
  return names.map((n) => shownName((n.match(/"(?:[^"]|"")*"|[^."]+/g) ?? [n]).map(part).join('.'))).join(', ')
}

/** "delete every row of plants in garden" or "delete every row of a table in garden" (copy.md 3.8, U2A-2). */
export function requestWhat(a: Approval, databaseName: string): string {
  const reason = mainReason(a)
  const dbName = shownName(databaseName)
  const tables = a.tables ?? []
  if (a.subject === 'statement' && tables.length > 0) {
    return t('database.request.whatTables', {
      reason,
      tables: tableNames(tables),
      db: dbName,
    })
  }
  return t('database.request.what', {
    reason,
    db: dbName,
    migration: shownName(a.migration_name ?? ''),
    kind: a.grant_request?.kind ?? 'write_live',
    duration: durationText(a.grant_request?.duration_minutes ?? 0),
  })
}

export type Decide = { ok: true } | { ok: false; key: MessageKey; values: Record<string, string> }

/** What the page knows about the agents and the database's folders, for the agent's side of a grant. */
export type AgentContext = {
  agents: Agent[]
  agentsLoaded: boolean
  /** The last load of the agents failed: nothing about them is known (fail closed, also after an earlier success). */
  agentsError: unknown
  /** The database's folders, or `null` while they load or when their load failed. */
  ancestors: string[] | null
  ancestorsError: unknown
  now: number
}

/**
 * Why an agent cannot get a grant of `kind` on the database now, or `null` when it can: paused,
 * its access ended, the database is outside its folder, or (`write_live`) its access is below Can
 * edit, or `checking` while the folders of the database are not known. The server checks the same
 * (`createDatabaseAccessGrant`); the page fails closed.
 */
export function agentBlock(
  agent: Agent,
  kind: GrantKind,
  ancestors: string[] | null,
  now: number,
): 'paused' | 'ended' | 'outside' | 'view' | 'checking' | null {
  if (agent.disabled_at) return 'paused'
  if (agent.scope.expires_at && new Date(agent.scope.expires_at).getTime() <= now) return 'ended'
  // An agent limited to a folder waits until the folders of the database are known (fail closed).
  if (agent.scope.subtree && !ancestors) return 'checking'
  if (agent.scope.subtree && ancestors && !ancestors.includes(agent.scope.subtree)) return 'outside'
  if (kind === 'write_live' && agent.scope.max_role !== 'edit' && agent.scope.max_role !== 'manage') return 'view'
  return null
}

/**
 * Whether the signed-in person may decide this request (the rules of `decideDatabaseApproval`):
 * the agent's user or a person with `manage`, and in both cases the right the change needs
 * (`edit` for data and `truncate`, `manage` for tables and migrations). A grant request only the
 * agent's user, with the right of `createDatabaseAccessGrant`, and only while the agent can get
 * the grant (the server checks the agent again on both Approve and Deny). The server checks it
 * all again; the page only leaves out buttons that would fail.
 */
export function canDecide(a: Approval, db: Database, meId: string, ctx?: AgentContext): Decide {
  const p = db.my_permissions
  const own = a.requested_by.on_behalf_of === meId
  const person = agentPerson(a) ?? t('actor.someone')
  const values = { person, db: db.node.name, agent: agentName(a) }
  if (a.subject === 'grant') {
    const kind = a.grant_request?.kind ?? 'write_live'
    if (!own) return { ok: false, key: 'database.review.cannot.grant', values }
    const right = kind === 'read_personal' ? p?.query_read && p.read_personal : p?.query_write
    if (!right) return { ok: false, key: 'database.review.cannot.right', values: { ...values, role: kind === 'read_personal' ? 'view' : 'edit' } }
    // Until the agents load, a grant request shows no buttons: they could be for a paused agent.
    if (ctx && !ctx.agentsLoaded) return { ok: false, key: 'database.review.checkingAgent', values }
    if (!ctx) return { ok: true }
    if (ctx.agentsError) return { ok: false, key: 'database.review.agentUnknown', values }
    const agent = ctx.agents.find((x) => x.id === a.requested_by.actor.id)
    // The agent's own user lists it; when it is not in the list, nothing can be checked (fail closed).
    if (!agent) return { ok: false, key: 'database.review.agentUnknown', values }
    const block = agentBlock(agent, kind, ctx.ancestors, ctx.now)
    if (block === 'checking')
      return { ok: false, key: ctx.ancestorsError ? 'database.review.agentUnknown' : 'database.review.checkingAgent', values }
    if (block) return { ok: false, key: 'database.review.cannot.agent', values: { ...values, why: block } }
    return { ok: true }
  }
  const schema = a.subject === 'migration' || a.reasons.some((r) => SCHEMA_REASONS.has(r))
  const right = schema ? p?.change_schema : p?.query_write
  if (!own && !p?.change_schema) return { ok: false, key: 'database.review.cannot.user', values }
  if (!right) return { ok: false, key: 'database.review.cannot.right', values: { ...values, role: schema ? 'manage' : 'edit' } }
  return { ok: true }
}

/** Pending requests that this person may decide (the tab count and "Waiting for you"). */
export function decidable(items: Approval[], db: Database, meId: string, ctx?: AgentContext): Approval[] {
  return items.filter((a) => a.status === 'pending' && canDecide(a, db, meId, ctx).ok)
}

/**
 * The name of a column as SQL would write it: plain when it needs no quotes, else in double quotes,
 * with hidden characters and loose spaces shown (`shownName`). For display only.
 */
export function sqlName(name: string): string {
  return /^[a-z_][a-z0-9_]*$/.test(name) ? name : `"${shownName(name).replace(/"/g, '""')}"`
}

/** True while a grant is in force (not ended, not run out). */
export function isActive(g: Grant, now: number): boolean {
  return !g.revoked_at && new Date(g.expires_at).getTime() > now
}

/** The words of a status badge (copy.md 3.8, "Badges"). */
export function statusWord(state: Schemas['DatabaseState']): string {
  return t('database.status', { state })
}

/** "You can read and change data." and the secret sentence, from `my_permissions` (copy.md 3.8). */
export function accessSentence(db: Database): string {
  const p = db.my_permissions
  const name = db.node.name
  const first = p?.change_schema
    ? t('database.access.manage')
    : p?.query_write
      ? t('database.access.edit')
      : t('database.access.view', { name })
  return p?.read_secret ? first : `${first} ${t('database.access.secretHidden', { name })}`
}
