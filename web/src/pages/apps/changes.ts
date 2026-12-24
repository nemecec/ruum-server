// What changes when a deployment goes live (card UI-APPS; docs/ux/apps/components.md 4.31, the
// change summary of the publish dialog). The page compares the app.yaml of the deployment that goes
// live with the one of the live version: access (bindings), app roles and their powers
// (`default`, `grants_roles`), table changes (migrations), the APIs that it offers, secrets, the
// internet addresses that the app's server may reach (`egress.allow`) and its scheduled jobs. An app's app.yaml is
// untrusted: a preview can quietly give a harmless-looking role the power to give every app role,
// so the person who publishes sees each such change in words before the button works.

import type { Schemas } from '../../api/client'
import type { AppApiTerms, AppApproval, Deployment } from './api'

/**
 * The version of the review rules that this code shows: every part of `changes` that an approval is
 * bound to. An approval sends it, so the server refuses one from a page that stayed open while Ruum was
 * updated. The same number as `REVIEW_RULES` in the core (`apps/approvals.rs`): raise it only together
 * with the lines that show the new parts, and never read it from an answer.
 */
export const REVIEW_RULES = 3

/**
 * Database branch -> the database it copies (`branch_of`), for the branches that a preview's
 * bindings name; `null` when that could not be read. The live version binds the database itself.
 */
export type BranchParents = ReadonlyMap<string, string | null>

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

type Obj = Record<string, unknown>

function isObj(v: unknown): v is Obj {
  return Boolean(v) && typeof v === 'object' && !Array.isArray(v)
}

function entries(v: unknown): [string, Obj][] {
  return isObj(v) ? Object.entries(v).filter((e): e is [string, Obj] => isObj(e[1])) : []
}

/** Every text of the lines, for {@link hasHidden}: names come from app.yaml and from nodes. */
export function changeTexts(changes: Change[]): string[] {
  const texts = (v: unknown): string[] => (typeof v === 'string' ? [v] : Array.isArray(v) ? v.flatMap(texts) : isObj(v) ? Object.values(v).flatMap(texts) : [])
  return changes.flatMap(texts)
}

/** The secret names of app.yaml: a list of names, or an object with one entry per name. */
function secretNames(v: unknown): string[] {
  if (Array.isArray(v)) return v.filter((x): x is string => typeof x === 'string')
  return isObj(v) ? Object.keys(v) : []
}

/** The same value, key order aside (bindings and roles from two parses of app.yaml). */
function same(a: unknown, b: unknown): boolean {
  const norm = (v: unknown): unknown =>
    Array.isArray(v) ? v.map(norm) : isObj(v) ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, norm(v[k])])) : v
  return JSON.stringify(norm(a)) === JSON.stringify(norm(b))
}

/** The name of a binding's target: the resolved node's name when the caller sees it, else the path in app.yaml. */
function targetName(d: Deployment | null, name: string, spec: Obj): string {
  const resolved = d?.bindings.find((b) => b.name === name)?.target_name
  if (resolved) return resolved
  return typeof spec.node === 'string' ? spec.node : name
}

/**
 * What a binding resolved to, as one comparable value: the kind (a preview's masked branch counts as
 * its database), the target node, the role, the API and the scopes. `undefined` without a resolved
 * binding of that name, `null` when a branch's database is not known.
 */
function resolved(d: Deployment | null, name: string, parents: BranchParents): string | null | undefined {
  const b: Schemas['AppBinding'] | undefined = d?.bindings.find((x) => x.name === name)
  if (!b) return undefined
  let target: string | null = b.target_node_id
  if (b.kind === 'database_branch') target = parents.get(b.target_node_id) ?? null
  if (target === null) return null
  const kind = b.kind === 'database_branch' ? 'node' : b.kind
  return JSON.stringify([kind, target, b.role, b.api, [...b.scopes].sort()])
}

/** Both deployments resolved the binding `name` to the same target, role and scopes (or neither resolved it). */
function sameTarget(next: Deployment, live: Deployment | null, name: string, parents: BranchParents): boolean {
  const a = resolved(next, name, parents)
  const b = resolved(live, name, parents)
  if (a === undefined && b === undefined) return true
  return a !== null && b !== null && a === b
}

function scopesOf(spec: Obj): string[] {
  return Array.isArray(spec.scopes) ? spec.scopes.filter((x): x is string => typeof x === 'string') : []
}

/** Canonical terms of an offered API (`apis.<name>` of app.yaml), matching core `apis_changed`. */
function apiTerms(spec: Obj): AppApiTerms {
  const visibility: 'internal' | 'external' = spec.visibility === 'external' ? 'external' : 'internal'
  const audience =
    visibility === 'external'
      ? Array.isArray(spec.audience)
        ? [...new Set(spec.audience.filter((x): x is AppApiTerms['audience'][number] => typeof x === 'string'))].sort()
        : ['users' as const]
      : []
  const preview = Array.isArray(spec.preview_scopes) ? spec.preview_scopes.filter((x): x is string => typeof x === 'string') : []
  return {
    visibility,
    protocol: spec.protocol === 'events' ? 'events' : 'http',
    audience,
    scopes: [...new Set(scopesOf(spec))].sort(),
    preview_scopes: [...new Set(preview)].sort(),
    granted_by: typeof spec.granted_by === 'string' ? spec.granted_by : null,
  }
}

/** The line for an API that the version offers with the terms `to`, and the live version with `from` (`null`: not there). */
function offeredApiChange(api: string, from: AppApiTerms | null, to: AppApiTerms | null): Change {
  if (!to) return { sign: 'removed', warn: true, kind: 'offeredApi.removed', api }
  return { sign: from ? 'changed' : 'added', warn: true, kind: from ? 'offeredApi.changed' : 'offeredApi.new', api, terms: to }
}

/**
 * The new powers of roles, the other runtime, the internet addresses, the scheduled jobs, the
 * offered APIs and the secrets that an agent's publish request names, as the lines that a person's
 * own publish shows for them ({@link deploymentChanges}): the dialog for the less trusted publisher
 * never says less (WEB-1, APPROVER). They come from the request, because the approval is bound to
 * what it names. `null` when the request does not say (a server from before these fields): then
 * the dialog must not claim that nothing changes.
 */
export function approvalPowerChanges(c: AppApproval['changes']): Change[] | null {
  if (
    !c.roles_changed ||
    c.runtime === undefined ||
    c.source === undefined ||
    c.egress === undefined ||
    !c.jobs_changed ||
    !c.apis_changed ||
    !c.secrets_added ||
    !c.secrets_removed
  )
    return null
  const out: Change[] = []
  if (c.runtime) out.push({ sign: 'changed', warn: true, kind: 'runtime', from: c.runtime.from, to: c.runtime.to })
  for (const r of c.roles_changed) {
    if (r.grants_roles.to && !r.grants_roles.from) out.push({ sign: 'changed', warn: true, kind: 'role.grantsOn', role: r.role })
    if (!r.grants_roles.to && r.grants_roles.from) out.push({ sign: 'changed', kind: 'role.grantsOff', role: r.role })
    if (r.default.to && !r.default.from) out.push({ sign: 'changed', warn: true, kind: 'role.defaultOn', role: r.role })
    if (!r.default.to && r.default.from) out.push({ sign: 'changed', kind: 'role.defaultOff', role: r.role })
  }
  for (const { api, from, to } of c.apis_changed) out.push(offeredApiChange(api, from, to))
  for (const name of c.secrets_added) out.push({ sign: 'added', kind: 'secret.new', name })
  for (const name of c.secrets_removed) out.push({ sign: 'removed', kind: 'secret.removed', name })
  // The request has no word for a first publish; the sign is not shown.
  if (c.egress) out.push(egressChange(reachOf(c.egress.to), c.egress.from ? reachOf(c.egress.from) : null, 'changed'))
  for (const { job, from, to } of c.jobs_changed) {
    if (to) out.push({ sign: from ? 'changed' : 'added', kind: from ? 'job.changed' : 'job.new', job, schedule: to.schedule, path: to.path, seconds: to.timeout_seconds })
    else out.push({ sign: 'removed', kind: 'job.removed', job })
  }
  return out
}

type Reach = string[] | 'any'

function reachOf(r: Schemas['AppEgressReach']): Reach {
  return r.any ? 'any' : r.hosts
}

/** The line for a server that may connect to `now`, and before to `was` (`null`: no server). */
function egressChange(now: Reach, was: Reach | null, sign: ChangeSign): Change {
  if (now === 'any') return { sign, warn: true, kind: 'egress.any' }
  if (now.length) return { sign, warn: Array.isArray(was), kind: 'egress.only', hosts: now }
  return { sign, kind: 'egress.none' }
}

/**
 * Where the server of `m` may connect: the hosts of `egress.allow` (sorted), or `'any'` without that
 * list. `null` for a site without a server, or without a version.
 */
function serverReach(m: Obj | null): Reach | null {
  if (!m || m.runtime === 'static') return null
  const allow = isObj(m.egress) ? m.egress.allow : undefined
  return Array.isArray(allow) ? [...new Set(allow.map(String))].sort() : 'any'
}

/** The time limit of one run of a job, in seconds (`DEFAULT_TIMEOUT` of the core's jobs when app.yaml has none). */
function jobSeconds(spec: Obj): number {
  return typeof spec.timeout_seconds === 'number' ? spec.timeout_seconds : 60
}

/**
 * The internet addresses that the app's server may reach and its scheduled jobs, compared with the
 * live version, for a person's own publish. An agent's request names them itself
 * ({@link approvalPowerChanges}). `null` without a parsed app.yaml.
 */
export function egressAndJobChanges(next: Deployment, live: Deployment | null): Change[] | null {
  if (!next.manifest) return null
  const now = next.manifest as Obj
  const before = (live?.manifest ?? {}) as Obj
  const out: Change[] = []

  const reach = serverReach(now)
  const oldReach = serverReach(live ? before : null)
  if (reach && !same(reach, oldReach)) out.push(egressChange(reach, oldReach, live ? 'changed' : 'added'))

  const oldJobs = new Map(entries(before.jobs))
  const newJobs = new Map(entries(now.jobs))
  for (const [job, spec] of newJobs) {
    const old = oldJobs.get(job)
    if (old && old.schedule === spec.schedule && old.path === spec.path && jobSeconds(old) === jobSeconds(spec)) continue
    out.push({ sign: old ? 'changed' : 'added', kind: old ? 'job.changed' : 'job.new', job, schedule: String(spec.schedule), path: String(spec.path), seconds: jobSeconds(spec) })
  }
  for (const job of oldJobs.keys()) if (!newJobs.has(job)) out.push({ sign: 'removed', kind: 'job.removed', job })
  return out
}

/**
 * The changes from `live` (the live version, or `null` before the first publish) to `next`. `null`
 * when `next` has no parsed app.yaml yet: then nothing can be said, and nothing may be published.
 */
export function deploymentChanges(next: Deployment, live: Deployment | null, parents: BranchParents = new Map()): Change[] | null {
  if (!next.manifest) return null
  const now = next.manifest as Obj
  const before = (live?.manifest ?? {}) as Obj
  const out: Change[] = []

  // The runtime (card APP-2): a version from another folder can be another kind of app (`static`
  // to `node22`). Said first, in warning style; nothing before the first publish.
  if (live && typeof now.runtime === 'string' && typeof before.runtime === 'string' && now.runtime !== before.runtime) {
    out.push({ sign: 'changed', warn: true, kind: 'runtime', from: before.runtime, to: now.runtime })
  }

  // Access: the bindings of app.yaml, by name. The same spec can still reach another node (the path
  // names a new node now, or the app moved): the resolved targets are compared too (Kimi re-check).
  const oldBindings = new Map(entries(before.bindings))
  const newBindings = new Map(entries(now.bindings))
  for (const [name, spec] of newBindings) {
    const old = oldBindings.get(name)
    if (old && same(old, spec) && sameTarget(next, live, name, parents)) continue
    const target = targetName(next, name, spec)
    if (typeof spec.api === 'string') {
      out.push({ sign: old ? 'changed' : 'added', warn: true, kind: old ? 'api.changed' : 'api.new', target, api: spec.api, scopes: scopesOf(spec) })
    } else {
      out.push({ sign: old ? 'changed' : 'added', warn: true, kind: old ? 'access.changed' : 'access.new', target, edit: spec.role === 'edit' })
    }
  }
  for (const [name, spec] of oldBindings) {
    if (newBindings.has(name)) continue
    const target = targetName(live, name, spec)
    if (typeof spec.api === 'string') out.push({ sign: 'removed', warn: true, kind: 'api.removed', target, api: spec.api })
    else out.push({ sign: 'removed', warn: true, kind: 'access.removed', target })
  }

  // App roles and their powers.
  const oldRoles = new Map(entries(before.roles))
  const newRoles = new Map(entries(now.roles))
  for (const [role, spec] of newRoles) {
    const old = oldRoles.get(role)
    if (!old) out.push({ sign: 'added', kind: 'role.new', role })
    const grants = spec.grants_roles === true
    const wasGrants = old?.grants_roles === true
    if (grants && !wasGrants) out.push({ sign: 'changed', warn: true, kind: 'role.grantsOn', role })
    if (!grants && wasGrants) out.push({ sign: 'changed', kind: 'role.grantsOff', role })
    const dflt = spec.default === true
    const wasDefault = old?.default === true
    if (dflt && !wasDefault) out.push({ sign: 'changed', warn: true, kind: 'role.defaultOn', role })
    if (!dflt && wasDefault) out.push({ sign: 'changed', kind: 'role.defaultOff', role })
  }
  for (const role of oldRoles.keys()) {
    if (!newRoles.has(role)) out.push({ sign: 'removed', warn: true, kind: 'role.removed', role })
  }

  // Tables: the migrations that the live version has not run on the same database, per database
  // binding (a preview's branch counts as its database; an unknown one as not run).
  const dbOf = (id: string): string | null => (parents.has(id) ? (parents.get(id) ?? null) : id)
  const ran = new Set((live?.migrations ?? []).map((m) => `${m.binding}/${dbOf(m.database_id)}/${m.name}`))
  const byBinding = new Map<string, string[]>()
  for (const m of next.migrations) {
    const db = dbOf(m.database_id)
    if (db !== null && ran.has(`${m.binding}/${db}/${m.name}`)) continue
    byBinding.set(m.binding, [...(byBinding.get(m.binding) ?? []), m.name])
  }
  for (const [binding, names] of byBinding) out.push({ sign: 'changed', warn: true, kind: 'tables', binding, names })

  // The APIs that the app offers (`apis` of app.yaml), with every term that the platform enforces.
  const oldApis = new Map(entries(before.apis).map(([api, spec]) => [api, apiTerms(spec)] as const))
  const newApis = new Map(entries(now.apis).map(([api, spec]) => [api, apiTerms(spec)] as const))
  for (const api of [...new Set([...oldApis.keys(), ...newApis.keys()])].sort()) {
    const from = oldApis.get(api) ?? null
    const to = newApis.get(api) ?? null
    if (!same(from, to)) out.push(offeredApiChange(api, from, to))
  }

  // Secrets, by name (values are never read).
  const oldSecrets = new Set(secretNames(before.secrets))
  const newSecrets = new Set(secretNames(now.secrets))
  for (const name of [...newSecrets].sort()) if (!oldSecrets.has(name)) out.push({ sign: 'added', kind: 'secret.new', name })
  for (const name of [...oldSecrets].sort()) if (!newSecrets.has(name)) out.push({ sign: 'removed', kind: 'secret.removed', name })

  out.push(...(egressAndJobChanges(next, live) ?? []))
  return out
}
