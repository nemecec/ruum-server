// What changes when a deployment goes live (card UI-APPS; docs/ux/apps/components.md 4.31, the
// change summary of the publish dialog). The page compares the app.yaml of the deployment that goes
// live with the one of the live version: access (bindings), app roles and their powers
// (`default`, `grants_roles`), table changes (migrations) and secrets. An app's app.yaml is
// untrusted: a preview can quietly give a harmless-looking role the power to give every app role,
// so the person who publishes sees each such change in words before the button works.

import type { Deployment } from './api'

export type ChangeSign = 'added' | 'removed' | 'changed'

/** One line of the summary. `warn`: removed access, removed roles, new powers (warning style). */
export type Change =
  | { sign: ChangeSign; warn?: boolean; kind: 'access.new' | 'access.changed'; target: string; edit: boolean }
  | { sign: ChangeSign; warn?: boolean; kind: 'access.removed'; target: string }
  | { sign: ChangeSign; warn?: boolean; kind: 'api.new' | 'api.changed'; target: string; api: string; scopes: string[] }
  | { sign: ChangeSign; warn?: boolean; kind: 'api.removed'; target: string; api: string }
  | { sign: ChangeSign; warn?: boolean; kind: 'role.new' | 'role.removed' | 'role.grantsOn' | 'role.grantsOff' | 'role.defaultOn' | 'role.defaultOff'; role: string }
  | { sign: ChangeSign; warn?: boolean; kind: 'tables'; binding: string; names: string[] }
  | { sign: ChangeSign; warn?: boolean; kind: 'secret.new' | 'secret.removed'; name: string }

type Obj = Record<string, unknown>

function isObj(v: unknown): v is Obj {
  return Boolean(v) && typeof v === 'object' && !Array.isArray(v)
}

function entries(v: unknown): [string, Obj][] {
  return isObj(v) ? Object.entries(v).filter((e): e is [string, Obj] => isObj(e[1])) : []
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

function scopesOf(spec: Obj): string[] {
  return Array.isArray(spec.scopes) ? spec.scopes.filter((x): x is string => typeof x === 'string') : []
}

/**
 * The changes from `live` (the live version, or `null` before the first publish) to `next`. `null`
 * when `next` has no parsed app.yaml yet: then nothing can be said, and nothing may be published.
 */
export function deploymentChanges(next: Deployment, live: Deployment | null): Change[] | null {
  if (!next.manifest) return null
  const now = next.manifest as Obj
  const before = (live?.manifest ?? {}) as Obj
  const out: Change[] = []

  // Access: the bindings of app.yaml, by name.
  const oldBindings = new Map(entries(before.bindings))
  const newBindings = new Map(entries(now.bindings))
  for (const [name, spec] of newBindings) {
    const old = oldBindings.get(name)
    if (old && same(old, spec)) continue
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

  // Tables: the migrations that the live version has not run, per database binding.
  const ran = new Set((live?.migrations ?? []).map((m) => `${m.binding}/${m.name}`))
  const byBinding = new Map<string, string[]>()
  for (const m of next.migrations) {
    if (ran.has(`${m.binding}/${m.name}`)) continue
    byBinding.set(m.binding, [...(byBinding.get(m.binding) ?? []), m.name])
  }
  for (const [binding, names] of byBinding) out.push({ sign: 'changed', warn: true, kind: 'tables', binding, names })

  // Secrets, by name (values are never read).
  const oldSecrets = new Set(secretNames(before.secrets))
  const newSecrets = new Set(secretNames(now.secrets))
  for (const name of newSecrets) if (!oldSecrets.has(name)) out.push({ sign: 'added', kind: 'secret.new', name })
  for (const name of oldSecrets) if (!newSecrets.has(name)) out.push({ sign: 'removed', kind: 'secret.removed', name })

  return out
}
