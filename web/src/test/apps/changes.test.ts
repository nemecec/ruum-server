// The lines of the change summary (card UI-APPS; backlog S-107). The server compares the versions
// (its tests: ruum-core `apps/changes/tests.rs` and `apps/approvals/tests.rs`); the page puts each
// part of `changes` in words, the same for a person's own publish and for an agent's request.
import { describe, expect, it } from 'vitest'
import type { AppPublishChanges } from '../../pages/apps/api'
import { changeText } from '../../pages/apps/ChangeSummary'
import { changesFromServer, serverChangeTexts } from '../../pages/apps/changes'

type Binding = AppPublishChanges['bindings_added'][number]

const garden = '0190a000-0000-7000-8000-000000000d01'

function binding(p: Partial<Binding> = {}): Binding {
  const granted_by = { actor: { kind: 'user', id: 'u1' }, on_behalf_of: null } as unknown as Binding['granted_by']
  return { name: 'garden', kind: 'node', target_node_id: garden, target_name: 'garden.db', role: 'edit', api: null, scopes: [], granted_by, ...p }
}

const none: AppPublishChanges = {
  bindings_added: [],
  bindings_removed: [],
  roles_added: [],
  roles_removed: [],
  roles_changed: [],
  runtime: null,
  source: null,
  egress: null,
  jobs_changed: [],
  apis_changed: [],
  secrets_added: [],
  secrets_removed: [],
  secrets_missing: [],
  migrations: [],
  planned_columns: [],
  unconfirmed_telemetry_fields: 0,
  unconfirmed_columns: 0,
}

const lines = (p: Partial<AppPublishChanges>) => changesFromServer({ ...none, ...p }).lines

describe('changesFromServer', () => {
  it('has no line when nothing changes', () => {
    expect(changesFromServer(none)).toEqual({ lines: [], complete: true })
  })

  it.each(['roles_changed', 'runtime', 'source', 'egress', 'jobs_changed', 'apis_changed', 'secrets_added', 'secrets_removed'] as const)(
    'is not complete without %s (a server from before it), and still shows the rest',
    (key) => {
      const { [key]: _, ...rest } = none
      const got = changesFromServer({ ...rest, roles_added: ['boss'] } as AppPublishChanges)
      expect(got.complete).toBe(false)
      expect(got.lines).toContainEqual({ sign: 'added', kind: 'role.new', role: 'boss' })
    },
  )

  it('shows new, changed and removed access', () => {
    expect(lines({ bindings_added: [binding()] })).toEqual([{ sign: 'added', warn: true, kind: 'access.new', target: 'garden.db', edit: true }])
    expect(lines({ bindings_added: [binding({ role: 'view' })], bindings_removed: ['garden'] })).toEqual([
      { sign: 'changed', warn: true, kind: 'access.changed', target: 'garden.db', edit: false },
    ])
    expect(lines({ bindings_removed: ['garden'] })).toEqual([{ sign: 'removed', warn: true, kind: 'access.removed', target: 'garden' }])
    const detail = { name: 'garden', kind: 'node' as const, target_node_id: garden, target_name: 'garden.db', scopes: [] }
    expect(lines({ bindings_removed: ['garden'], bindings_removed_details: [detail] })).toEqual([
      { sign: 'removed', warn: true, kind: 'access.removed', target: 'garden.db' },
    ])
  })

  it('names a binding of an approval by its name in app.yaml when the target is hidden', () => {
    const { target_name: _, ...unnamed } = binding()
    expect(lines({ bindings_added: [unnamed] })).toMatchObject([{ kind: 'access.new', target: 'garden' }])
  })

  it('shows the calls to APIs of other apps', () => {
    const api = binding({ name: 'shop', kind: 'api', target_name: 'Shop', role: null, api: 'orders', scopes: ['orders.read'] })
    expect(lines({ bindings_added: [api] })).toEqual([{ sign: 'added', warn: true, kind: 'api.new', target: 'Shop', api: 'orders', scopes: ['orders.read'] }])
    expect(lines({ bindings_added: [api], bindings_removed: ['shop'] })).toMatchObject([{ sign: 'changed', kind: 'api.changed' }])
    const detail = { name: 'shop', kind: 'api' as const, target_node_id: garden, target_name: 'Shop', api: 'orders', scopes: ['orders.read'] }
    expect(lines({ bindings_removed: ['shop'], bindings_removed_details: [detail] })).toEqual([
      { sign: 'removed', warn: true, kind: 'api.removed', target: 'Shop', api: 'orders' },
    ])
  })

  it('shows roles and their powers', () => {
    const role = (name: string, dflt: [boolean, boolean], grants: [boolean, boolean]) => ({
      role: name,
      default: { from: dflt[0], to: dflt[1] },
      grants_roles: { from: grants[0], to: grants[1] },
    })
    expect(
      lines({
        roles_added: ['boss'],
        roles_removed: ['old'],
        roles_changed: [role('boss', [false, true], [false, true]), role('member', [true, false], [true, false])],
      }),
    ).toEqual([
      { sign: 'added', kind: 'role.new', role: 'boss' },
      { sign: 'changed', warn: true, kind: 'role.grantsOn', role: 'boss' },
      { sign: 'changed', warn: true, kind: 'role.defaultOn', role: 'boss' },
      { sign: 'changed', kind: 'role.grantsOff', role: 'member' },
      { sign: 'changed', kind: 'role.defaultOff', role: 'member' },
      { sign: 'removed', warn: true, kind: 'role.removed', role: 'old' },
    ])
  })

  it('shows the runtime and the tables, one line for each database', () => {
    expect(lines({ runtime: { from: 'static', to: 'node22' } })).toEqual([{ sign: 'changed', warn: true, kind: 'runtime', from: 'static', to: 'node22' }])
    const run = (binding: string, name: string) => ({ binding, database_id: garden, name, status: 'pending' as const })
    expect(lines({ migrations: [run('garden', '0001'), run('garden', '0002'), run('shop', '0001')] })).toEqual([
      { sign: 'changed', warn: true, kind: 'tables', binding: 'garden', names: ['0001', '0002'] },
      { sign: 'changed', warn: true, kind: 'tables', binding: 'shop', names: ['0001'] },
    ])
  })

  it('shows the internet addresses', () => {
    const any = { any: true, hosts: [] }
    const only = (...hosts: string[]) => ({ any: false, hosts })
    expect(lines({ egress: { from: null, to: any } })).toEqual([{ sign: 'added', warn: true, kind: 'egress.any' }])
    expect(lines({ egress: { from: null, to: only('a.example') } })).toEqual([{ sign: 'added', warn: false, kind: 'egress.only', hosts: ['a.example'] }])
    expect(lines({ egress: { from: only('a.example'), to: only('a.example', 'c.example') } })).toEqual([
      { sign: 'changed', warn: true, kind: 'egress.only', hosts: ['a.example', 'c.example'] },
    ])
    expect(lines({ egress: { from: any, to: only() } })).toEqual([{ sign: 'changed', kind: 'egress.none' }])
  })

  it('shows scheduled jobs with their time limit', () => {
    const terms = (path: string, timeout_seconds: number) => ({ schedule: '0 3 * * *', path, timeout_seconds })
    expect(
      lines({
        jobs_changed: [
          { job: 'fresh', from: null, to: terms('/f', 60) },
          { job: 'gone', from: terms('/g', 60), to: null },
          { job: 'slow', from: terms('/s', 60), to: terms('/s', 900) },
        ],
      }),
    ).toEqual([
      { sign: 'added', kind: 'job.new', job: 'fresh', schedule: '0 3 * * *', path: '/f', seconds: 60 },
      { sign: 'removed', kind: 'job.removed', job: 'gone' },
      { sign: 'changed', kind: 'job.changed', job: 'slow', schedule: '0 3 * * *', path: '/s', seconds: 900 },
    ])
  })

  it('shows offered APIs with every term, and secrets by name', () => {
    const internal = { visibility: 'internal' as const, audience: [], preview_scopes: [], granted_by: null }
    const orders = { visibility: 'external' as const, protocol: 'http' as const, audience: ['users' as const], scopes: ['orders.read'], preview_scopes: [], granted_by: null }
    const got = lines({
      apis_changed: [
        { api: 'fresh', from: null, to: { ...internal, protocol: 'events', scopes: ['f.read'] } },
        { api: 'gone', from: { ...internal, protocol: 'http', scopes: ['g.read'] }, to: null },
        {
          api: 'orders',
          from: orders,
          to: { ...orders, audience: ['partners', 'users'], scopes: ['orders.read', 'orders.write'], preview_scopes: ['orders.read'], granted_by: 'approver' },
        },
      ],
      secrets_added: ['NEW_KEY'],
      secrets_removed: ['OLD_KEY'],
    })
    expect(got.slice(0, 3)).toMatchObject([
      { sign: 'added', warn: true, kind: 'offeredApi.new', api: 'fresh' },
      { sign: 'removed', warn: true, kind: 'offeredApi.removed', api: 'gone' },
      { sign: 'changed', warn: true, kind: 'offeredApi.changed', api: 'orders' },
    ])
    expect(got.map(changeText)).toContain('Offers internal API fresh (scopes: f.read); events, not requests')
    expect(got.map(changeText)).toContain(
      'Changed external API orders for partners, users (scopes: orders.read, orders.write); role approver can grant it; previews of other apps can use: orders.read',
    )
    expect(got).toContainEqual({ sign: 'added', kind: 'secret.new', name: 'NEW_KEY' })
    expect(got).toContainEqual({ sign: 'removed', kind: 'secret.removed', name: 'OLD_KEY' })
  })
})

describe('serverChangeTexts', () => {
  it('gives every name of the lines, for the note about hidden characters', () => {
    const texts = serverChangeTexts({
      ...none,
      bindings_added: [binding({ scopes: ['s.read'] })],
      bindings_removed: ['old'],
      roles_added: ['boss'],
      secrets_missing: ['KEY'],
      source_names: { from: 'Site A', to: 'Site B' },
      force_across: [{ deployment_id: garden, database_id: garden, name: '0001_plants' }],
    })
    for (const text of ['garden', 'garden.db', 's.read', 'old', 'boss', 'KEY', 'Site A', 'Site B', '0001_plants']) expect(texts).toContain(text)
  })
})
