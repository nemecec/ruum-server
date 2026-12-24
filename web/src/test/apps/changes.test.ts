// The change summary of the publish dialog compares resolved targets, not only app.yaml (card
// UI-APPS, Kimi re-check): the same spec can reach another node, and a preview binds a masked branch
// where the live version binds the database itself.
import { describe, expect, it } from 'vitest'
import type { Schemas } from '../../api/client'
import type { AppApproval, Deployment } from '../../pages/apps/api'
import { changeText } from '../../pages/apps/ChangeSummary'
import { approvalPowerChanges, deploymentChanges, egressAndJobChanges } from '../../pages/apps/changes'

const actor = { actor: { type: 'user', id: 'u1' }, on_behalf_of: null } as unknown as Schemas['ActorPair']
const garden = '0190a000-0000-7000-8000-000000000d01'
const other = '0190a000-0000-7000-8000-000000000d02'
const branch = '0190a000-0000-7000-8000-000000000d03'

function binding(p: Partial<Schemas['AppBinding']>): Schemas['AppBinding'] {
  return { name: 'garden', kind: 'node', target_node_id: garden, target_name: 'garden.db', role: 'edit', api: null, scopes: [], granted_by: actor, ...p }
}

function dep(p: Partial<Deployment>): Deployment {
  return {
    id: 'd',
    app_id: 'a',
    environment: 'preview',
    state: 'ready',
    manifest: { runtime: 'static', bindings: { garden: { node: '../garden.db', role: 'edit' } } },
    bindings: [binding({})],
    migrations: [],
    ...p,
  } as unknown as Deployment
}

describe('deploymentChanges (resolved targets)', () => {
  it('says nothing when the spec and the resolved target are the same', () => {
    expect(deploymentChanges(dep({}), dep({ environment: 'live' }))).toEqual([])
  })

  it('shows changed access when the same spec now reaches another node', () => {
    const next = dep({ bindings: [binding({ target_node_id: other, target_name: 'other.db' })] })
    const changes = deploymentChanges(next, dep({ environment: 'live' }))
    expect(changes).toEqual([{ sign: 'changed', warn: true, kind: 'access.changed', target: 'other.db', edit: true }])
  })

  it('shows changed access when the resolved role or scopes differ', () => {
    const next = dep({ bindings: [binding({ role: 'view' })] })
    expect(deploymentChanges(next, dep({ environment: 'live' }))).toHaveLength(1)
  })

  it('compares a preview branch by its database', () => {
    const next = dep({ bindings: [binding({ kind: 'database_branch', target_node_id: branch })] })
    const live = dep({ environment: 'live' })
    expect(deploymentChanges(next, live, new Map([[branch, garden]]))).toEqual([])
    // A branch of another database, or one whose database is unknown, is a change.
    expect(deploymentChanges(next, live, new Map([[branch, other]]))).toHaveLength(1)
    expect(deploymentChanges(next, live, new Map([[branch, null]]))).toHaveLength(1)
    expect(deploymentChanges(next, live)).toHaveLength(1)
  })

  it('shows changed access when only one of the two has a resolved binding', () => {
    expect(deploymentChanges(dep({ bindings: [] }), dep({ environment: 'live' }))).toHaveLength(1)
    expect(deploymentChanges(dep({}), dep({ environment: 'live', bindings: [] }))).toHaveLength(1)
  })

  it('counts a migration as run only on the same database (a branch counts as its database)', () => {
    const run = (database_id: string): Schemas['AppMigrationRun'] => ({ binding: 'garden', database_id, name: '0001_plants.sql', status: 'applied' })
    const live = dep({ environment: 'live', migrations: [run(garden)] })
    const onBranch = dep({ bindings: [binding({ kind: 'database_branch', target_node_id: branch })], migrations: [run(branch)] })
    expect(deploymentChanges(onBranch, live, new Map([[branch, garden]]))).toEqual([])
    const tables = { sign: 'changed', warn: true, kind: 'tables', binding: 'garden', names: ['0001_plants.sql'] }
    expect(deploymentChanges(onBranch, live, new Map([[branch, null]]))).toContainEqual(tables)
    expect(deploymentChanges(dep({ migrations: [run(other)] }), live)).toContainEqual(tables)
  })
})

describe('deploymentChanges (runtime, card APP-2)', () => {
  it('says when a version from another folder runs on another runtime', () => {
    const next = dep({ manifest: { runtime: 'node22', bindings: { garden: { node: '../garden.db', role: 'edit' } } } })
    expect(deploymentChanges(next, dep({ environment: 'live' }))).toEqual([
      { sign: 'changed', warn: true, kind: 'runtime', from: 'static', to: 'node22' },
      // A server without an allow list reaches every address (card PUBLISH-2).
      { sign: 'changed', warn: true, kind: 'egress.any' },
    ])
  })

  it('says nothing about the runtime before the first publish', () => {
    // Only the line about its internet access (card PUBLISH-2).
    expect(deploymentChanges(dep({ manifest: { runtime: 'node22' }, bindings: [] }), null)).toEqual([{ sign: 'added', warn: true, kind: 'egress.any' }])
  })
})

describe('deploymentChanges (internet addresses and scheduled jobs, card PUBLISH-2)', () => {
  const server = (m: object) => dep({ manifest: { runtime: 'node22', ...m }, bindings: [] })
  const allow = (...hosts: string[]) => server({ egress: { allow: hosts } })
  const nightly = { schedule: '0 3 * * *', path: '/tasks/clean' }

  it('shows both at the first publish', () => {
    expect(deploymentChanges(server({ egress: { allow: ['b.example', 'a.example'] }, jobs: { nightly } }), null)).toEqual([
      { sign: 'added', warn: false, kind: 'egress.only', hosts: ['a.example', 'b.example'] },
      { sign: 'added', kind: 'job.new', job: 'nightly', schedule: '0 3 * * *', path: '/tasks/clean', seconds: 60 },
    ])
  })

  it('shows a server that may reach every address, at the first publish and after a site without a server', () => {
    expect(egressAndJobChanges(server({}), null)).toEqual([{ sign: 'added', warn: true, kind: 'egress.any' }])
    const site = dep({ manifest: { runtime: 'static' }, bindings: [] })
    expect(egressAndJobChanges(server({}), site)).toEqual([{ sign: 'changed', warn: true, kind: 'egress.any' }])
  })

  it('shows another list, no address and no limit any more, and says nothing for the same list', () => {
    expect(egressAndJobChanges(allow('a.example', 'b.example'), allow('b.example', 'a.example'))).toEqual([])
    expect(egressAndJobChanges(allow('a.example', 'c.example'), allow('a.example'))).toEqual([
      { sign: 'changed', warn: true, kind: 'egress.only', hosts: ['a.example', 'c.example'] },
    ])
    expect(egressAndJobChanges(allow(), allow('a.example'))).toEqual([{ sign: 'changed', kind: 'egress.none' }])
    expect(egressAndJobChanges(server({}), allow('a.example'))).toEqual([{ sign: 'changed', warn: true, kind: 'egress.any' }])
    expect(egressAndJobChanges(server({ egress: {} }), server({}))).toEqual([])
  })

  it('says nothing about the addresses of a site without a server', () => {
    const site = dep({ manifest: { runtime: 'static', egress: { allow: ['a.example'] } }, bindings: [] })
    expect(egressAndJobChanges(site, null)).toEqual([])
    expect(egressAndJobChanges(site, allow('a.example'))).toEqual([])
  })

  it('shows a job with another schedule or path, and one that goes', () => {
    const live = server({ jobs: { nightly, weekly: nightly } })
    expect(egressAndJobChanges(live, live)).toEqual([])
    expect(egressAndJobChanges(server({ jobs: { nightly: { ...nightly, schedule: '0 4 * * *' } } }), live)).toEqual([
      { sign: 'changed', kind: 'job.changed', job: 'nightly', schedule: '0 4 * * *', path: '/tasks/clean', seconds: 60 },
      { sign: 'removed', kind: 'job.removed', job: 'weekly' },
    ])
    expect(egressAndJobChanges(server({ jobs: { nightly: { ...nightly, path: '/x' }, weekly: nightly } }), live)).toHaveLength(1)
    // The time limit counts too; without one it is 60 seconds.
    const limit = (timeout_seconds: number) => server({ jobs: { nightly: { ...nightly, timeout_seconds }, weekly: nightly } })
    expect(egressAndJobChanges(limit(60), live)).toEqual([])
    expect(egressAndJobChanges(limit(900), live)).toEqual([
      { sign: 'changed', kind: 'job.changed', job: 'nightly', schedule: '0 3 * * *', path: '/tasks/clean', seconds: 900 },
    ])
  })

  it('does not know without a parsed app.yaml', () => {
    expect(egressAndJobChanges(dep({ manifest: null }), null)).toBeNull()
  })
})

describe('approvalPowerChanges (WEB-1): an agent\'s request says what a person\'s own publish says', () => {
  type Roles = Record<string, { default?: boolean; grants_roles?: boolean }>
  /** `changes` of the server for these two manifests (ruum-core `roles_changed`). */
  function requested(next: { runtime: string; roles: Roles }, live: { runtime: string; roles: Roles }): AppApproval['changes'] {
    const flags = (r: Roles, name: string) => ({ default: r[name]?.default === true, grants_roles: r[name]?.grants_roles === true })
    return {
      roles_changed: Object.keys(next.roles)
        .map((role) => ({ role, was: flags(live.roles, role), now: flags(next.roles, role) }))
        .filter(({ was, now }) => was.default !== now.default || was.grants_roles !== now.grants_roles)
        .map(({ role, was, now }) => ({
          role,
          default: { from: was.default, to: now.default },
          grants_roles: { from: was.grants_roles, to: now.grants_roles },
        })),
      runtime: next.runtime === live.runtime ? null : { from: live.runtime, to: next.runtime },
      source: null,
      egress: null,
      jobs_changed: [],
      apis_changed: [],
      secrets_added: [],
      secrets_removed: [],
    } as unknown as AppApproval['changes']
  }
  const live = { runtime: 'static', roles: { member: { default: true }, admin: { grants_roles: true } } as Roles }

  it.each([
    ['the default role moves', { runtime: 'static', roles: { member: {}, admin: { grants_roles: true, default: true } } }],
    ['the power to give roles moves', { runtime: 'static', roles: { member: { default: true, grants_roles: true }, admin: {} } }],
    ['a new role comes with a power', { runtime: 'static', roles: { ...live.roles, boss: { grants_roles: true } } }],
    ['the runtime changes', { runtime: 'node22', roles: live.roles }],
    ['nothing changes', live],
  ] as [string, typeof live][])('%s', (_, next) => {
    const person = deploymentChanges(dep({ manifest: next, bindings: [] }), dep({ environment: 'live', manifest: live, bindings: [] }))!
    const powers = person.filter((c) => c.kind === 'runtime' || /^role\.(grants|default)/.test(c.kind))
    expect(approvalPowerChanges(requested(next, live))).toEqual(powers)
  })

  it('says the same about addresses and jobs', () => {
    const job = (path: string, timeout_seconds?: number) => ({ schedule: '0 3 * * *', path, ...(timeout_seconds ? { timeout_seconds } : {}) })
    const before = { runtime: 'node22', egress: { allow: ['a.example'] }, jobs: { gone: job('/g'), slow: job('/s') } }
    const after = { runtime: 'node22', egress: { allow: ['b.example', 'a.example'] }, jobs: { fresh: job('/f'), slow: job('/s', 900) } }
    const terms = (path: string, timeout_seconds: number) => ({ schedule: '0 3 * * *', path, timeout_seconds })
    // As ruum-core `egress_changed` and `jobs_changed` answer for these two (`jobs_are_compared`).
    const c = {
      roles_changed: [],
      runtime: null,
      source: null,
      egress: { from: { any: false, hosts: ['a.example'] }, to: { any: false, hosts: ['a.example', 'b.example'] } },
      jobs_changed: [
        { job: 'fresh', from: null, to: terms('/f', 60) },
        { job: 'gone', from: terms('/g', 60), to: null },
        { job: 'slow', from: terms('/s', 60), to: terms('/s', 900) },
      ],
      apis_changed: [],
      secrets_added: [],
      secrets_removed: [],
    } as unknown as AppApproval['changes']
    const person = deploymentChanges(dep({ manifest: after, bindings: [] }), dep({ environment: 'live', manifest: before, bindings: [] }))!
    const lines = approvalPowerChanges(c)!
    expect(lines).toHaveLength(4)
    expect(lines).toEqual(expect.arrayContaining(person))
    expect(person).toHaveLength(4)
    const reach = (egress: unknown) => approvalPowerChanges({ ...c, jobs_changed: [], egress } as unknown as AppApproval['changes'])
    expect(reach({ from: null, to: { any: true, hosts: [] } })).toEqual([{ sign: 'changed', warn: true, kind: 'egress.any' }])
    expect(reach({ from: { any: true, hosts: [] }, to: { any: false, hosts: [] } })).toEqual([{ sign: 'changed', kind: 'egress.none' }])
  })

  it('says the same about offered APIs and secrets (card APPROVER)', () => {
    const before = {
      runtime: 'static',
      apis: {
        orders: { visibility: 'external', protocol: 'http', spec: 'o.yaml', scopes: ['orders.read'], audience: ['users'] },
        gone: { visibility: 'internal', protocol: 'http', spec: 'g.yaml', scopes: ['g.read'] },
      },
      secrets: ['OLD_KEY', 'KEPT_KEY'],
    }
    const after = {
      runtime: 'static',
      apis: {
        orders: { visibility: 'external', protocol: 'http', spec: 'o.yaml', scopes: ['orders.write', 'orders.read'], preview_scopes: ['orders.read'], audience: ['partners', 'users'], granted_by: 'approver' },
        fresh: { visibility: 'internal', protocol: 'events', spec: 'f.yaml', scopes: ['f.read'] },
      },
      secrets: { KEPT_KEY: {}, NEW_KEY: { generate: 'random-32-bytes' } },
    }
    const c = {
      roles_changed: [],
      runtime: null,
      source: null,
      egress: null,
      jobs_changed: [],
      apis_changed: [
        { api: 'fresh', from: null, to: { visibility: 'internal', protocol: 'events', audience: [], scopes: ['f.read'], preview_scopes: [], granted_by: null } },
        { api: 'gone', from: { visibility: 'internal', protocol: 'http', audience: [], scopes: ['g.read'], preview_scopes: [], granted_by: null }, to: null },
        {
          api: 'orders',
          from: { visibility: 'external', protocol: 'http', audience: ['users'], scopes: ['orders.read'], preview_scopes: [], granted_by: null },
          to: { visibility: 'external', protocol: 'http', audience: ['partners', 'users'], scopes: ['orders.read', 'orders.write'], preview_scopes: ['orders.read'], granted_by: 'approver' },
        },
      ],
      secrets_added: ['NEW_KEY'],
      secrets_removed: ['OLD_KEY'],
    } as unknown as AppApproval['changes']
    const person = deploymentChanges(dep({ manifest: after, bindings: [] }), dep({ environment: 'live', manifest: before, bindings: [] }))!
    const lines = approvalPowerChanges(c)!
    expect(lines).toEqual(person)
    expect(lines).toContainEqual({
      sign: 'changed',
      warn: true,
      kind: 'offeredApi.changed',
      api: 'orders',
      terms: c.apis_changed![2].to,
    })
    expect(lines.map(changeText)).toContain(
      'Changed external API orders for partners, users (scopes: orders.read, orders.write); role approver can grant it; previews of other apps can use: orders.read',
    )
    expect(lines.map(changeText)).toContain('Offers internal API fresh (scopes: f.read); events, not requests')
    expect(lines).toContainEqual({ sign: 'added', kind: 'secret.new', name: 'NEW_KEY' })
    expect(lines).toContainEqual({ sign: 'removed', kind: 'secret.removed', name: 'OLD_KEY' })
  })

  it.each([
    ['visibility', 'internal'],
    ['protocol', 'events'],
    ['audience', ['users', 'public']],
    ['scopes', ['orders.read', 'orders.write']],
    ['preview_scopes', ['orders.read']],
    ['granted_by', 'approver'],
  ])('a person sees that %s of an offered API changes', (term, value) => {
    const orders = { visibility: 'external', protocol: 'http', spec: 'o.yaml', scopes: ['orders.read'], audience: ['users'] }
    const of = (spec: object) => dep({ manifest: { runtime: 'static', apis: { orders: spec } }, bindings: [] })
    const live = { ...of(orders), environment: 'live' as const }
    expect(deploymentChanges(of({ ...orders }), live)).toEqual([])
    expect(deploymentChanges(of({ ...orders, [term]: value }), live)).toMatchObject([{ kind: 'offeredApi.changed', api: 'orders', warn: true }])
  })

  it('says that it does not know when the request has no such fields', () => {
    expect(approvalPowerChanges({ roles_added: [], roles_removed: [] } as unknown as AppApproval['changes'])).toBeNull()
  })
})
