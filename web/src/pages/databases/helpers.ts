// Small rules of the database pages: who may decide a request, the words of a request, durations,
// the prefill of the give-access link, and one hook for countdowns.

import { useEffect, useState } from 'react'
import type { Schemas } from '../../api/client'
import { tenantPath } from '../../app/tenant'
import { t, type MessageKey } from '../../i18n'
import type { Approval, Database, Grant, GrantKind } from './api'

/** True for a node that the database page shows (`kind: typed`, `type: database`). */
export function isDatabaseNode(node: { kind: string; type?: string | null }): boolean {
  return node.kind === 'typed' && node.type === 'database'
}

/** The page of a database node. */
export function databasePath(tenantId: string, nodeId: string, tab?: 'access'): string {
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

/** The time between now and `iso` as "23 h 57 min" (never below 0 min). */
export function timeLeft(iso: string, now: number): string {
  const total = Math.max(0, Math.floor((new Date(iso).getTime() - now) / 60000))
  return t('database.duration', { hours: Math.floor(total / 60), minutes: total % 60 })
}

/** The time now, renewed every `ms`, for countdowns ("58 min left"). */
export function useNow(ms = 30_000): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), ms)
    return () => clearInterval(id)
  }, [ms])
  return now
}

/** The prefill of `?give=<kind>&agent=<id>&minutes=<n>`. Values outside the allowed set are dropped. */
export type GivePrefill = { kind: GrantKind; agentId: string | null; minutes: number; fromLink: boolean }

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

export function readGivePrefill(params: URLSearchParams): GivePrefill {
  const give = params.get('give')
  const kind: GrantKind = give === 'read_personal' ? 'read_personal' : 'write_live'
  const agent = params.get('agent')
  const asked = Number(params.get('minutes'))
  const allowed = (DURATIONS as readonly number[]).includes(asked) && asked <= maxMinutes(kind)
  return {
    kind,
    agentId: agent && UUID.test(agent) ? agent : null,
    minutes: allowed ? asked : DEFAULT_MINUTES,
    fromLink: give === 'write_live' || give === 'read_personal',
  }
}

/** The agent's name of a request, from the server's names (never an ID). */
export function agentName(a: Approval): string {
  return a.requested_by.actor.display_name ?? t('actor.anAgent')
}

/** The person the agent of a request acts for. */
export function agentPerson(a: Approval): string | null {
  return a.requested_by.on_behalf_of_display_name ?? null
}

const SCHEMA_REASONS = new Set(['drop', 'truncate', 'schema_change', 'migration'])

/** The first reason of a request, in the order that matters most to a person. */
export function mainReason(a: Approval): string {
  const order = ['drop', 'truncate', 'delete_without_where', 'update_without_where', 'schema_change', 'migration', 'grant']
  if (a.subject === 'grant') return 'grant'
  if (a.subject === 'migration') return 'migration'
  return order.find((r) => a.reasons.includes(r as Approval['reasons'][number])) ?? 'other'
}

/** "delete every row of a table in garden" (copy.md 3.8, "What, by reason"). */
export function requestWhat(a: Approval, dbName: string): string {
  return t('database.request.what', {
    reason: mainReason(a),
    db: dbName,
    migration: a.migration_name ?? '',
    kind: a.grant_request?.kind ?? 'write_live',
    duration: durationText(a.grant_request?.duration_minutes ?? 0),
  })
}

export type Decide = { ok: true } | { ok: false; key: MessageKey; values: Record<string, string> }

/**
 * Whether the signed-in person may decide this request (the rules of `decideDatabaseApproval`):
 * the agent's user or a person with `manage`, and in both cases the right the change needs
 * (`edit` for data, `manage` for tables and migrations). A grant request only the agent's user,
 * with the right of `createDatabaseAccessGrant`. The server checks it again; the page only leaves
 * out buttons that would fail.
 */
export function canDecide(a: Approval, db: Database, meId: string): Decide {
  const p = db.my_permissions
  const own = a.requested_by.on_behalf_of === meId
  const person = agentPerson(a) ?? t('actor.someone')
  const values = { person, db: db.node.name }
  if (a.subject === 'grant') {
    const right = a.grant_request?.kind === 'read_personal' ? p?.query_read : p?.query_write
    return own && right ? { ok: true } : { ok: false, key: 'database.review.cannot.grant', values }
  }
  const schema = a.reasons.some((r) => SCHEMA_REASONS.has(r))
  const right = schema ? p?.change_schema : p?.query_write
  if (!own && !p?.change_schema) return { ok: false, key: 'database.review.cannot.user', values }
  if (!right) return { ok: false, key: 'database.review.cannot.manage', values }
  return { ok: true }
}

/** Pending requests that this person may decide (the tab count and "Waiting for you"). */
export function decidable(items: Approval[], db: Database, meId: string): Approval[] {
  return items.filter((a) => a.status === 'pending' && canDecide(a, db, meId).ok)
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
