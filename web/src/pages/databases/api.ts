// The calls of the database pages (card U-2a). Every database operation takes the `Ruum-Tenant`
// header; the client adds it only for the paths in its list, so these calls send it themselves.

import { client, unwrap, type Schemas } from '../../api/client'

export type Database = Schemas['Database']
export type Approval = Schemas['DatabaseApproval'] & { tables?: string[] }
export type Grant = Schemas['DatabaseAccessGrant'] & { restore_point_at?: string | null; use_count?: number }
export type GrantKind = Schemas['DatabaseAccessGrantKind']
export type DataClass = Schemas['DataClass']
export type Agent = Schemas['Agent']
export type RestorePoint = Schemas['RestorePoint']
export type RestorePointPage = Schemas['RestorePointPage']
export type RestoreDatabaseRequest = Schemas['RestoreDatabaseRequest']

const header = (tenant: string) => ({ 'Ruum-Tenant': tenant })

export function getDatabase(tenant: string, nodeId: string) {
  return unwrap(client.GET('/v1/databases/{node_id}', { params: { path: { node_id: nodeId }, header: header(tenant) } }))
}

export function listApprovals(tenant: string, nodeId: string, cursor: string | undefined, status?: Schemas['ApprovalStatus']) {
  return unwrap(
    client.GET('/v1/databases/{node_id}/approvals', {
      params: { path: { node_id: nodeId }, header: header(tenant), query: { ...(status ? { status } : {}), ...(cursor ? { cursor } : {}) } },
    }),
  )
}

export function getApproval(tenant: string, nodeId: string, approvalId: string) {
  return unwrap(
    client.GET('/v1/databases/{node_id}/approvals/{approval_id}', {
      params: { path: { node_id: nodeId, approval_id: approvalId }, header: header(tenant) },
    }),
  )
}

export function decideApproval(tenant: string, nodeId: string, approvalId: string, body: Schemas['DecideDatabaseApprovalRequest']) {
  return unwrap(
    client.POST('/v1/databases/{node_id}/approvals/{approval_id}/decision', {
      params: { path: { node_id: nodeId, approval_id: approvalId }, header: header(tenant) },
      body,
    }),
  )
}

export function listGrants(tenant: string, nodeId: string, cursor: string | undefined, active?: boolean) {
  return unwrap(
    client.GET('/v1/databases/{node_id}/access-grants', {
      params: { path: { node_id: nodeId }, header: header(tenant), query: { ...(active ? { active } : {}), ...(cursor ? { cursor } : {}) } },
    }),
  )
}

export function createGrant(tenant: string, nodeId: string, body: Schemas['CreateDatabaseAccessGrantRequest']) {
  return unwrap(client.POST('/v1/databases/{node_id}/access-grants', { params: { path: { node_id: nodeId }, header: header(tenant) }, body }))
}

export function revokeGrant(tenant: string, nodeId: string, grantId: string) {
  return unwrap(
    client.DELETE('/v1/databases/{node_id}/access-grants/{grant_id}', {
      params: { path: { node_id: nodeId, grant_id: grantId }, header: header(tenant) },
    }),
  )
}

/** The newest migrations (the Overview shows a few; the full list waits for its tab). */
export function listMigrations(tenant: string, nodeId: string, limit: number) {
  return unwrap(
    client.GET('/v1/databases/{node_id}/migrations', { params: { path: { node_id: nodeId }, header: header(tenant), query: { limit } } }),
  )
}

export function listBranches(tenant: string, nodeId: string, limit: number) {
  return unwrap(
    client.GET('/v1/databases/{node_id}/branches', { params: { path: { node_id: nodeId }, header: header(tenant), query: { limit } } }),
  )
}

export function getNode(tenant: string, nodeId: string) {
  return unwrap(client.GET('/v1/nodes/{node_id}', { params: { path: { node_id: nodeId }, header: header(tenant) } }))
}

/** The agents the person may list (their own; an admin sees all), every page up to 1,000. */
export async function listAllAgents(tenant: string): Promise<Agent[]> {
  const all: Agent[] = []
  let cursor: string | undefined
  for (let i = 0; i < 10; i++) {
    const page = await unwrap(client.GET('/v1/agents', { params: { header: header(tenant), query: cursor ? { cursor } : {} } }))
    all.push(...page.items)
    if (!page.next_cursor) break
    cursor = page.next_cursor
  }
  return all
}

/** Restore points and the point-in-time window (`listDatabaseRestorePoints`, needs view). */
export function listRestorePoints(tenant: string, nodeId: string, cursor?: string) {
  return unwrap(
    client.GET('/v1/databases/{node_id}/restore-points', {
      params: { path: { node_id: nodeId }, header: header(tenant), query: { ...(cursor ? { cursor } : {}) } },
    }),
  )
}

/** Records a named restore point (`createDatabaseRestorePoint`, needs edit). */
export function createRestorePoint(tenant: string, nodeId: string, label: string) {
  return unwrap(
    client.POST('/v1/databases/{node_id}/restore-points', {
      params: { path: { node_id: nodeId }, header: header(tenant) },
      body: { label },
    }),
  )
}

/** Restores a database from a restore point (`restoreDatabase`, needs manage, users only). */
export function restoreDatabase(tenant: string, nodeId: string, body: RestoreDatabaseRequest) {
  return unwrap(
    client.POST('/v1/databases/{node_id}/restore', {
      params: { path: { node_id: nodeId }, header: header(tenant) },
      body,
    }),
  )
}
