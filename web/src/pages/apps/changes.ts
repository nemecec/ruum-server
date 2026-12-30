// Maps the server-computed publish change summary (`AppPublishChanges`, returned by both
// `getAppDeploymentChanges` and `AppApproval.changes`; backlog S-107) into plain display lines.
// The browser never compares app versions itself: the server works out every change once for both
// a person's own publish and an approval of an agent's publish.

import type { Schemas } from '../../api/client'
import type { AppApiTerms, AppPublishChanges } from './api'

/**
 * The version of the review rules that this code shows: every part of `changes` that an approval is
 * bound to. An approval sends it, so the server refuses one from a page that stayed open while Ruum was
 * updated. The same number as `REVIEW_RULES` in the core (`apps/approvals.rs`): raise it only together
 * with the lines that show the new parts, and never read it from an answer.
 */
export const REVIEW_RULES = 5

export type ChangeSign = 'added' | 'removed' | 'changed'

/** One line of the summary. `warn`: removed access, removed roles, new powers (warning style). */
export type Change =
  | { sign: ChangeSign; warn?: boolean; kind: 'access.new' | 'access.changed'; target: string; edit: boolean }
  | { sign: ChangeSign; warn?: boolean; kind: 'access.removed'; target: string }
  | { sign: ChangeSign; warn?: boolean; kind: 'api.new' | 'api.changed'; target: string; api: string; scopes: string[] }
  | { sign: ChangeSign; warn?: boolean; kind: 'api.removed'; target: string; api: string }
  | {
      sign: ChangeSign
      warn?: boolean
      kind: 'offeredApi.new' | 'offeredApi.changed'
      api: string
      terms: AppApiTerms
    }
  | { sign: ChangeSign; warn?: boolean; kind: 'offeredApi.removed'; api: string }
  | { sign: ChangeSign; warn?: boolean; kind: 'role.new' | 'role.removed' | 'role.grantsOn' | 'role.grantsOff' | 'role.defaultOn' | 'role.defaultOff'; role: string }
  | { sign: ChangeSign; warn?: boolean; kind: 'tables'; binding: string; names: string[] }
  | { sign: ChangeSign; warn?: boolean; kind: 'secret.new' | 'secret.removed'; name: string }
  | { sign: ChangeSign; warn?: boolean; kind: 'runtime'; from: string; to: string }
  | { sign: ChangeSign; warn?: boolean; kind: 'egress.only'; hosts: string[] }
  | { sign: ChangeSign; warn?: boolean; kind: 'egress.any' | 'egress.none' }
  | { sign: ChangeSign; warn?: boolean; kind: 'job.new' | 'job.changed'; job: string; schedule: string; path: string; seconds: number }
  | { sign: ChangeSign; warn?: boolean; kind: 'job.removed'; job: string }

type Reach = string[] | 'any'

function reachOf(r: Schemas['AppEgressReach']): Reach {
  return r.any ? 'any' : r.hosts
}

function egressChange(now: Reach, was: Reach | null, sign: ChangeSign): Change {
  if (now === 'any') return { sign, warn: true, kind: 'egress.any' }
  if (now.length) return { sign, warn: Array.isArray(was), kind: 'egress.only', hosts: now }
  return { sign, kind: 'egress.none' }
}

function offeredApiChange(api: string, from: AppApiTerms | null, to: AppApiTerms | null): Change {
  if (!to) return { sign: 'removed', warn: true, kind: 'offeredApi.removed', api }
  return { sign: from ? 'changed' : 'added', warn: true, kind: from ? 'offeredApi.changed' : 'offeredApi.new', api, terms: to }
}

/**
 * Maps the server's `AppPublishChanges` object (from `getAppDeploymentChanges` or `AppApproval.changes`)
 * into display lines. `complete` is `false` when an older approval answer omits any bound change key so
 * the UI warns instead of falsely claiming that nothing changes, while still showing every change key
 * that is present.
 */
export function changesFromServer(c: AppPublishChanges): { lines: Change[]; complete: boolean } {
  const complete = Boolean(
    c.roles_changed &&
      c.runtime !== undefined &&
      c.source !== undefined &&
      c.egress !== undefined &&
      c.jobs_changed &&
      c.apis_changed &&
      c.secrets_added &&
      c.secrets_removed,
  )
  const out: Change[] = []

  if (c.runtime) {
    out.push({ sign: 'changed', warn: true, kind: 'runtime', from: c.runtime.from, to: c.runtime.to })
  }

  const removedSet = new Set(c.bindings_removed)
  const addedNames = new Set(c.bindings_added.map((b) => b.name))
  for (const b of c.bindings_added) {
    const changed = removedSet.has(b.name)
    const target = b.target_name ?? b.name
    if (b.kind === 'api') {
      out.push({
        sign: changed ? 'changed' : 'added',
        warn: true,
        kind: changed ? 'api.changed' : 'api.new',
        target,
        api: b.api ?? '',
        scopes: b.scopes,
      })
    } else {
      out.push({
        sign: changed ? 'changed' : 'added',
        warn: true,
        kind: changed ? 'access.changed' : 'access.new',
        target,
        edit: b.role === 'edit',
      })
    }
  }
  const removedDetails = new Map((c.bindings_removed_details ?? []).map((d) => [d.name, d]))
  for (const name of c.bindings_removed) {
    if (addedNames.has(name)) continue
    const detail = removedDetails.get(name)
    if (detail?.kind === 'api') {
      out.push({ sign: 'removed', warn: true, kind: 'api.removed', target: detail.target_name, api: detail.api ?? '' })
    } else {
      out.push({ sign: 'removed', warn: true, kind: 'access.removed', target: detail?.target_name ?? name })
    }
  }

  for (const role of c.roles_added) {
    out.push({ sign: 'added', kind: 'role.new', role })
  }
  for (const r of c.roles_changed ?? []) {
    if (r.grants_roles.to && !r.grants_roles.from) out.push({ sign: 'changed', warn: true, kind: 'role.grantsOn', role: r.role })
    if (!r.grants_roles.to && r.grants_roles.from) out.push({ sign: 'changed', kind: 'role.grantsOff', role: r.role })
    if (r.default.to && !r.default.from) out.push({ sign: 'changed', warn: true, kind: 'role.defaultOn', role: r.role })
    if (!r.default.to && r.default.from) out.push({ sign: 'changed', kind: 'role.defaultOff', role: r.role })
  }
  for (const role of c.roles_removed) {
    out.push({ sign: 'removed', warn: true, kind: 'role.removed', role })
  }

  const migsByBinding = new Map<string, string[]>()
  for (const m of c.migrations) {
    migsByBinding.set(m.binding, [...(migsByBinding.get(m.binding) ?? []), m.name])
  }
  for (const [binding, names] of migsByBinding) {
    out.push({ sign: 'changed', warn: true, kind: 'tables', binding, names })
  }

  for (const { api, from, to } of c.apis_changed ?? []) {
    out.push(offeredApiChange(api, from, to))
  }
  for (const name of c.secrets_added ?? []) {
    out.push({ sign: 'added', kind: 'secret.new', name })
  }
  for (const name of c.secrets_removed ?? []) {
    out.push({ sign: 'removed', kind: 'secret.removed', name })
  }
  if (c.egress) {
    out.push(egressChange(reachOf(c.egress.to), c.egress.from ? reachOf(c.egress.from) : null, c.egress.from ? 'changed' : 'added'))
  }
  for (const { job, from, to } of c.jobs_changed ?? []) {
    if (to) {
      out.push({
        sign: from ? 'changed' : 'added',
        kind: from ? 'job.changed' : 'job.new',
        job,
        schedule: to.schedule,
        path: to.path,
        seconds: to.timeout_seconds,
      })
    } else {
      out.push({ sign: 'removed', kind: 'job.removed', job })
    }
  }
  return { lines: out, complete }
}

/** Collects every untrusted text in `changes` for {@link hasHidden}. */
export function serverChangeTexts(c: AppPublishChanges | null): string[] {
  if (!c) return []
  const out: string[] = []
  const push = (v: string | null | undefined) => {
    if (typeof v === 'string') out.push(v)
  }
  for (const b of c.bindings_added) {
    push(b.name)
    push(b.target_name)
    push(b.api)
    for (const s of b.scopes) push(s)
  }
  for (const n of c.bindings_removed) push(n)
  for (const d of c.bindings_removed_details ?? []) {
    push(d.name)
    push(d.target_name)
    push(d.api)
    for (const s of d.scopes) push(s)
  }
  for (const r of c.roles_added) push(r)
  for (const r of c.roles_removed) push(r)
  for (const r of c.roles_changed ?? []) push(r.role)
  if (c.runtime) {
    push(c.runtime.from)
    push(c.runtime.to)
  }
  if (c.source_names) {
    push(c.source_names.from)
    push(c.source_names.to)
  }
  if (c.egress) {
    for (const h of c.egress.to.hosts) push(h)
  }
  for (const j of c.jobs_changed ?? []) {
    push(j.job)
    push(j.to?.path)
    push(j.to?.schedule)
  }
  for (const a of c.apis_changed ?? []) {
    push(a.api)
    if (a.to) {
      push(a.to.granted_by)
      for (const s of a.to.scopes) push(s)
      for (const s of a.to.preview_scopes) push(s)
    }
  }
  for (const s of c.secrets_added ?? []) push(s)
  for (const s of c.secrets_removed ?? []) push(s)
  for (const s of c.secrets_missing) push(s)
  for (const m of c.migrations) {
    push(m.binding)
    push(m.name)
  }
  for (const m of c.force_across ?? []) push(m.name)
  for (const col of c.planned_columns) {
    push(col.schema)
    push(col.table)
    push(col.column)
    push(col.type)
  }
  push(c.public_access?.public_role)
  push(c.public_access?.public_role_added)
  return out
}
