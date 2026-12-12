// The API calls of the issues pages (card U-4a, operations of card X-1 and L-1):
// listIssues, createIssue, getIssue, updateIssue, listIssueEvents, listTemplates,
// plus getNode / getRoot (for folder context and permissions) and listMembers / listAgents
// (for assignee selection). Every call under /v1/issues and /v1/templates carries the
// Ruum-Tenant header (src/api/client.ts).

import { client, unwrap, type Schemas } from '../../api/client'
import { tenantPath } from '../../app/tenant'

export type Issue = Schemas['Issue']
export type IssueContent = Schemas['IssueContent']
export type IssueCounts = Schemas['IssueCounts']
export type IssueReport = Schemas['IssueReport']
export type IssueStatus = Schemas['IssueStatus']
export type IssueSource = Schemas['IssueSource']
export type IssueEvent = Schemas['IssueEvent']
export type IssueWrite = Schemas['IssueWrite']
export type CreateIssueRequest = Schemas['CreateIssueRequest']
export type UpdateIssueRequest = Schemas['UpdateIssueRequest']
export type CreateRevealRequestRequest = Schemas['CreateRevealRequestRequest']
export type RevealRequest = Schemas['RevealRequest']
export type Template = Schemas['Template']
export type Node = Schemas['Node']

export type IssueSort = 'updated' | 'last_seen' | 'count' | 'users'

/** The node type of an issue (`createIssue`, provider `ruum.issue`). */
export const ISSUE_TYPE = 'issue'

/** True for a typed node of type `issue`. */
export function isIssueNode(n: { kind: string; type?: string | null }): boolean {
  return n.kind === 'typed' && n.type === ISSUE_TYPE
}

/** The page of one issue (`/t/<space>/issues/<id>`). */
export function issuePath(tenantId: string, issueId: string): string {
  return tenantPath(tenantId, 'issues', issueId)
}

/** The issues list of a space or a folder (`/t/<space>/issues?within=<folderId>`). */
export function issuesPath(tenantId: string, opts?: { within?: string; view?: 'board' }): string {
  const base = tenantPath(tenantId, 'issues')
  const params = new URLSearchParams()
  if (opts?.within) params.set('within', opts.within)
  if (opts?.view === 'board') params.set('view', 'board')
  const q = params.toString()
  return q ? `${base}?${q}` : base
}

export type ListIssuesParams = {
  within?: string
  app_id?: string
  status?: IssueStatus
  source?: IssueSource
  assignee?: string
  sort?: IssueSort
  cursor?: string
  limit?: number
}

/** One page of issues the caller can see (`listIssues`). */
export function listIssues(params: ListIssuesParams = {}) {
  const query = {
    ...(params.within ? { within: params.within } : {}),
    ...(params.app_id ? { app_id: params.app_id } : {}),
    ...(params.status ? { status: params.status } : {}),
    ...(params.source ? { source: params.source } : {}),
    ...(params.assignee ? { assignee: params.assignee } : {}),
    ...(params.sort ? { sort: params.sort } : {}),
    ...(params.cursor ? { cursor: params.cursor } : {}),
    ...(params.limit ? { limit: params.limit } : {}),
  }
  return unwrap(client.GET('/v1/issues', { params: { query } }))
}

/** Files a new issue (`createIssue`). Needs `comment` on `parent_id`; only `edit`+ sets assignee/app_id. */
export function createIssue(body: CreateIssueRequest) {
  return unwrap(client.POST('/v1/issues', { body }))
}

/** Reads one issue (`getIssue`). Needs `view`; `report` is returned only for `edit`+. */
export function getIssue(issueId: string) {
  return unwrap(client.GET('/v1/issues/{node_id}', { params: { path: { node_id: issueId } } }))
}

/**
 * Updates an issue (`updateIssue`). Needs `edit`. Sends `If-Match: "<revision>"` when `revision`
 * is given so concurrent edits fail cleanly with `412 precondition_failed`.
 */
export function updateIssue(issueId: string, body: UpdateIssueRequest, revision?: number) {
  return unwrap(
    client.PATCH('/v1/issues/{node_id}', {
      params: {
        path: { node_id: issueId },
        ...(revision !== undefined ? { header: { 'If-Match': `"${revision}"` } } : {}),
      },
      body,
    }),
  )
}

/** One page of error occurrences of an issue (`listIssueEvents`). Needs `edit` on issue and app. */
export function listIssueEvents(issueId: string, cursor?: string, limit = 20) {
  return unwrap(
    client.GET('/v1/issues/{node_id}/events', {
      params: {
        path: { node_id: issueId },
        query: { ...(cursor ? { cursor } : {}), limit },
      },
    }),
  )
}

/** Asks the reporter of a report issue to reveal named `personal` fields (`createIssueRevealRequest`). */
export function createIssueRevealRequest(issueId: string, body: CreateRevealRequestRequest) {
  return unwrap(
    client.POST('/v1/issues/{node_id}/reveal-requests', {
      params: { path: { node_id: issueId } },
      body,
    }),
  )
}

/** Issue templates visible to the caller (`listTemplates`, kind `issue`). */
export function listIssueTemplates() {
  return unwrap(client.GET('/v1/templates', { params: { query: { kind: 'issue', limit: 100 } } }))
}

/** A folder node by ID, or the tenant's root folder when `folderId` is omitted. */
export function loadTargetFolder(folderId?: string): Promise<Node | null> {
  if (folderId) {
    return unwrap(client.GET('/v1/nodes/{node_id}', { params: { path: { node_id: folderId } } })).catch(() => null)
  }
  return unwrap(client.GET('/v1/nodes/root')).catch(() => null)
}

/** One candidate assignee (a member of the space or an agent). */
export type AssigneeOption = {
  id: string
  kind: 'user' | 'agent'
  name: string
  ownerName?: string
}

/**
 * People and agents that can be selected as an assignee or filter value. Guests cannot list
 * members, so `canListMembers` skips that call and falls back to the caller and any agents they
 * can see. Failures are swallowed: the UI stays usable without the dropdown options.
 */
export async function loadAssignees(
  tenantId: string,
  canListMembers: boolean,
  me: { id: string; name: string },
): Promise<AssigneeOption[]> {
  const byId = new Map<string, AssigneeOption>()
  byId.set(me.id, { id: me.id, kind: 'user', name: me.name })

  const [members, agents] = await Promise.all([
    canListMembers
      ? unwrap(client.GET('/v1/tenants/{tenant_id}/members', { params: { path: { tenant_id: tenantId }, query: { limit: 200 } } }))
          .then((p) => p.items)
          .catch(() => [] as Schemas['Member'][])
      : Promise.resolve([] as Schemas['Member'][]),
    unwrap(client.GET('/v1/agents', { params: { query: { limit: 200 } } }))
      .then((p) => p.items)
      .catch(() => [] as Schemas['Agent'][]),
  ])

  const personNames = new Map<string, string>([[me.id, me.name]])
  for (const m of members) {
    personNames.set(m.user_id, m.display_name)
    byId.set(m.user_id, { id: m.user_id, kind: 'user', name: m.display_name })
  }
  for (const a of agents) {
    if (a.disabled_at) continue
    byId.set(a.id, { id: a.id, kind: 'agent', name: a.name, ownerName: personNames.get(a.owner_id) })
  }

  return [...byId.values()]
}
