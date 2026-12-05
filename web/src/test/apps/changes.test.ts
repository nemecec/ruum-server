// The change summary of the publish dialog compares resolved targets, not only app.yaml (card
// UI-APPS, Kimi re-check): the same spec can reach another node, and a preview binds a masked branch
// where the live version binds the database itself.
import { describe, expect, it } from 'vitest'
import type { Schemas } from '../../api/client'
import type { Deployment } from '../../pages/apps/api'
import { deploymentChanges } from '../../pages/apps/changes'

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
    expect(deploymentChanges(next, dep({ environment: 'live' }))).toEqual([{ sign: 'changed', warn: true, kind: 'runtime', from: 'static', to: 'node22' }])
  })

  it('says nothing about the runtime before the first publish', () => {
    expect(deploymentChanges(dep({ manifest: { runtime: 'node22' }, bindings: [] }), null)).toEqual([])
  })
})
