// The mock of the database operations of the database pages (card U-2a): one live database with a
// branch, requests of an agent (a statement, a migration and a grant request), grants and
// migrations. Every value is typed by the contract; the contract check of the tests checks the
// requests. The state follows `db`: `resetDb()` makes a new `db`, and the next call seeds anew.

import type { Schemas } from '../api/client'
import { REVIEW_RULES } from '../pages/databases/helpers'
import { db, ids, type MockDb } from './db'
import { Fail, page, route } from './handlers'

type Node = Schemas['Node']
type Database = Schemas['Database']
type Approval = Schemas['DatabaseApproval']
type Grant = Schemas['DatabaseAccessGrant']

/** IDs of the database seed. */
export const dbIds = {
  garden: '0190a000-0000-7000-8000-000000000601',
  gardenBranch: '0190a000-0000-7000-8000-000000000602',
  statement: '0190a000-0000-7000-8000-000000000611',
  migration: '0190a000-0000-7000-8000-000000000612',
  grantRequest: '0190a000-0000-7000-8000-000000000613',
  used: '0190a000-0000-7000-8000-000000000614',
  activeGrant: '0190a000-0000-7000-8000-000000000621',
  endedGrant: '0190a000-0000-7000-8000-000000000622',
  migration1: '0190a000-0000-7000-8000-000000000631',
  migration2: '0190a000-0000-7000-8000-000000000632',
  restorePoint1: '0190a000-0000-7000-8000-000000000651',
  restorePoint2: '0190a000-0000-7000-8000-000000000652',
}

const claude: Schemas['PrincipalRef'] = { kind: 'agent', id: ids.agentClaude, display_name: 'Claude Desktop' }
const ada: Schemas['PrincipalRef'] = { kind: 'user', id: ids.ada, display_name: 'Ada Lovelace' }
const byClaude: Schemas['ActorPair'] = { actor: claude, on_behalf_of: ids.ada, on_behalf_of_display_name: 'Ada Lovelace' }
const byAda: Schemas['ActorPair'] = { actor: ada, on_behalf_of: null }

const iso = (ms: number) => new Date(ms).toISOString()
const MIN = 60_000

function dbNode(p: Partial<Node> & Pick<Node, 'id' | 'name'>, at: string): Node {
  return {
    tenant_id: ids.personal,
    parent_id: ids.documents,
    kind: 'typed',
    type: 'database',
    link_kind: null,
    link_target: null,
    head_version: null,
    owner_id: ids.ada,
    size_bytes: 0,
    revision: 1,
    trashed_at: null,
    created_at: at,
    updated_at: at,
    created_by: byClaude,
    updated_by: byClaude,
    my_role: 'manage',
    my_can_share: true,
    editors_can_share: null,
    editors_can_share_effective: true,
    ...p,
  }
}

const limits: Schemas['DatabaseLimits'] = {
  max_size_bytes: 2 ** 30,
  statement_timeout_ms: 30_000,
  max_rows: 10_000,
  max_result_bytes: 10 * 2 ** 20,
  max_branch_source_bytes: 2 ** 30,
}

const allPermissions: Schemas['DatabasePermissions'] = {
  query_read: true,
  query_write: true,
  change_schema: true,
  write_live: true,
  read_personal: true,
  read_secret: true,
}

function approval(p: Partial<Approval> & Pick<Approval, 'id' | 'subject'>, now: number): Approval {
  return {
    node_id: dbIds.garden,
    status: 'pending',
    statement: null,
    migration_name: null,
    planned_columns: [],
    grant_request: null,
    params: [],
    reasons: [],
    estimated_rows: null,
    requested_by: byClaude,
    decided_by: null,
    decided_at: null,
    comment: null,
    review_url: `http://localhost:5173/t/${ids.personal}/databases/${dbIds.garden}/access?request=${p.id}`,
    expires_at: iso(now + 24 * 60 * MIN - 3 * MIN),
    created_at: iso(now - 3 * MIN),
    ...p,
  }
}

function seed(now: number) {
  const created = iso(now - 25 * 24 * 60 * MIN)
  const databases: Database[] = [
    {
      node: dbNode({ id: dbIds.garden, name: 'garden', size_bytes: 120 * 2 ** 20 }, created),
      manifest: { manifest_version: 1, engine: 'postgres', version: '17', plan: 'shared-small', extensions: [] },
      manifest_version_id: '0190a000-0000-7000-8000-000000000641',
      status: { state: 'ready', reason: null, message: null, observed_version_id: '0190a000-0000-7000-8000-000000000641', at: created },
      size_bytes: 120 * 2 ** 20,
      limits,
      branch_of: null,
      branch_data: null,
      pitr_window: { earliest: iso(now - 7 * 24 * 60 * MIN), latest: iso(now) },
      unconfirmed_columns: 3,
      my_permissions: { ...allPermissions },
    },
    {
      node: dbNode({ id: dbIds.gardenBranch, name: 'garden branch 1', created_by: byAda, updated_by: byAda }, iso(now - 60 * MIN)),
      manifest: { manifest_version: 1, engine: 'postgres', version: '17', plan: 'shared-small', extensions: [] },
      manifest_version_id: '0190a000-0000-7000-8000-000000000642',
      status: { state: 'ready', reason: null, message: null, observed_version_id: null, at: iso(now - 60 * MIN) },
      size_bytes: 12 * 2 ** 20,
      limits,
      branch_of: dbIds.garden,
      branch_data: 'masked',
      pitr_window: null,
      unconfirmed_columns: 0,
      my_permissions: { ...allPermissions },
    },
  ]
  const approvals: Approval[] = [
    approval(
      {
        id: dbIds.statement,
        subject: 'statement',
        statement: 'DELETE FROM plants',
        reasons: ['delete_without_where'],
        estimated_rows: 1240,
        params: [{ $ruum: 'hidden', class: 'personal' }, null],
      },
      now,
    ),
    approval(
      {
        id: dbIds.migration,
        subject: 'migration',
        migration_name: '0003_add_customers',
        statement: 'CREATE TABLE customers (name text, email text, phone text, since date)',
        reasons: ['migration'],
        planned_columns: [
          { schema: 'public', table: 'customers', column: 'name', change: 'added', type: 'text', suggested_class: 'personal' },
          { schema: 'public', table: 'customers', column: 'email', change: 'added', type: 'text', suggested_class: 'secret' },
          { schema: 'public', table: 'customers', column: 'phone', change: 'added', type: 'text', suggested_class: null },
          { schema: 'public', table: 'customers', column: 'since', change: 'added', type: 'date', suggested_class: 'normal' },
        ],
        created_at: iso(now - 10 * MIN),
      },
      now,
    ),
    approval(
      {
        id: dbIds.grantRequest,
        subject: 'grant',
        reasons: ['grant'],
        grant_request: { kind: 'write_live', duration_minutes: 60, reason: 'Fix the 12 plants with a wrong family.', grant_id: null },
        created_at: iso(now - 20 * MIN),
      },
      now,
    ),
    approval(
      {
        id: dbIds.used,
        subject: 'statement',
        status: 'used',
        statement: 'UPDATE plants SET family = $L1',
        reasons: ['update_without_where'],
        estimated_rows: 12,
        params: [],
        decided_by: ids.ada,
        decided_by_display_name: 'Ada Lovelace',
        decided_at: iso(now - 2 * 60 * MIN),
        created_at: iso(now - 3 * 60 * MIN),
        expires_at: iso(now - 105 * MIN),
      },
      now,
    ),
  ]
  const grants: Grant[] = [
    {
      id: dbIds.activeGrant,
      node_id: dbIds.garden,
      kind: 'write_live',
      agent_id: ids.agentClaude,
      agent_display_name: 'Claude Desktop',
      granted_by: ids.ada,
      granted_by_display_name: 'Ada Lovelace',
      reason: null,
      starts_at: iso(now - 2 * MIN),
      expires_at: iso(now + 58 * MIN),
      revoked_at: null,
      revoked_by: null,
      restore_point_id: '0190a000-0000-7000-8000-000000000651',
      created_at: iso(now - 2 * MIN),
    },
    {
      id: dbIds.endedGrant,
      node_id: dbIds.garden,
      kind: 'read_personal',
      agent_id: ids.agentClaude,
      agent_display_name: 'Claude Desktop',
      granted_by: ids.ada,
      granted_by_display_name: 'Ada Lovelace',
      reason: null,
      starts_at: iso(now - 5 * 60 * MIN),
      expires_at: iso(now - 4 * 60 * MIN),
      revoked_at: iso(now - 4.5 * 60 * MIN),
      revoked_by: claude,
      restore_point_id: null,
      created_at: iso(now - 5 * 60 * MIN),
    },
  ]
  const migrations: Schemas['DatabaseMigration'][] = [
    {
      id: dbIds.migration2,
      node_id: dbIds.garden,
      name: '0002_add_tags',
      checksum: 'b'.repeat(64),
      status: 'applied',
      error: null,
      new_columns: [],
      restore_point_id: null,
      by: byClaude,
      at: iso(now - 24 * 60 * MIN),
    },
    {
      id: dbIds.migration1,
      node_id: dbIds.garden,
      name: '0001_add_plants',
      checksum: 'a'.repeat(64),
      status: 'applied',
      error: null,
      new_columns: [],
      restore_point_id: null,
      by: byAda,
      at: iso(now - 2 * 24 * 60 * MIN),
    },
  ]
  const restorePoints: Schemas['RestorePoint'][] = [
    {
      id: dbIds.restorePoint1,
      node_id: dbIds.garden,
      label: null,
      reason: 'before_write_grant',
      at: iso(now - 2 * MIN),
      by: byClaude,
    },
    {
      id: dbIds.restorePoint2,
      node_id: dbIds.garden,
      label: 'Before plant import',
      reason: 'manual',
      at: iso(now - 3 * 60 * MIN),
      by: byAda,
    },
  ]
  return { databases, approvals, grants, migrations, restorePoints }
}

export type DatabaseState = ReturnType<typeof seed>

let state: DatabaseState | null = null
let stateOf: MockDb | null = null

/**
 * The database state of the mock; a new `db` (after `resetDb()`) seeds it anew, and adds the
 * database nodes to `db.nodes` then. Tests change it.
 */
export function databaseState(): DatabaseState {
  if (!state || stateOf !== db) {
    // A deep copy without shared objects: a test that changes one row changes no other row.
    state = JSON.parse(JSON.stringify(seed(Date.now()))) as DatabaseState
    stateOf = db
    // The database nodes are nodes too (getNode, Files): the seed adds them once per `db`.
    for (const d of state.databases) if (!db.nodes.some((n) => n.id === d.node.id)) db.nodes.push(structuredClone(d.node))
  }
  return state
}

function findDatabase(id: string, tenant: string): Database {
  if (!tenant) throw new Fail(400, 'bad_request', 'The Ruum-Tenant header is missing.')
  const d = databaseState().databases.find((x) => x.node.id === id && x.node.tenant_id === tenant)
  if (!d) throw new Fail(404, 'not_found', 'Database not found.')
  return d
}

const newest = <T extends { created_at: string }>(items: T[]) => [...items].sort((a, b) => b.created_at.localeCompare(a.created_at))

/** The checks of `createDatabaseAccessGrant` on the agent: paused, ended, outside its folder, Can view for writes. */
function checkAgentScope(agent: Schemas['Agent'], kind: Schemas['DatabaseAccessGrantKind'], node: Node) {
  if (agent.disabled_at) throw new Fail(403, 'agent_disabled', 'The agent is paused.')
  if (agent.scope.expires_at && Date.parse(agent.scope.expires_at) <= Date.now())
    throw new Fail(403, 'scope_exceeded', 'The access of the agent has ended.')
  if (agent.scope.subtree) {
    let cur: Node | undefined = node
    while (cur && cur.id !== agent.scope.subtree) cur = db.nodes.find((n) => n.id === cur!.parent_id)
    if (!cur) throw new Fail(403, 'scope_exceeded', 'The database is outside the folder of the agent.')
  }
  if (kind === 'write_live' && agent.scope.max_role !== 'edit' && agent.scope.max_role !== 'manage')
    throw new Fail(403, 'scope_exceeded', 'write_live needs edit in the scope of the agent.')
}

/** The handlers; `src/mocks/handlers.ts` spreads them into its list. */
/** The answer of the server for an engine that cannot make restore points (`backups.rs` `unsupported`). */
function noRestorePoints() {
  return new Fail(409, 'conflict', 'this database engine cannot make restore points', 'restore_points_not_supported')
}

export function databaseHandlers() {
  return [
    route('get', '/v1/databases/{node_id}', ({ params, tenant }) => findDatabase(params.node_id, tenant)),
    route('get', '/v1/databases/{node_id}/migrations', ({ params, tenant, query }) => {
      findDatabase(params.node_id, tenant)
      return page(
        databaseState().migrations.filter((m) => m.node_id === params.node_id),
        query,
      )
    }),
    route('get', '/v1/databases/{node_id}/branches', ({ params, tenant, query }) => {
      findDatabase(params.node_id, tenant)
      return page(
        databaseState().databases.filter((d) => d.branch_of === params.node_id),
        query,
      )
    }),
    // Restore points and restore (card D-4, U-4c): snapshots only (`window: null`). An engine
    // without restore points (SQLite) answers 409 `conflict`, as the server (`backups.rs`).
    route('get', '/v1/databases/{node_id}/restore-points', ({ params, tenant, query }) => {
      const d = findDatabase(params.node_id, tenant)
      if (d.manifest.engine === 'sqlite') throw noRestorePoints()
      const items = [...databaseState().restorePoints]
        .filter((rp) => rp.node_id === params.node_id)
        .sort((a, b) => b.at.localeCompare(a.at))
      return { ...page(items, query), window: null }
    }),
    route(
      'post',
      '/v1/databases/{node_id}/restore-points',
      ({ params, tenant, body }) => {
        const d = findDatabase(params.node_id, tenant)
        if (!d.my_permissions?.query_write) throw new Fail(403, 'permission_denied', 'Creating a restore point needs edit.')
        if (d.manifest.engine === 'sqlite') throw noRestorePoints()
        const now = Date.now()
        const rp: Schemas['RestorePoint'] = {
          id: crypto.randomUUID(),
          node_id: d.node.id,
          label: body.label,
          reason: 'manual',
          at: iso(now),
          by: byAda,
        }
        databaseState().restorePoints.unshift(rp)
        db.seq += 1
        return { restore_point: rp, change: { seq: db.seq, actor: ada, on_behalf_of: null, at: iso(now) } }
      },
      { status: 201 },
    ),
    route(
      'post',
      '/v1/databases/{node_id}/restore',
      ({ params, tenant, body }) => {
        const d = findDatabase(params.node_id, tenant)
        if (!d.my_permissions?.change_schema) throw new Fail(403, 'permission_denied', 'Restoring a database needs manage.')
        if (body.at) {
          throw new Fail(422, 'validation_failed', 'Point-in-time restore is not available yet.', 'point_in_time_not_available')
        }
        const rp = databaseState().restorePoints.find((x) => x.id === body.restore_point_id && x.node_id === d.node.id)
        if (!rp) throw new Fail(404, 'not_found', 'Restore point not found.')
        const now = Date.now()
        db.seq += 1
        if (body.target === 'in_place') {
          const safety: Schemas['RestorePoint'] = {
            id: crypto.randomUUID(),
            node_id: d.node.id,
            label: null,
            reason: 'before_restore',
            at: iso(now),
            by: byAda,
          }
          databaseState().restorePoints.unshift(safety)
          d.status = { ...d.status, state: 'updating', at: iso(now) }
          return { database: d, change: { seq: db.seq, actor: ada, on_behalf_of: null, at: iso(now) } }
        }
        const newId = crypto.randomUUID()
        const name = body.name?.trim() || `${d.node.name} (restored)`
        const newNode: Node = {
          ...structuredClone(d.node),
          id: newId,
          name,
          created_at: iso(now),
          updated_at: iso(now),
          created_by: byAda,
          updated_by: byAda,
        }
        const restored: Database = {
          ...structuredClone(d),
          node: newNode,
          status: { state: 'ready', reason: null, message: null, observed_version_id: d.manifest_version_id, at: iso(now) },
          branch_of: null,
          branch_data: null,
        }
        databaseState().databases.push(restored)
        db.nodes.push(structuredClone(newNode))
        return { database: restored, change: { seq: db.seq, actor: ada, on_behalf_of: null, at: iso(now) } }
      },
      { status: 202 },
    ),
    route('get', '/v1/databases/{node_id}/access-grants', ({ params, tenant, query }) => {
      findDatabase(params.node_id, tenant)
      const now = Date.now()
      const active = query.get('active') === 'true'
      const items = databaseState().grants.filter(
        (g) => g.node_id === params.node_id && (!active || (!g.revoked_at && Date.parse(g.expires_at) > now)),
      )
      return page(newest(items), query)
    }),
    route(
      'post',
      '/v1/databases/{node_id}/access-grants',
      ({ params, tenant, body }) => {
        const d = findDatabase(params.node_id, tenant)
        const agent = db.agents.find((a) => a.id === body.agent_id && a.tenant_id === tenant)
        if (!agent) throw new Fail(404, 'not_found', 'Agent not found.')
        if (agent.owner_id !== ids.ada) throw new Fail(403, 'permission_denied', 'Only the user the agent acts for may give it access.')
        checkAgentScope(agent, body.kind, d.node)
        if (body.kind === 'read_personal' && body.duration_minutes > 480)
          throw new Fail(422, 'validation_failed', 'read_personal lasts at most 480 minutes.')
        if (body.kind === 'write_live' && !d.my_permissions?.query_write) throw new Fail(403, 'permission_denied', 'write_live needs edit.')
        const now = Date.now()
        const grant: Grant = {
          id: crypto.randomUUID(),
          node_id: d.node.id,
          kind: body.kind,
          agent_id: agent.id,
          agent_display_name: agent.name,
          granted_by: ids.ada,
          granted_by_display_name: 'Ada Lovelace',
          reason: body.reason ?? null,
          starts_at: iso(now),
          expires_at: iso(now + body.duration_minutes * MIN),
          revoked_at: null,
          revoked_by: null,
          restore_point_id: body.kind === 'write_live' ? crypto.randomUUID() : null,
          created_at: iso(now),
        }
        databaseState().grants.push(grant)
        db.seq += 1
        return { grant, change: { seq: db.seq, actor: ada, on_behalf_of: null, at: iso(now) } }
      },
      { status: 201 },
    ),
    route('delete', '/v1/databases/{node_id}/access-grants/{grant_id}', ({ params, tenant }) => {
      findDatabase(params.node_id, tenant)
      const g = databaseState().grants.find((x) => x.id === params.grant_id && x.node_id === params.node_id)
      if (!g) throw new Fail(404, 'not_found', 'Grant not found.')
      const now = iso(Date.now())
      if (!g.revoked_at) {
        g.revoked_at = now
        g.revoked_by = ada
      }
      db.seq += 1
      return { grant: g, change: { seq: db.seq, actor: ada, on_behalf_of: null, at: now } }
    }),
    route('get', '/v1/databases/{node_id}/approvals', ({ params, tenant, query }) => {
      findDatabase(params.node_id, tenant)
      const status = query.get('status')
      const items = databaseState().approvals.filter((a) => a.node_id === params.node_id && (!status || a.status === status))
      return page(newest(items), query)
    }),
    route('get', '/v1/databases/{node_id}/approvals/{approval_id}', ({ params, tenant }) => {
      findDatabase(params.node_id, tenant)
      const a = databaseState().approvals.find((x) => x.id === params.approval_id && x.node_id === params.node_id)
      if (!a) throw new Fail(404, 'not_found', 'Approval not found.')
      return a
    }),
    route('post', '/v1/databases/{node_id}/approvals/{approval_id}/decision', ({ params, tenant, body }) => {
      const d = findDatabase(params.node_id, tenant)
      const a = databaseState().approvals.find((x) => x.id === params.approval_id && x.node_id === params.node_id)
      if (!a) throw new Fail(404, 'not_found', 'Approval not found.')
      if (a.status !== 'pending') throw new Fail(409, 'conflict', `The approval is ${a.status}, not pending.`)
      if (a.subject === 'grant') {
        // The server checks the agent again on Approve and Deny.
        const agent = db.agents.find((x) => x.id === a.requested_by.actor.id)
        if (!agent) throw new Fail(403, 'agent_disabled', 'The agent is gone.')
        if (body.decision === 'deny') {
          if (agent.disabled_at) throw new Fail(403, 'agent_disabled', 'The agent is paused.')
        } else checkAgentScope(agent, a.grant_request?.kind ?? 'write_live', d.node)
      }
      if (body.classes && (a.subject !== 'migration' || !d.my_permissions?.change_schema))
        throw new Fail(403, 'permission_denied', 'Confirming classes needs manage on a migration request.')
      if (body.decision === 'approve' && a.subject !== 'grant' && body.review_rules !== REVIEW_RULES)
        throw new Fail(409, 'conflict', 'This page does not show all that the request names.', 'approval_stale', { reason: 'review_rules' })
      const now = Date.now()
      a.status = body.decision === 'approve' ? 'approved' : 'denied'
      a.decided_by = ids.ada
      a.decided_by_display_name = 'Ada Lovelace'
      a.decided_at = iso(now)
      a.comment = body.comment ?? null
      if (body.decision === 'approve') {
        a.expires_at = iso(now + 15 * MIN)
        if (a.subject === 'grant' && a.grant_request) {
          const grant: Grant = {
            id: crypto.randomUUID(),
            node_id: d.node.id,
            kind: a.grant_request.kind,
            agent_id: a.requested_by.actor.id,
            agent_display_name: a.requested_by.actor.display_name,
            granted_by: ids.ada,
            granted_by_display_name: 'Ada Lovelace',
            reason: a.grant_request.reason,
            starts_at: iso(now),
            expires_at: iso(now + a.grant_request.duration_minutes * MIN),
            revoked_at: null,
            revoked_by: null,
            restore_point_id: a.grant_request.kind === 'write_live' ? crypto.randomUUID() : null,
            created_at: iso(now),
          }
          databaseState().grants.push(grant)
          a.grant_request = { ...a.grant_request, grant_id: grant.id }
        }
      }
      return a
    }),
  ]
}
