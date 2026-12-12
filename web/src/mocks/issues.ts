// Mock API handlers for issues and issue templates (card U-4a, operations of X-1 and L-1):
// listIssues, createIssue, getIssue, updateIssue, listIssueEvents, and listTemplates.
// State is keyed off `db` via WeakMap so `resetDb()` starts fresh for every test.

import { http, type HttpHandler } from 'msw'
import type { Schemas } from '../api/client'
import { appIds, appState } from './apps'
import { byUser, db, ids, userRef } from './db'
import { Fail, findNode, newId, now, page, record, route } from './handlers'

type Issue = Schemas['Issue']
type IssueContent = Schemas['IssueContent']
type IssueCounts = Schemas['IssueCounts']
type IssueReport = Schemas['IssueReport']
type IssueEvent = Schemas['IssueEvent']
type IssueStatus = Schemas['IssueStatus']
type IssueSource = Schemas['IssueSource']
type Node = Schemas['Node']
type Template = Schemas['Template']

export const issueIds = {
  folder: '0190a000-0000-7000-8000-000000000f01',
  error: '0190a000-0000-7000-8000-000000000f11',
  report: '0190a000-0000-7000-8000-000000000f12',
  feature: '0190a000-0000-7000-8000-000000000f13',
  event1: '0190a000-0000-7000-8000-000000000f21',
  event2: '0190a000-0000-7000-8000-000000000f22',
  revealReq: '0190a000-0000-7000-8000-000000000f31',
}

/** Seeded receipt token for `issueIds.report` (`/r#<token>`, card U-4b). */
export const demoReceiptToken = 'ruum_rcpt_demo_receipt_token_0123456789abcdef'

type StoredRevealRequest = {
  id: string
  fields: { field: string; state: 'pending' | 'allowed' | 'refused' }[]
  reason: string
  created_at: string
  decided_at: string | null
}

type StoredIssue = {
  nodeId: string
  tenant: string
  content: IssueContent
  counts: IssueCounts | null
  report: IssueReport | null
  events: IssueEvent[]
  /** Reporter-authored title kept for the receipt (never later edits by the team). */
  reportTitle?: string
  receiptToken?: string | null
  refusedFields?: string[]
  revealRequests?: StoredRevealRequest[]
  rawValues?: Record<string, string[]>
}

const t0 = '2026-11-05T14:00:00Z'
const t1 = '2026-11-06T09:00:00Z'
const t2 = '2026-11-06T09:58:00Z'

/** The gallery's issue templates; mocks/templates.ts answers listTemplates for every kind. */
export const GALLERY_TEMPLATES: Template[] = [
  {
    id: 'gallery:issue-bug',
    kind: 'issue',
    source: 'gallery',
    name: 'Bug',
    description: 'Something does not work as it should.',
    version: '1.0.0',
    node_id: null,
    manifest: {
      manifest_version: 1,
      kind: 'issue',
      name: 'Bug',
      version: '1.0.0',
      issue: {
        schema: {
          type: 'object',
          required: ['steps', 'actual'],
          additionalProperties: false,
          properties: {
            steps: { type: 'string', maxLength: 10000 },
            expected: { type: 'string', maxLength: 10000 },
            actual: { type: 'string', maxLength: 10000 },
            severity: { enum: ['low', 'medium', 'high', 'critical'] },
            app_version: { type: 'string', maxLength: 100 },
          },
        },
        layout: [
          { field: 'steps', widget: 'textarea', label: 'Steps to reproduce' },
          { field: 'expected', widget: 'textarea', label: 'Expected' },
          { field: 'actual', widget: 'textarea', label: 'Actual' },
          { field: 'severity', widget: 'select', label: 'Severity' },
          { field: 'app_version', widget: 'app_version', label: 'App version' },
        ],
      },
    },
  },
  {
    id: 'gallery:issue-feature',
    kind: 'issue',
    source: 'gallery',
    name: 'Feature request',
    description: 'Something new that the app should do.',
    version: '1.0.0',
    node_id: null,
    manifest: {
      manifest_version: 1,
      kind: 'issue',
      name: 'Feature request',
      version: '1.0.0',
      issue: {
        schema: {
          type: 'object',
          required: ['problem'],
          additionalProperties: false,
          properties: {
            problem: { type: 'string', maxLength: 10000 },
            proposal: { type: 'string', maxLength: 10000 },
            who_needs_it: { type: 'string', maxLength: 2000 },
          },
        },
        layout: [
          { field: 'problem', widget: 'textarea', label: 'Problem' },
          { field: 'proposal', widget: 'textarea', label: 'Proposal' },
          { field: 'who_needs_it', widget: 'text', label: 'Who needs it' },
        ],
      },
    },
  },
  {
    id: 'gallery:issue-question',
    kind: 'issue',
    source: 'gallery',
    name: 'Question',
    description: 'A question about the app or the project.',
    version: '1.0.0',
    node_id: null,
    manifest: {
      manifest_version: 1,
      kind: 'issue',
      name: 'Question',
      version: '1.0.0',
      issue: {
        schema: {
          type: 'object',
          required: ['question'],
          additionalProperties: false,
          properties: {
            question: { type: 'string', maxLength: 10000 },
            context: { type: 'string', maxLength: 10000 },
          },
        },
        layout: [
          { field: 'question', widget: 'textarea', label: 'Question' },
          { field: 'context', widget: 'textarea', label: 'Context' },
        ],
      },
    },
  },
  {
    id: 'gallery:issue-error',
    kind: 'issue',
    source: 'gallery',
    name: 'Error',
    description: 'An error that monitoring found in an app. Opened by Ruum for each new error.',
    version: '1.0.0',
    node_id: null,
    manifest: {
      manifest_version: 1,
      kind: 'issue',
      name: 'Error',
      version: '1.0.0',
      issue: {
        schema: {
          type: 'object',
          required: ['error_type'],
          additionalProperties: false,
          properties: {
            error_type: { type: 'string', maxLength: 200 },
            message_template: { type: 'string', maxLength: 2000 },
            where: { type: 'string', maxLength: 500 },
            environment: { enum: ['live', 'preview'] },
            app_version: { type: 'string', maxLength: 100 },
            severity: { enum: ['low', 'medium', 'high', 'critical'] },
          },
        },
      },
    },
  },
]

const REQUIRED_FIELDS: Record<string, { canonical: string; required: string[] }> = {
  'gallery:bug': { canonical: 'gallery:issue-bug', required: ['steps', 'actual'] },
  'gallery:issue-bug': { canonical: 'gallery:issue-bug', required: ['steps', 'actual'] },
  'gallery:feature': { canonical: 'gallery:issue-feature', required: ['problem'] },
  'gallery:issue-feature': { canonical: 'gallery:issue-feature', required: ['problem'] },
  'gallery:question': { canonical: 'gallery:issue-question', required: ['question'] },
  'gallery:issue-question': { canonical: 'gallery:issue-question', required: ['question'] },
  'gallery:error': { canonical: 'gallery:issue-error', required: ['error_type'] },
  'gallery:issue-error': { canonical: 'gallery:issue-error', required: ['error_type'] },
}

const byApp = (appId: string): Schemas['ActorPair'] => ({
  actor: { kind: 'app', id: appId, display_name: 'Garden planner' },
  on_behalf_of: null,
})

function issueNode(id: string, parentId: string, tenant: string, name: string, at: string, actor = byUser()): Node {
  return {
    id,
    tenant_id: tenant,
    parent_id: parentId,
    name,
    kind: 'typed',
    type: 'issue',
    link_kind: null,
    link_target: null,
    head_version: newId(),
    owner_id: ids.ada,
    size_bytes: 0,
    revision: 1,
    trashed_at: null,
    created_at: at,
    updated_at: at,
    created_by: actor,
    updated_by: actor,
    my_role: 'manage',
    my_can_share: true,
    editors_can_share: null,
    editors_can_share_effective: true,
  }
}

function seed(): Map<string, StoredIssue> {
  const folder: Node = {
    id: issueIds.folder,
    tenant_id: ids.team,
    parent_id: appIds.site,
    name: 'Issues',
    kind: 'folder',
    type: null,
    link_kind: null,
    link_target: null,
    head_version: null,
    owner_id: ids.ada,
    size_bytes: 0,
    revision: 1,
    trashed_at: null,
    created_at: t0,
    updated_at: t0,
    created_by: byUser(),
    updated_by: byUser(),
    my_role: 'manage',
    my_can_share: true,
    editors_can_share: null,
    editors_can_share_effective: true,
  }

  const errTitle = 'TypeError: plants is undefined'
  const repTitle = 'Plant notes did not save'
  const featTitle = 'Add weekly watering schedule'

  const nErr = issueNode(issueIds.error, issueIds.folder, ids.team, errTitle, t2, byApp(appIds.app))
  const nRep = issueNode(issueIds.report, issueIds.folder, ids.team, repTitle, t1, byApp(appIds.app))
  const nFeat = issueNode(issueIds.feature, issueIds.folder, ids.team, featTitle, t0, byUser(ids.ada))

  db.nodes.push(folder, nErr, nRep, nFeat)

  const errStored: StoredIssue = {
    nodeId: issueIds.error,
    tenant: ids.team,
    content: {
      title: errTitle,
      status: 'open',
      source: 'monitoring',
      template_ref: { template_id: 'gallery:issue-error', version: '1.0.0' },
      fields: {
        error_type: 'TypeError',
        message_template: 'Cannot read properties of undefined (reading plants)',
        where: 'src/PlantList.tsx:42',
        environment: 'live',
        severity: 'high',
      },
      body: 'Triggered when opening the garden list with an empty filter.',
      assignee: null,
      links: {
        app_id: appIds.app,
        fingerprint: '3f2a9c1e5b7d4a6f8e0c2b4d6f8a0c2e',
        deployment_id: appIds.live2,
      },
      muted_until: null,
    },
    counts: {
      occurrences: 37,
      users: 12,
      first_seen_at: t0,
      last_seen_at: t2,
      first_version_id: appIds.live2,
      trend: [0, 0, 1, 2, 0, 3, 5, 4, 2, 1, 0, 2, 1, 0, 3, 4, 6, 3, 0, 0, 0, 0, 0, 0],
    },
    report: null,
    events: [
      {
        id: issueIds.event1,
        at: t2,
        deployment_id: appIds.live2,
        route: '/plants',
        browser: 'Firefox 133',
        user: { $ruum: 'pseudonym', id: 'p_8f3a91' },
        trace_id: '4bf92f3577b34da6a3ce929d0e0e4736',
        error: {
          type: 'TypeError',
          message: 'plants is undefined',
          frames: [
            { file: 'src/PlantList.tsx', line: 42, column: 18, function: 'renderPlants' },
            { file: 'src/App.tsx', line: 15, column: 9, function: 'App' },
          ],
        },
      },
      {
        id: issueIds.event2,
        at: t1,
        deployment_id: appIds.live2,
        route: '/plants',
        browser: 'Safari 18',
        user: { $ruum: 'pseudonym', id: 'p_2c71d0' },
        trace_id: '7a11c3d90012ab44890123456789abcd',
        error: {
          type: 'TypeError',
          message: 'plants is undefined',
          frames: [{ file: 'src/PlantList.tsx', line: 42, column: 18, function: 'renderPlants' }],
        },
      },
    ],
  }

  const repStored: StoredIssue = {
    nodeId: issueIds.report,
    tenant: ids.team,
    content: {
      title: repTitle,
      status: 'regressed',
      source: 'report',
      template_ref: { template_id: 'gallery:issue-bug', version: '1.0.0' },
      fields: {
        steps: '1. Open a plant\n2. Edit the watering notes\n3. Click Save',
        expected: 'The notes stay after reloading.',
        actual: 'The form clears and shows a blank card.',
        severity: 'medium',
      },
      body: 'Happens right after signing back in.',
      assignee: { kind: 'agent', id: ids.agentClaude, display_name: 'Claude Desktop' },
      links: { app_id: appIds.app },
      muted_until: null,
    },
    counts: {
      occurrences: 4,
      users: 2,
      first_seen_at: t0,
      last_seen_at: t1,
      first_version_id: appIds.live1,
      trend: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 2, 0],
    },
    report: {
      reporter: { pseudonym: { $ruum: 'pseudonym', id: 'p_2c71d0' }, email_given: true, member: false },
      route: '/plants/notes',
      browser: 'Firefox 133',
      screen: '1280x800',
      app_version: appIds.live2,
      screenshot_node_id: null,
      records: 14,
      choices: [
        { field: 'email', choice: 'pseudonymise' },
        { field: 'name', choice: 'remove' },
        { field: 'order_id', choice: 'pseudonymise' },
      ],
      raw_copy_until: new Date(Date.now() + 14 * 86_400_000).toISOString(),
    },
    events: [],
    reportTitle: repTitle,
    receiptToken: demoReceiptToken,
    refusedFields: [],
    revealRequests: [
      {
        id: issueIds.revealReq,
        fields: [{ field: 'email', state: 'pending' }],
        reason: 'We could not find which account ran into the blank card.',
        created_at: t2,
        decided_at: null,
      },
    ],
    rawValues: {
      email: ['helena@example.com'],
      order_id: ['ORD-42'],
    },
  }

  const featStored: StoredIssue = {
    nodeId: issueIds.feature,
    tenant: ids.team,
    content: {
      title: featTitle,
      status: 'closed',
      source: 'person',
      template_ref: { template_id: 'gallery:issue-feature', version: '1.0.0' },
      fields: {
        problem: 'Hard to see which beds need watering this week.',
        proposal: 'Add a simple 7-day checklist per bed.',
        who_needs_it: 'Everyone tending the garden.',
      },
      body: '',
      assignee: userRef(ids.charles),
      links: { app_id: appIds.app },
      muted_until: null,
    },
    counts: null,
    report: null,
    events: [],
  }

  return new Map([
    [errStored.nodeId, errStored],
    [repStored.nodeId, repStored],
    [featStored.nodeId, featStored],
  ])
}

const stores = new WeakMap<object, Map<string, StoredIssue>>()

function store(): Map<string, StoredIssue> {
  let s = stores.get(db)
  if (!s) {
    s = seed()
    stores.set(db, s)
  }
  return s
}

/** Test helper: direct access to one stored mock issue (to tweak fields, events, or permissions). */
export function mockIssue(id: string): StoredIssue {
  const item = store().get(id)
  if (!item) throw new Error(`no mock issue ${id}`)
  return item
}

/** Test helper: adds a stored mock issue with its node in `db.nodes`. */
export function addMockIssue(opts: {
  id?: string
  tenant?: string
  parentId: string
  role?: Schemas['Role']
  content: IssueContent
  counts?: IssueCounts | null
  report?: IssueReport | null
  events?: IssueEvent[]
  reportTitle?: string
  receiptToken?: string | null
  refusedFields?: string[]
  revealRequests?: StoredRevealRequest[]
  rawValues?: Record<string, string[]>
}): StoredIssue {
  const id = opts.id ?? newId()
  const tenant = opts.tenant ?? ids.team
  const n = issueNode(id, opts.parentId, tenant, opts.content.title, now())
  if (opts.role) n.my_role = opts.role
  db.nodes.push(n)
  const stored: StoredIssue = {
    nodeId: id,
    tenant,
    content: opts.content,
    counts: opts.counts ?? null,
    report: opts.report ?? null,
    events: opts.events ?? [],
    reportTitle: opts.reportTitle ?? opts.content.title,
    receiptToken: opts.receiptToken ?? null,
    refusedFields: opts.refusedFields ?? [],
    revealRequests: opts.revealRequests ?? [],
    rawValues: opts.rawValues ?? {},
  }
  store().set(id, stored)
  return stored
}

/** Builds `IssueReceipt` for a stored report issue (card X-2). */
function toReceiptView(stored: StoredIssue): Schemas['IssueReceipt'] {
  const report = stored.report
  const nowMs = Date.now()
  const rawCopyUntil =
    report?.raw_copy_until && Date.parse(report.raw_copy_until) > nowMs ? report.raw_copy_until : null
  const openRequests = (stored.revealRequests ?? [])
    .filter((r) => !r.decided_at)
    .map((r) => ({
      id: r.id,
      fields: r.fields.map((f) => ({ ...f })),
      reason: r.reason,
      created_at: r.created_at,
    }))
  return {
    issue_title: stored.reportTitle ?? stored.content.title,
    status: stored.content.status,
    choices: (report?.choices ?? []).map((c) => ({ ...c })),
    reveal_requests: openRequests,
    raw_copy_until: rawCopyUntil,
  }
}

function findByReceiptToken(token: string): StoredIssue {
  if (token.length < 20 || token.length > 200) {
    throw new Fail(404, 'not_found', 'Issue receipt not found.')
  }
  for (const stored of store().values()) {
    if (stored.receiptToken !== token) continue
    const node = db.nodes.find((n) => n.id === stored.nodeId && n.tenant_id === stored.tenant && !n.trashed_at)
    if (!node || !stored.report) break
    return stored
  }
  throw new Fail(404, 'not_found', 'Issue receipt not found.')
}

function isInside(nodeId: string, ancestorId: string, tenant: string): boolean {
  for (let cur = db.nodes.find((n) => n.id === nodeId && n.tenant_id === tenant); cur; cur = db.nodes.find((n) => n.id === cur!.parent_id && n.tenant_id === tenant)) {
    if (cur.id === ancestorId) return true
  }
  return false
}

function roleRank(role: Schemas['Role'] | null | undefined): number {
  switch (role) {
    case 'view':
      return 1
    case 'comment':
      return 2
    case 'edit':
      return 3
    case 'manage':
      return 4
    default:
      return 0
  }
}

function toView(stored: StoredIssue, node: Node): Issue {
  const muted = stored.content.muted_until && Date.parse(stored.content.muted_until) > Date.now() ? stored.content.muted_until : null
  const canEdit = roleRank(node.my_role) >= 3
  return {
    node,
    content: { ...stored.content, muted_until: muted },
    counts: stored.counts,
    // Report attachments require `edit` on the issue (contracts/openapi.yaml `getIssue`).
    report: canEdit ? stored.report : null,
  }
}

function parseIfMatch(header: string | null): number | null {
  if (!header) return null
  const cleaned = header.trim().replace(/^W\//, '').replace(/^"|"$/g, '')
  const n = Number(cleaned)
  if (!Number.isInteger(n)) throw new Fail(400, 'bad_request', 'If-Match must be a node revision.')
  return n
}

function resolveAssignee(id: string, tenant: string): Schemas['PrincipalRef'] {
  if (id === db.user.id) return { kind: 'user', id: db.user.id, display_name: db.user.display_name }
  const member = db.members.find((m) => m.tenant_id === tenant && m.user_id === id)
  if (member) return { kind: 'user', id: member.user_id, display_name: member.display_name }
  const agent = db.agents.find((a) => a.tenant_id === tenant && a.id === id)
  if (agent) return { kind: 'agent', id: agent.id, display_name: agent.name }
  throw new Fail(422, 'validation_failed', 'Assignee is not a user or agent of this tenant.')
}

const VALID_STATUSES = new Set<string>(['open', 'in_progress', 'closed', 'regressed'])
const VALID_SOURCES = new Set<string>(['person', 'agent', 'monitoring', 'report'])

export const issueHandlers: HttpHandler[] = [
  // Seeds the issues after appHandlers seeded Garden site and Garden planner.
  http.all('/v1/*', () => {
    store()
  }),

  // ------------------------------------------------------------------ listIssues
  route('get', '/v1/issues', ({ query, tenant }) => {
    const within = query.get('within')
    const appId = query.get('app_id')
    const status = query.get('status') as IssueStatus | null
    const source = query.get('source') as IssueSource | null
    const assignee = query.get('assignee')
    const sort = query.get('sort') ?? 'updated'
    if (status && !VALID_STATUSES.has(status)) throw new Fail(422, 'validation_failed', 'Invalid status.')
    if (source && !VALID_SOURCES.has(source)) throw new Fail(422, 'validation_failed', 'Invalid source.')

    if (within) {
      const folder = db.nodes.find((n) => n.id === within && n.tenant_id === tenant && !db.hidden.has(n.id) && !n.trashed_at)
      if (!folder) return { items: [], next_cursor: null }
    }

    const list: Issue[] = []
    for (const stored of store().values()) {
      if (stored.tenant !== tenant) continue
      const node = db.nodes.find((n) => n.id === stored.nodeId && n.tenant_id === tenant && !n.trashed_at && !db.hidden.has(n.id))
      if (!node) continue
      if (within && !isInside(node.id, within, tenant)) continue
      if (appId && stored.content.links.app_id !== appId) continue
      if (status && stored.content.status !== status) continue
      if (source && stored.content.source !== source) continue
      if (assignee && stored.content.assignee?.id !== assignee) continue
      list.push(toView(stored, node))
    }

    list.sort((a, b) => {
      if (sort === 'last_seen') {
        const la = a.counts?.last_seen_at ?? a.node.updated_at
        const lb = b.counts?.last_seen_at ?? b.node.updated_at
        return lb.localeCompare(la) || b.node.id.localeCompare(a.node.id)
      }
      if (sort === 'count') {
        return (b.counts?.occurrences ?? 0) - (a.counts?.occurrences ?? 0) || b.node.updated_at.localeCompare(a.node.updated_at)
      }
      if (sort === 'users') {
        return (b.counts?.users ?? 0) - (a.counts?.users ?? 0) || b.node.updated_at.localeCompare(a.node.updated_at)
      }
      return b.node.updated_at.localeCompare(a.node.updated_at) || b.node.id.localeCompare(a.node.id)
    })

    return page(list, query)
  }),

  // ------------------------------------------------------------------ createIssue
  route(
    'post',
    '/v1/issues',
    ({ body, tenant }) => {
      const parent = findNode(body.parent_id, tenant)
      if (parent.kind !== 'folder') throw new Fail(422, 'validation_failed', 'parent_id must be a folder.')
      const rank = roleRank(parent.my_role)
      if (rank < 2) throw new Fail(403, 'permission_denied', 'Filing an issue needs comment access on the folder.')
      if (rank < 3) {
        if (body.assignee !== undefined) throw new Fail(403, 'permission_denied', 'Commenters cannot set an assignee.')
        if (body.app_id !== undefined) throw new Fail(403, 'permission_denied', 'Commenters cannot set links.')
      }
      const title = body.title.trim()
      if (!title || title.length > 300) throw new Fail(422, 'validation_failed', 'Title must be 1 to 300 characters.')
      const tpl = REQUIRED_FIELDS[body.template_id]
      if (!tpl) throw new Fail(422, 'validation_failed', `Unknown issue template ${body.template_id}.`)
      const fields = body.fields ?? {}
      for (const req of tpl.required) {
        const v = fields[req]
        if (typeof v !== 'string' || !v.trim()) {
          throw new Fail(422, 'validation_failed', `Missing required field ${req}.`, `/fields/${req}`)
        }
      }
      const assignee = body.assignee ? resolveAssignee(body.assignee, tenant) : null
      if (body.app_id) {
        const appNode = db.nodes.find((n) => n.id === body.app_id && n.tenant_id === tenant && n.kind === 'typed' && n.type === 'webapp')
        if (!appNode) throw new Fail(422, 'validation_failed', 'app_id is not an app you can see.')
      }
      const at = now()
      const id = newId()
      const node = issueNode(id, parent.id, tenant, title.slice(0, 120), at, byUser())
      node.my_role = parent.my_role
      db.nodes.push(node)
      const stored: StoredIssue = {
        nodeId: id,
        tenant,
        content: {
          title,
          status: 'open',
          source: 'person',
          template_ref: { template_id: tpl.canonical, version: '1.0.0' },
          fields,
          body: body.body ?? '',
          assignee,
          links: body.app_id ? { app_id: body.app_id } : {},
          muted_until: null,
        },
        counts: null,
        report: null,
        events: [],
      }
      store().set(id, stored)
      return { issue: toView(stored, node), change: record('issue.created', id, tenant, { title }) }
    },
    { status: 201 },
  ),

  // ------------------------------------------------------------------ getIssue
  route('get', '/v1/issues/{node_id}', ({ params, tenant }) => {
    const node = findNode(params.node_id, tenant)
    const stored = store().get(node.id)
    if (!stored || stored.tenant !== tenant || node.trashed_at) throw new Fail(404, 'not_found', 'Issue not found.')
    return toView(stored, node)
  }),

  // ------------------------------------------------------------------ updateIssue
  route('patch', '/v1/issues/{node_id}', ({ params, body, tenant, request }) => {
    const node = findNode(params.node_id, tenant)
    const stored = store().get(node.id)
    if (!stored || stored.tenant !== tenant || node.trashed_at) throw new Fail(404, 'not_found', 'Issue not found.')
    if (roleRank(node.my_role) < 3) throw new Fail(403, 'permission_denied', 'Editing an issue needs edit access.')
    const expected = parseIfMatch(request.headers.get('If-Match'))
    if (expected !== null && expected !== node.revision) {
      throw new Fail(412, 'precondition_failed', 'The issue changed since you read it.')
    }
    if (body.status === 'regressed') {
      throw new Fail(422, 'validation_failed', 'regressed is set by the regression check, not manually.')
    }
    if (body.title !== undefined) {
      const t = body.title.trim()
      if (!t || t.length > 300) throw new Fail(422, 'validation_failed', 'Title must be 1 to 300 characters.')
      stored.content.title = t
      node.name = t.slice(0, 120)
    }
    const statusBefore = stored.content.status
    if (body.status !== undefined) stored.content.status = body.status
    if (body.body !== undefined) stored.content.body = body.body
    if (body.fields !== undefined) stored.content.fields = body.fields
    if (body.assignee !== undefined) {
      stored.content.assignee = body.assignee === null ? null : resolveAssignee(body.assignee, tenant)
    }
    if (body.muted === false) {
      stored.content.muted_until = null
    } else if (body.muted_until !== undefined) {
      const ms = Date.parse(body.muted_until)
      if (Number.isNaN(ms) || ms <= Date.now() || ms > Date.now() + 31 * 86_400_000) {
        throw new Fail(422, 'validation_failed', 'muted_until must be up to 30 days ahead.')
      }
      stored.content.muted_until = body.muted_until
    } else if (body.muted === true) {
      stored.content.muted_until = new Date(Date.now() + 7 * 86_400_000).toISOString()
    }
    node.revision += 1
    node.updated_at = now()
    node.updated_by = byUser()
    // `version.created` always; `issue.status_changed` when the status changed (contracts/openapi.yaml).
    const change =
      statusBefore !== stored.content.status
        ? record('issue.status_changed', node.id, tenant, { from: statusBefore, to: stored.content.status })
        : record('version.created', node.id, tenant, {})
    return { issue: toView(stored, node), change }
  }),

  // ------------------------------------------------------------------ listIssueEvents
  route('get', '/v1/issues/{node_id}/events', ({ params, query, tenant }) => {
    const node = findNode(params.node_id, tenant)
    const stored = store().get(node.id)
    if (!stored || stored.tenant !== tenant || node.trashed_at) throw new Fail(404, 'not_found', 'Issue not found.')
    if (roleRank(node.my_role) < 3) throw new Fail(403, 'permission_denied', 'Reading error events needs edit access.')
    const appId = stored.content.links.app_id
    if (!appId) return { items: [], next_cursor: null, content_trust: 'untrusted' as const }
    // Check app-level telemetry permission too (matches X-1 service.rs).
    let canReadApp = true
    try {
      canReadApp = Boolean(appState(appId).perms.read_telemetry)
    } catch {
      const appNode = db.nodes.find((n) => n.id === appId && n.tenant_id === tenant)
      canReadApp = Boolean(appNode && roleRank(appNode.my_role) >= 3)
    }
    if (!canReadApp) throw new Fail(403, 'permission_denied', 'Reading the error events needs edit on the issue app.')
    if (!stored.content.links.fingerprint) return { items: [], next_cursor: null, content_trust: 'untrusted' as const }
    const p = page(stored.events, query)
    return { ...p, content_trust: 'untrusted' as const }
  }),

  // ------------------------------------------------------------------ createIssueRevealRequest (X-2)
  route(
    'post',
    '/v1/issues/{node_id}/reveal-requests',
    ({ params, body, tenant }) => {
      const node = findNode(params.node_id, tenant)
      const stored = store().get(node.id)
      if (!stored || stored.tenant !== tenant || node.trashed_at) throw new Fail(404, 'not_found', 'Issue not found.')
      if (roleRank(node.my_role) < 3) throw new Fail(403, 'permission_denied', 'Asking for details needs edit access.')
      const report = stored.report
      if (!report) throw new Fail(409, 'conflict', 'This issue is not a user report.', 'not_a_report')
      const reason = body.reason.trim()
      if (!reason || reason.length > 500) throw new Fail(422, 'validation_failed', 'Reason is 1 to 500 characters.')
      if (!body.fields.length || body.fields.length > 50) {
        throw new Fail(422, 'validation_failed', 'fields must have 1 to 50 entries.')
      }
      const seen = new Set<string>()
      for (const f of body.fields) {
        if (seen.has(f)) throw new Fail(422, 'validation_failed', 'Duplicate field name.')
        seen.add(f)
        const choice = report.choices.find((c) => c.field === f)
        if (!choice) throw new Fail(422, 'validation_failed', 'Every field must be a personal field of the report.')
        if ((stored.refusedFields ?? []).includes(f)) {
          throw new Fail(409, 'conflict', 'The reporter refused one or more of these fields.', 'field_refused')
        }
        if (choice.choice === 'remove') {
          throw new Fail(409, 'conflict', 'The reporter removed one or more of these fields.', 'field_removed')
        }
        if (choice.choice === 'include') {
          throw new Fail(409, 'conflict', 'One or more of these fields are already included.', 'field_already_included')
        }
      }
      if (!report.raw_copy_until || Date.parse(report.raw_copy_until) <= Date.now()) {
        throw new Fail(409, 'conflict', 'The raw copy is gone.', 'raw_copy_gone')
      }
      const req: StoredRevealRequest = {
        id: newId(),
        fields: [...body.fields].sort().map((field) => ({ field, state: 'pending' })),
        reason,
        created_at: now(),
        decided_at: null,
      }
      stored.revealRequests = [...(stored.revealRequests ?? []), req]
      record('issue.reveal_requested', node.id, tenant, { request_id: req.id, fields: body.fields })
      return {
        id: req.id,
        issue_id: node.id,
        fields: req.fields,
        reason: req.reason,
        requested_by: byUser(),
        created_at: req.created_at,
      }
    },
    { status: 201 },
  ),

  // ------------------------------------------------------------------ resolveIssueReceipt (X-2)
  route(
    'post',
    '/v1/issue-receipts/resolve',
    ({ body }) => {
      const stored = findByReceiptToken(body.token)
      return toReceiptView(stored)
    },
    { public: true },
  ),

  // ------------------------------------------------------------------ decideIssueReveal (X-2)
  route(
    'post',
    '/v1/issue-receipts/decision',
    ({ body }) => {
      const stored = findByReceiptToken(body.token)
      const report = stored.report!
      if (!body.fields.length || body.fields.length > 50) {
        throw new Fail(422, 'validation_failed', 'fields must have 1 to 50 entries.')
      }
      const seen = new Set<string>()
      for (const d of body.fields) {
        if (seen.has(d.field)) throw new Fail(422, 'validation_failed', 'Duplicate field name.')
        seen.add(d.field)
        const existing = report.choices.find((c) => c.field === d.field)
        if (!existing) throw new Fail(422, 'validation_failed', 'Every field must be a personal field of the report.')
        if (d.choice === 'allow' && existing.choice === 'remove') {
          throw new Fail(409, 'conflict', 'This field was removed and cannot be recovered.', 'field_removed')
        }
      }
      const targetReq = body.request_id
        ? (stored.revealRequests ?? []).find((r) => r.id === body.request_id)
        : undefined
      if (body.request_id && !targetReq) {
        throw new Fail(404, 'not_found', 'Reveal request not found.')
      }
      if (targetReq) {
        for (const d of body.fields) {
          if (!targetReq.fields.some((f) => f.field === d.field)) {
            throw new Fail(422, 'validation_failed', 'Every field must belong to the named reveal request.')
          }
        }
      }
      const allowing = body.fields.some((d) => d.choice === 'allow')
      if (allowing && (!report.raw_copy_until || Date.parse(report.raw_copy_until) <= Date.now())) {
        throw new Fail(409, 'conflict', 'The raw copy is gone.', 'raw_copy_gone')
      }
      const refused = new Set(stored.refusedFields ?? [])
      for (const d of body.fields) {
        const entry = report.choices.find((c) => c.field === d.field)!
        if (d.choice === 'allow') {
          entry.choice = 'include'
          refused.delete(d.field)
          const rawVals = stored.rawValues?.[d.field] ?? [`revealed-${d.field}`]
          const prevRevealed = report.revealed ?? []
          const idx = prevRevealed.findIndex((r) => r.field === d.field)
          if (idx >= 0) prevRevealed[idx] = { field: d.field, values: rawVals }
          else prevRevealed.push({ field: d.field, values: rawVals })
          report.revealed = prevRevealed
        } else {
          refused.add(d.field)
        }
        if (targetReq) {
          const rf = targetReq.fields.find((f) => f.field === d.field)
          if (rf) rf.state = d.choice === 'allow' ? 'allowed' : 'refused'
        }
      }
      stored.refusedFields = [...refused]
      if (targetReq && targetReq.fields.every((f) => f.state !== 'pending')) {
        targetReq.decided_at = now()
      }
      return toReceiptView(stored)
    },
    { public: true },
  ),
]
