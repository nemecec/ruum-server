// The web app operations of the mock API (card UI-APPS): createApp, getApp, updateAppSettings, the
// deployments (a preview goes one step further on each read, so the steps are visible), publish and
// go back, the deployment log, app roles and their grants, and secrets (names and state). Typed by the contract like handlers.ts.
//
// The state lives next to the seed data of `db` (a new `resetDb()` starts it again), and the seed
// adds one app, "Garden planner", in the folder "Garden site" of the team space (the personal
// space stays as the file tests know it).

import { http, type HttpHandler } from 'msw'
import type { Schemas } from '../api/client'
import type { AppApiTerms, AppApproval, AppHiddenChange, AppPublishChanges, AppPublishSummary } from '../pages/apps/api'
import { REVIEW_RULES } from '../pages/apps/changes'
import { byUser, db, ids, userRef } from './db'
import { Fail, findNode, membership, newId, now, page, placeName, record, route } from './handlers'

type App = Schemas['App']
type Deployment = Schemas['AppDeployment']
type Node = Schemas['Node']

type AppState = {
  /** The app node's tenant. */
  tenant: string
  settings: Schemas['AppSettings']
  slug: string
  deployments: Deployment[]
  /** Results from the mock live database for the next publish. */
  publishMigrations?: Deployment['migrations']
  liveId: string | null
  roles: Schemas['AppRole'][]
  grants: Schemas['AppRoleGrant'][]
  /** The log records of each deployment, oldest first. */
  logs: Map<string, Schemas['AppLogRecord'][]>
  /** What the signed-in person may do; tests narrow it (a person who only uses the app). */
  perms: Schemas['AppPermissions']
  /** The stored secrets (card W-4): state only; a value the page sends is never kept. */
  secrets: Map<string, Schemas['AppSecret']>
  /** Custom domains (card W-5). */
  domains: Schemas['AppDomain'][]
  /** Whether the server's custom-domains switch is on (card W-5). */
  customDomainsEnabled: boolean
  /** Partner API keys (card B-3a); secrets are returned once and never kept here. */
  apiKeys: Schemas['AppApiKey'][]
  /** The columns that the next publish makes or changes: it needs a class for each (card PUBLISH-2). */
  newColumns: Schemas['AppApproval']['changes']['planned_columns']
  /** Agent publish approval requests (card W-3b / U-4c). */
  approvals: AppApproval[]
  /** Metric series for the last 24 hours (card O-2 / U-4c). */
  metrics: Schemas['AppMetrics']['series']
  /** Traces by trace_id (card O-2 / U-4c). */
  traces: Map<string, Schemas['AppTrace']>
  /** Telemetry fields and classes (card O-1b / U-4c). */
  telemetryFields: Schemas['TelemetryField'][]
  /** Optional hidden changes injected by tests for `getAppDeploymentChanges` (backlog S-107). */
  hiddenChanges?: AppHiddenChange[]
  /** What the watch of the last publish found, while `live` is the live deployment (card U-W3C). */
  releaseWatch?: { watch: Schemas['AppReleaseWatch']; live: string }
  /** The status of an always-on app that does not run now (card LR-5b), for a live app. */
  alwaysOn?: Pick<Schemas['AppStatus'], 'state' | 'reason' | 'message'>
}

const ALL_PERMS: Schemas['AppPermissions'] = { use: true, deploy: true, publish: true, read_telemetry: true, configure: true, share: true }

// The node IDs (site, siteIndex, siteYaml, app) are a block of their own: the database mock
// (src/mocks/databases.ts) uses 0601 and 0602 for its nodes.
export const appIds = {
  site: '0190a000-0000-7000-8000-000000000e01',
  siteIndex: '0190a000-0000-7000-8000-000000000e02',
  siteYaml: '0190a000-0000-7000-8000-000000000e03',
  app: '0190a000-0000-7000-8000-000000000e04',
  live1: '0190a000-0000-7000-8000-000000000611',
  live2: '0190a000-0000-7000-8000-000000000612',
  preview: '0190a000-0000-7000-8000-000000000613',
  version1: '0190a000-0000-7000-8000-000000000621',
  version2: '0190a000-0000-7000-8000-000000000622',
}

const t0 = '2026-11-05T12:00:00Z'
const t1 = '2026-11-06T08:30:00Z'
const t2 = '2026-11-06T09:55:00Z'

/** The stages in their order (`AppDeploymentStage.name`); `build` and `test` are skipped for a static app. */
const ORDER = ['unpack', 'validate', 'build', 'test', 'bindings', 'image', 'start', 'check'] as const

function stage(name: (typeof ORDER)[number], state: Schemas['AppDeploymentStage']['state'], at: string | null): Schemas['AppDeploymentStage'] {
  return { name, state, message: null, error: null, started_at: state === 'pending' || state === 'skipped' ? null : at, finished_at: state === 'done' ? at : null }
}

/** `iso` plus `seconds`. */
function later(iso: string, seconds: number): string {
  return new Date(Date.parse(iso) + seconds * 1000).toISOString()
}

/**
 * Every stage done, one after another from `at`: each takes 2 s with 1 s between them, so the
 * steps and their log lines have times of their own (card UX-4).
 */
function doneStages(at: string): Schemas['AppDeploymentStage'][] {
  let i = 0
  return ORDER.map((n) => {
    if (n === 'build' || n === 'test') return stage(n, 'skipped', null)
    const s = stage(n, 'done', later(at, 3 * i))
    s.finished_at = later(at, 3 * i + 2)
    i++
    return s
  })
}

function passed(routes = 3): Schemas['AppCheckResult'] {
  return { passed: true, routes, console_errors: 0, failed_requests: 0, server_errors: 0, new_issue_ids: [], details: [] }
}

function address(s: AppState, d?: { id: string; environment: string }): string {
  const space = s.tenant === ids.personal ? 'ws-7k2m9q' : 'linn'
  if (!d || d.environment === 'live') return `https://${s.slug}.${space}.ruumapps.net`
  return `https://${d.id.replace(/-/g, '').slice(-8)}--${s.slug}.${space}.ruumapps.net`
}

function deployment(app: string, p: Partial<Deployment> & Pick<Deployment, 'id' | 'environment' | 'state'>): Deployment {
  return {
    app_id: app,
    version_id: null,
    label: null,
    draft: null,
    source: {
      kind: 'folder',
      node_id: appIds.site,
      version_id: null,
      files: [
        { node_id: appIds.siteYaml, version_id: appIds.version1, path: 'app.yaml' },
        { node_id: appIds.siteIndex, version_id: appIds.version1, path: 'index.html' },
      ],
    },
    url: null,
    manifest: { runtime: 'static' },
    bindings: [],
    migrations: [],
    stages: doneStages(t0),
    check: passed(),
    created_by: byUser(),
    created_at: t0,
    published_at: null,
    ...p,
  }
}

function logLine(d: Deployment, at: string, message: string, level: Schemas['LogLevel'] = 'info'): Schemas['AppLogRecord'] {
  return { at, level, origin: 'platform', deployment_id: d.id, template: null, message, fields: {}, trace_id: null, route: null }
}

/** The lines that a step writes to the deployment log when it is done (or failed). */
const stepLines: Partial<Record<(typeof ORDER)[number], string>> = {
  unpack: 'unpacked 2 files (1.2 kB)',
  validate: 'app.yaml: runtime static',
  build: 'built the image with node 22 (npm ci, npm run build)',
  bindings: 'no bindings',
  image: 'uploaded 2 static files',
  start: 'the site answers on /',
  check: 'opened 3 pages in a headless browser: no errors',
}

function file(id: string, parent: string, name: string, type: string, size: number): Node {
  return {
    id,
    tenant_id: ids.team,
    parent_id: parent,
    name,
    kind: 'file',
    type,
    link_kind: null,
    link_target: null,
    head_version: newId(),
    owner_id: ids.ada,
    size_bytes: size,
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
}

/** Who wrote the app.yaml of a deployment, as the server's `manifest_by_person` (card APP-1). */
function manifestByPerson(d: Deployment): boolean {
  const src = d.source
  const yaml = src.kind === 'folder' ? src.files?.find((f) => f.path === 'app.yaml') : undefined
  const node = src.kind === 'file' ? src.node_id : yaml?.node_id
  let version = src.kind === 'file' ? src.version_id : (yaml?.version_id ?? null)
  for (let i = 0; i < 16 && node && version; i++) {
    const v = db.versions.find((x) => x.id === version && x.node_id === node)
    if (!v || v.actor.kind !== 'user' || v.on_behalf_of !== null) return false
    if (!v.restored_from) return true
    version = v.restored_from
  }
  return false
}

/** The seed: the folder "Garden site" with its files, and the app "Garden planner" in it. */
function seed(): Map<string, AppState> {
  const folder: Node = { ...file(appIds.site, ids.teamRoot, 'Garden site', '', 0), kind: 'folder', type: null, head_version: null }
  const appNode: Node = { ...file(appIds.app, appIds.site, 'Garden planner', 'webapp', 0), kind: 'typed', head_version: appIds.version2, updated_at: t1 }
  db.nodes.push(
    folder,
    { ...file(appIds.siteYaml, appIds.site, 'app.yaml', 'application/yaml', 16), head_version: appIds.version1 },
    file(appIds.siteIndex, appIds.site, 'index.html', 'text/html', 1200),
    appNode,
  )
  // The version of app.yaml that the deployments packed: Ada wrote it (card APP-1 reads the writer).
  db.versions.push({
    id: appIds.version1,
    tenant_id: ids.team,
    node_id: appIds.siteYaml,
    size_bytes: 16,
    content_hash: `sha256:${'0'.repeat(52)}${appIds.version1.slice(-12)}`,
    content_type: 'application/yaml',
    restored_from: null,
    label: null,
    actor: userRef(),
    on_behalf_of: null,
    created_at: t0,
  })
  const app = appIds.app
  const s: AppState = {
    tenant: ids.team,
    settings: { access: 'platform', public_role: null, telemetry_mode: 'privacy', raw_copy_days: 0, report_widget: { enabled: true, position: 'bottom_right' }, auto_rollback: { enabled: true, error_rate_factor: 3 } },
    slug: 'garden-planner',
    deployments: [],
    liveId: appIds.live2,
    roles: [
      { name: 'member', description: 'Can log hours.', default: true, grants_roles: false, active: true, holders: 0 },
      { name: 'approver', description: 'Can approve hours.', default: false, grants_roles: false, active: true, holders: 1 },
    ],
    grants: [
      {
        id: '0190a000-0000-7000-8000-000000000631',
        app_id: app,
        role: 'approver',
        grantee: { type: 'user', id: ids.charles, display_name: 'Charles Babbage' },
        granted_by: byUser(),
        created_at: t1,
      },
    ],
    logs: new Map(),
    perms: { ...ALL_PERMS },
    secrets: new Map(),
    domains: [],
    customDomainsEnabled: true,
    apiKeys: [],
    newColumns: [],
    approvals: [],
    metrics: [
      {
        name: 'requests',
        unit: 'count',
        points: [
          ['2026-11-06T08:00:00Z', 420],
          ['2026-11-06T09:00:00Z', 820],
        ],
      },
      {
        name: 'errors',
        unit: 'ratio',
        points: [
          ['2026-11-06T08:00:00Z', 0.002],
          ['2026-11-06T09:00:00Z', 0.006],
        ],
      },
      {
        name: 'latency_p95',
        unit: 'ms',
        points: [
          ['2026-11-06T08:00:00Z', 280],
          ['2026-11-06T09:00:00Z', 320],
        ],
      },
    ],
    traces: new Map(),
    telemetryFields: [
      { field: 'email', kind: 'log_field', class: 'personal', confirmed: true, suggested_class: 'personal', suggestion_reason: 'looks like an email', first_seen_at: t1 },
      { field: 'order_id', kind: 'log_field', class: 'normal', confirmed: true, suggested_class: 'normal', suggestion_reason: null, first_seen_at: t1 },
    ],
  }
  const liveManifest = {
    runtime: 'static',
    roles: {
      member: { description: 'Can log hours.', default: true },
      approver: { description: 'Can approve hours.' },
    },
  }
  const preview = deployment(app, { id: appIds.preview, environment: 'preview', state: 'ready', label: 'Sortable plant list', created_at: t2, stages: doneStages(t2), manifest: structuredClone(liveManifest) })
  const live2 = deployment(app, { id: appIds.live2, environment: 'live', state: 'live', version_id: appIds.version2, label: 'Plant list', created_at: t1, published_at: t1, stages: doneStages(t1), manifest: structuredClone(liveManifest) })
  const live1 = deployment(app, { id: appIds.live1, environment: 'live', state: 'superseded', version_id: appIds.version1, label: 'First page', published_at: t0, manifest: structuredClone(liveManifest) })
  s.deployments = [preview, live2, live1]
  for (const d of s.deployments) {
    d.url = address(s, d)
    s.logs.set(d.id, logsOf(d, d.created_at))
  }
  return new Map([[app, s]])
}

/** The log lines of the done stages of `d`, each at the time its stage finished (else `at`). */
function logsOf(d: Deployment, at: string): Schemas['AppLogRecord'][] {
  return d.stages
    .filter((x) => x.state === 'done' && stepLines[x.name as (typeof ORDER)[number]])
    .map((x) => logLine(d, x.finished_at ?? at, stepLines[x.name as (typeof ORDER)[number]]!))
}

const states = new WeakMap<object, Map<string, AppState>>()

/** A former app address of a space (card ADDR-1): the deleted app's name and the "moved" target. */
type Former = { name: string; movedTo: string | null }

/** The former addresses of each space, by slug (next to the seed data of `db`). */
const formers = new WeakMap<object, Map<string, Map<string, Former>>>()

/** The former addresses of `tenant`; tests add one with `addFormerAddress`. */
function formerOf(tenant: string): Map<string, Former> {
  let all = formers.get(db)
  if (!all) {
    all = new Map()
    formers.set(db, all)
  }
  let m = all.get(tenant)
  if (!m) {
    m = new Map()
    all.set(tenant, m)
  }
  return m
}

/** Test setup: a deleted app of `tenant` had the address `slug`. */
export function addFormerAddress(tenant: string, slug: string, name: string, movedTo: string | null = null) {
  formerOf(tenant).set(slug, { name, movedTo })
}

/** How a mock preview fails: the step, and its message and error as ruum-core writes them. */
type MockFailure = { step: (typeof ORDER)[number]; message: string; error: Schemas['AppStageError']; log: string }

/**
 * The failing previews of the mock, by a file in their folder (card P-142; the error shapes of
 * ruum-core `apps/deployments/stages.rs` and `node22.rs`): `crash.js` ends the start step (the
 * server process exits, `crashed`), `busy.build` the build step of a node22 app (no free build
 * slot, `build_unavailable`), `mystery.fail` the start step with a code the web UI does not know.
 */
const mockFailures: Record<string, MockFailure> = {
  'crash.js': {
    step: 'start',
    message: 'the server ended before it was healthy (Exited, code Some(1))',
    error: { code: 'internal', hint: null, details: { exit_code: 1 } },
    log: 'the app exited with code 1',
  },
  'busy.build': {
    step: 'build',
    message: 'the builder is unavailable: no free build slot within 60 s',
    error: { code: 'internal', hint: 'try again in a few minutes', details: { runtime_error: 'runtime_unavailable' } },
    log: 'no free build slot within 60 s',
  },
  'mystery.fail': {
    step: 'start',
    message: 'the start was refused',
    error: { code: 'brand_new_code' as Schemas['ErrorCode'], hint: null, details: {} },
    log: 'the start was refused',
  },
}

/** The previews that fail in the mock, and how. */
const failing = new WeakMap<Deployment, MockFailure>()

/**
 * A folder with this file waits for a free build slot of the space first (card LIM-1): its step
 * `build` stays `pending` with the server's waiting error for this many steps, then builds.
 */
const QUEUED_BUILD_FILE = 'queued.build'
const QUEUED_BUILD_STEPS = 3

/** The previews that wait for a build slot in the mock, and for how many more steps. */
const queued = new WeakMap<Deployment, number>()

/** The apps of the current seed copy (a `resetDb()` makes a new one). */
function apps(): Map<string, AppState> {
  let m = states.get(db)
  if (!m) {
    m = seed()
    states.set(db, m)
  }
  return m
}

/** The mock state of an app, for tests that change it (permissions, roles, app.yaml of a deployment). */
export function appState(id: string): AppState {
  const s = apps().get(id)
  if (!s) throw new Error(`no mock app ${id}`)
  return s
}

/** The classes that the server takes for a field (`confirmable` in the core's telemetry/query.rs), with one name of its deny-list. */
function confirmableClasses(field: string, kind: Schemas['TelemetryFieldKind']): Schemas['DataClass'][] {
  const denied = field === 'password'
  if (kind === 'metric_label') return denied ? [] : ['normal']
  return denied ? ['secret'] : ['normal', 'personal', 'secret']
}

/** Test setup: adds an agent publish approval request to `appId` and returns it. */
export function addMockAppApproval(
  appId: string,
  partial: Partial<AppApproval> = {},
): AppApproval {
  const s = appState(appId)
  const id = partial.id ?? newId()
  const at = now()
  const expires = new Date(Date.parse(at) + 24 * 3600_000 - 3 * 60_000).toISOString()
  const approval: AppApproval = {
    id,
    app_id: appId,
    deployment_id: appIds.preview,
    status: 'pending',
    changes: {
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
    },
    requested_by: {
      actor: { kind: 'agent', id: ids.agentClaude, display_name: 'Claude Code' },
      on_behalf_of: ids.ada,
      on_behalf_of_display_name: 'Ada Lovelace',
    },
    decided_by: null,
    decided_at: null,
    comment: null,
    review_url: `https://ruum.localhost/t/${s.tenant}/apps/${appId}/approvals/${id}`,
    expires_at: expires,
    created_at: at,
    ...partial,
  }
  s.approvals.unshift(approval)
  return approval
}

function blankSecret(name: string, kind: Schemas['AppSecret']['kind']): Schemas['AppSecret'] {
  return { name, kind, set: kind === 'generated', preview: false, rotate_days: null, set_at: null, rotated_at: null }
}

/** The secrets of the live manifest, with their stored state, and stored ones with a value. */
function secretList(s: AppState): Schemas['AppSecret'][] {
  const live = s.deployments.find((d) => d.id === s.liveId)
  const declared = new Map<string, Schemas['AppSecret']['kind']>()
  const m = (live?.manifest as { secrets?: unknown } | undefined)?.secrets
  if (Array.isArray(m)) for (const n of m) if (typeof n === 'string') declared.set(n, 'entered')
  if (m && typeof m === 'object' && !Array.isArray(m)) {
    for (const [n, v] of Object.entries(m as Record<string, unknown>)) declared.set(n, v && typeof v === 'object' && 'generate' in v ? 'generated' : 'entered')
  }
  const out = new Map<string, Schemas['AppSecret']>()
  for (const [n, kind] of declared) out.set(n, s.secrets.get(n) ?? blankSecret(n, kind))
  for (const [n, v] of s.secrets) if (v.set && !out.has(n)) out.set(n, v)
  return [...out.values()].sort((a, b) => a.name.localeCompare(b.name))
}

function findApp(id: string, tenant: string): { node: Node; s: AppState } {
  const s = apps().get(id)
  if (!s || s.tenant !== tenant) throw new Fail(404, 'not_found', 'App not found.')
  const node = findNode(id, tenant)
  return { node, s }
}

/**
 * How long each step takes in the browser mock (0: one step per read). UX checks set it with
 * `?mockStepMs=1500` on the first page load (mocks/browser.ts), so a running step stays on screen.
 * Off in tests.
 */
let stepMs = 0
export function setMockStepMs(ms: number): void {
  stepMs = ms
}
const lastStep = new WeakMap<Deployment, number>()

/** A running deployment goes one step further on each read, so the UI shows each step. */
function advance(s: AppState) {
  for (const d of s.deployments) {
    if (d.state !== 'running' && d.state !== 'pending') continue
    if (stepMs) {
      const last = lastStep.get(d)
      if (last !== undefined && Date.now() - last < stepMs) continue
      lastStep.set(d, Date.now())
    }
    d.state = 'running'
    const next = d.stages.find((x) => x.state === 'running' || x.state === 'pending')
    if (!next) continue
    const at = now()
    // No build slot of the space is free yet (card LIM-1), as ruum-core `wait_build_slot` writes it.
    const waits = queued.get(d)
    if (waits !== undefined && next.name === 'build' && next.state === 'pending') {
      if (waits > 0) {
        queued.set(d, waits - 1)
        next.message = 'this space runs 1 build(s) at a time; this one waits for a free build slot'
        next.error = { code: 'workspace_limit_reached', hint: 'builds', details: { limit: 1, waiting: true } }
        continue
      }
      queued.delete(d)
      next.message = null
      next.error = null
    }
    if (next.state === 'pending') {
      next.state = 'running'
      next.started_at = at
      continue
    }
    const failure = failing.get(d)
    if (failure && next.name === failure.step) {
      next.state = 'failed'
      next.finished_at = at
      next.message = failure.message
      next.error = structuredClone(failure.error)
      // The steps after it are skipped, as ruum-core `run_stages` writes them.
      for (const x of d.stages) if (x.state === 'pending') x.state = 'skipped'
      d.state = 'failed'
      s.logs.get(d.id)!.push(logLine(d, at, failure.log, 'error'))
      continue
    }
    next.state = 'done'
    next.finished_at = at
    const line = stepLines[next.name as (typeof ORDER)[number]]
    if (line) s.logs.get(d.id)!.push(logLine(d, at, line))
    // With slow steps, the next step starts at once, as on the server.
    const following = stepMs ? d.stages.find((x) => x.state === 'pending') : undefined
    if (following) {
      following.state = 'running'
      following.started_at = at
    }
    if (!d.stages.some((x) => x.state === 'pending' || x.state === 'running')) {
      d.state = 'ready'
      d.url = address(s, d)
      d.check = passed()
    }
  }
}

/** Effective `manage_roles` of the mock app (backlog P-133). */
function mockCanManageRoles(s: AppState): boolean {
  if (s.perms.manage_roles !== undefined) return s.perms.manage_roles
  if (s.perms.share) return true
  const member = db.tenants.find((t) => t.tenant.id === s.tenant)?.role !== 'guest'
  const granting = new Set(s.roles.filter((r) => r.active && r.grants_roles).map((r) => r.name))
  return s.grants.some(
    (g) => granting.has(g.role) && ((g.grantee.type === 'user' && g.grantee.id === db.user.id) || (g.grantee.type === 'tenant_members' && member)),
  )
}

function withoutClosedNames(run: Deployment['migrations'][number]) {
  const result = { ...run }
  delete result.closed_to_public
  return result
}

function deploymentView(d: Deployment, s: AppState): Deployment {
  return s.perms.deploy
    ? d
    : {
        ...d,
        source: { kind: d.source.kind, node_id: null, version_id: null },
        migrations: d.migrations.map(withoutClosedNames),
      }
}

function view(node: Node, s: AppState): App {
  const live = s.deployments.find((d) => d.id === s.liveId) ?? null
  const updating = s.deployments.some((d) => d.environment === 'live' && d.state === 'running')
  const state: Schemas['AppState'] = updating ? 'updating' : live ? 'ready' : 'provisioning'
  const watch = s.releaseWatch
  return {
    node,
    settings: s.settings,
    slug: s.slug,
    url: address(s),
    status: {
      state,
      reason: live ? null : 'no_deployment',
      message: null,
      ...(state === 'ready' ? s.alwaysOn : undefined),
      at: live?.published_at ?? node.created_at,
    },
    live_deployment: live && deploymentView(live, s),
    previews: s.deployments.filter((d) => d.environment === 'preview' && d.state === 'ready').map((d) => deploymentView(d, s)),
    release_watch: s.perms.deploy && watch && watch.live === s.liveId ? watch.watch : null,
    my_permissions: { ...s.perms, manage_roles: mockCanManageRoles(s) },
  }
}

function slugOf(name: string): string {
  // i18n-ignore: a DNS label, never shown as text
  const s = name.normalize('NFKD').toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 53)
  return s.length >= 2 ? s : `app-${s || 'x'}`
}

function childrenOf(folder: string, tenant: string): Node[] {
  return db.nodes.filter((n) => n.tenant_id === tenant && n.parent_id === folder && !n.trashed_at)
}

/** A copy of `from` that goes live: a new version of the app node (publish or go back). */
function goLive(node: Node, s: AppState, from: Deployment): Deployment {
  const at = now()
  for (const d of s.deployments) if (d.id === s.liveId) d.state = 'superseded'
  const version = newId()
  const live: Deployment = {
    ...structuredClone(from),
    id: newId(),
    environment: 'live',
    state: 'live',
    version_id: version,
    // A release runs its stages at once, as ruum-core `stages::release` writes them.
    stages: ORDER.map((n) => stage(n, n === 'build' || n === 'test' ? 'skipped' : 'done', at)),
    created_by: byUser(),
    created_at: at,
    published_at: at,
  }
  live.migrations = (from.environment === 'preview' && s.publishMigrations) || from.migrations.map(withoutClosedNames)
  delete s.publishMigrations
  live.url = address(s, live)
  s.deployments.unshift(live)
  s.logs.set(live.id, [logLine(live, at, 'switched the address to this version')])
  s.liveId = live.id
  node.head_version = version
  node.revision += 1
  node.updated_at = at
  return live
}

/** Deterministic FNV-style hash formatted like server `blake3:<hex>` for mock `summary_hash`. */
function mockSummaryHash(input: unknown): string {
  const s = JSON.stringify(input)
  let h1 = 0x811c9dc5
  let h2 = 0x01000193
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i)
    h1 = Math.imul(h1 ^ c, 0x01000193) >>> 0
    h2 = Math.imul(h2 ^ (c + i), 0x85ebca6b) >>> 0
  }
  return `blake3:${h1.toString(16).padStart(8, '0')}${h2.toString(16).padStart(8, '0')}`
}

/** A rollback to `d` crosses a later live version that ran migrations: it needs `force`. */
function crossesMigration(s: AppState, d: Deployment): boolean {
  return (
    d.environment === 'live' &&
    d.id !== s.liveId &&
    s.deployments.some((x) => x.environment === 'live' && x.created_at > d.created_at && x.migrations.some((m) => m.status === 'applied'))
  )
}

type MockObj = Record<string, unknown>

function isMockObj(v: unknown): v is MockObj {
  return Boolean(v) && typeof v === 'object' && !Array.isArray(v)
}

function mockEntries(v: unknown): [string, MockObj][] {
  return isMockObj(v) ? Object.entries(v).filter((e): e is [string, MockObj] => isMockObj(e[1])) : []
}

function mockSame(a: unknown, b: unknown): boolean {
  const norm = (v: unknown): unknown =>
    Array.isArray(v) ? v.map(norm) : isMockObj(v) ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, norm(v[k])])) : v
  return JSON.stringify(norm(a)) === JSON.stringify(norm(b))
}

function mockSecretNames(v: unknown): string[] {
  if (Array.isArray(v)) return v.filter((x): x is string => typeof x === 'string').sort()
  return isMockObj(v) ? Object.keys(v).sort() : []
}

function mockEnteredSecretNames(v: unknown): string[] {
  if (Array.isArray(v)) return v.filter((x): x is string => typeof x === 'string').sort()
  if (!isMockObj(v)) return []
  return Object.entries(v)
    .filter(([, spec]) => !(isMockObj(spec) && 'generate' in spec))
    .map(([name]) => name)
    .sort()
}

function mockApiTerms(spec: MockObj): AppApiTerms {
  const visibility: 'internal' | 'external' = spec.visibility === 'external' ? 'external' : 'internal'
  const scopes = Array.isArray(spec.scopes) ? [...new Set(spec.scopes.filter((x): x is string => typeof x === 'string'))].sort() : []
  const preview = Array.isArray(spec.preview_scopes) ? [...new Set(spec.preview_scopes.filter((x): x is string => typeof x === 'string'))].sort() : []
  const audience =
    visibility === 'external'
      ? Array.isArray(spec.audience)
        ? [...new Set(spec.audience.filter((x): x is AppApiTerms['audience'][number] => typeof x === 'string'))].sort()
        : (['users'] as const)
      : []
  return {
    visibility,
    protocol: spec.protocol === 'events' ? 'events' : 'http',
    audience: [...audience],
    scopes,
    preview_scopes: preview,
    granted_by: typeof spec.granted_by === 'string' ? spec.granted_by : null,
  }
}

function mockEgressOf(m: MockObj | null): Schemas['AppEgressReach'] | null {
  if (!m || m.runtime === 'static') return null
  const allow = isMockObj(m.egress) && Array.isArray(m.egress.allow) ? m.egress.allow : null
  return allow ? { any: false, hosts: [...new Set(allow.map(String))].sort() } : { any: true, hosts: [] }
}

/** Computes the server-side `AppPublishSummary` in the mock API (backlog S-107). */
function computeMockPublishSummary(s: AppState, d: Deployment, tenant: string): AppPublishSummary {
  if (!d.manifest) {
    throw new Fail(409, 'conflict', 'this deployment has no app.yaml yet', 'manifest_not_ready')
  }
  const live = s.deployments.find((x) => x.id === s.liveId) ?? null
  const nowM = d.manifest as MockObj
  const liveM = (live?.manifest ?? null) as MockObj | null
  const release_kind: AppPublishSummary['release_kind'] =
    d.id === s.liveId ? 'live' : d.environment === 'preview' ? 'publish' : 'rollback'

  // Bindings
  const oldB = new Map(mockEntries(liveM?.bindings))
  const newB = new Map(mockEntries(nowM.bindings))
  const bindings_added: Schemas['AppBinding'][] = []
  const bindings_removed: string[] = []
  const bindings_removed_details: NonNullable<AppPublishChanges['bindings_removed_details']> = []
  for (const [name, spec] of newB) {
    const old = oldB.get(name)
    const nextRow = d.bindings.find((b) => b.name === name)
    const liveRow = live?.bindings.find((b) => b.name === name)
    const sameSpec = old && mockSame(old, spec) && (!nextRow || !liveRow || nextRow.target_node_id === liveRow.target_node_id)
    if (sameSpec) continue
    const target_name = nextRow?.target_name ?? (typeof spec.node === 'string' ? spec.node : name)
    const isApi = typeof spec.api === 'string'
    bindings_added.push({
      name,
      kind: isApi ? 'api' : 'node',
      target_node_id: nextRow?.target_node_id ?? ids.teamRoot,
      target_name,
      role: isApi ? null : spec.role === 'edit' ? 'edit' : 'view',
      api: isApi ? (spec.api as string) : null,
      scopes: isApi && Array.isArray(spec.scopes) ? spec.scopes.map(String) : [],
      granted_by: byUser(),
    })
    if (old) bindings_removed.push(name)
  }
  for (const [name, spec] of oldB) {
    if (newB.has(name)) continue
    const liveRow = live?.bindings.find((b) => b.name === name)
    const target_name = liveRow?.target_name ?? (typeof spec.node === 'string' ? spec.node : name)
    const isApi = typeof spec.api === 'string'
    bindings_removed.push(name)
    bindings_removed_details.push({
      name,
      kind: isApi ? 'api' : 'node',
      target_node_id: liveRow?.target_node_id ?? ids.teamRoot,
      target_name,
      role: isApi ? null : spec.role === 'edit' ? 'edit' : 'view',
      api: isApi ? (spec.api as string) : null,
      scopes: isApi && Array.isArray(spec.scopes) ? spec.scopes.map(String) : [],
    })
  }
  bindings_removed.sort()

  // Roles
  const oldRoles = new Map(mockEntries(liveM?.roles))
  const newRoles = new Map(mockEntries(nowM.roles))
  const roles_added = [...newRoles.keys()].filter((r) => !oldRoles.has(r))
  const roles_removed = [...oldRoles.keys()].filter((r) => !newRoles.has(r))
  const roles_changed: NonNullable<AppPublishChanges['roles_changed']> = []
  for (const [role, spec] of newRoles) {
    const old = oldRoles.get(role)
    const wasD = old?.default === true
    const nowD = spec.default === true
    const wasG = old?.grants_roles === true
    const nowG = spec.grants_roles === true
    if (wasD !== nowD || wasG !== nowG) {
      roles_changed.push({ role, default: { from: wasD, to: nowD }, grants_roles: { from: wasG, to: nowG } })
    }
  }

  // Runtime
  const runtime =
    liveM && typeof nowM.runtime === 'string' && typeof liveM.runtime === 'string' && nowM.runtime !== liveM.runtime
      ? { from: liveM.runtime, to: nowM.runtime }
      : null

  // Source folder
  const newFolder = d.source.kind === 'folder' ? d.source.node_id : null
  const liveFolder = live?.source.kind === 'folder' ? live.source.node_id : null
  const source = newFolder && liveFolder && newFolder !== liveFolder && live?.id !== d.id ? { from: liveFolder, to: newFolder } : null

  // Egress
  const fromEgress = mockEgressOf(liveM)
  const toEgress = mockEgressOf(nowM)
  const egress = toEgress && !mockSame(fromEgress, toEgress) ? { from: fromEgress, to: toEgress } : null

  // Jobs
  const oldJobs = new Map(mockEntries(liveM?.jobs))
  const newJobs = new Map(mockEntries(nowM.jobs))
  const jobs_changed: NonNullable<AppPublishChanges['jobs_changed']> = []
  for (const job of [...new Set([...oldJobs.keys(), ...newJobs.keys()])].sort()) {
    const toTerms = (j: MockObj | undefined) =>
      j
        ? {
            schedule: String(j.schedule),
            path: String(j.path),
            timeout_seconds: typeof j.timeout_seconds === 'number' ? j.timeout_seconds : 60,
          }
        : null
    const from = toTerms(oldJobs.get(job))
    const to = toTerms(newJobs.get(job))
    if (!mockSame(from, to)) jobs_changed.push({ job, from, to })
  }

  // Offered APIs
  const oldApis = new Map(mockEntries(liveM?.apis).map(([k, v]) => [k, mockApiTerms(v)] as const))
  const newApis = new Map(mockEntries(nowM.apis).map(([k, v]) => [k, mockApiTerms(v)] as const))
  const apis_changed: NonNullable<AppPublishChanges['apis_changed']> = []
  for (const api of [...new Set([...oldApis.keys(), ...newApis.keys()])].sort()) {
    const from = oldApis.get(api) ?? null
    const to = newApis.get(api) ?? null
    if (!mockSame(from, to)) apis_changed.push({ api, from, to })
  }

  // Secrets
  const oldSecrets = new Set(mockSecretNames(liveM?.secrets))
  const newSecrets = new Set(mockSecretNames(nowM.secrets))
  const secrets_added = [...newSecrets].filter((n) => !oldSecrets.has(n)).sort()
  const secrets_removed = [...oldSecrets].filter((n) => !newSecrets.has(n)).sort()
  const storedSecrets = secretList(s)
  const secrets_missing = mockEnteredSecretNames(nowM.secrets).filter((n) => {
    const row = storedSecrets.find((x) => x.name === n)
    return !row || (row.kind === 'entered' && !row.set)
  })

  // Migrations
  const liveRan = new Set((live?.migrations ?? []).map((m) => `${m.binding}/${m.database_id}/${m.name}`))
  const migrations =
    release_kind === 'publish'
      ? d.migrations.filter((m) => !liveRan.has(`${m.binding}/${m.database_id}/${m.name}`)).map((m) => ({ ...m, status: 'pending' as const }))
      : []

  // Public access (exact same rules as server `compute_public_access` / `apply_manifest_access`)
  const first_publish = s.liveId === null
  const app_is_public = s.settings.access === 'public'
  const manifest_asks_public = nowM.access === 'public'
  const manifestPublicRole =
    typeof nowM.public_role === 'string' && newRoles.has(nowM.public_role) ? nowM.public_role : null
  const byPerson = d.created_by.actor.kind === 'user' && d.created_by.on_behalf_of === null && manifestByPerson(d)
  const m = membership(tenant)
  const isAdmin = m.role === 'owner' || m.role === 'admin'
  const approved = Boolean(m.tenant.app_approval?.public_apps)
  let opens_public = false
  let blocked_reason: NonNullable<AppPublishChanges['public_access']>['blocked_reason'] = null
  if (first_publish && !app_is_public && manifest_asks_public) {
    if (!byPerson) blocked_reason = 'by_agent'
    else if (!s.perms.configure) blocked_reason = 'no_manage'
    else if (!isAdmin) blocked_reason = 'not_admin'
    else if (!approved) blocked_reason = 'not_approved'
    else opens_public = true
  }
  const storedRole = s.settings.public_role ?? null
  let public_role: string | null = null
  let public_role_added: string | null = null
  if (storedRole) {
    public_role = newRoles.has(storedRole) ? storedRole : null
  } else if (first_publish && manifestPublicRole) {
    const accessBlocked = !app_is_public && manifest_asks_public && !opens_public
    if (byPerson && s.perms.configure && !accessBlocked) {
      public_role = manifestPublicRole
      public_role_added = manifestPublicRole
    }
  }

  const changes: AppPublishChanges = {
    bindings_added,
    bindings_removed,
    bindings_removed_details,
    roles_added,
    roles_removed,
    roles_changed,
    runtime,
    source,
    egress,
    jobs_changed,
    apis_changed,
    secrets_added,
    secrets_removed,
    secrets_missing,
    migrations,
    planned_columns: [],
    unconfirmed_telemetry_fields: s.telemetryFields.filter((f) => !f.confirmed).length,
    unconfirmed_columns: 0,
    public_access: {
      first_publish,
      app_is_public,
      manifest_asks_public,
      opens_public,
      blocked_reason,
      public_role,
      public_role_added,
    },
    force_required: crossesMigration(s, d),
    hidden: s.hiddenChanges ?? [],
  }

  const summary_hash = mockSummaryHash({
    deployment_id: d.id,
    live_deployment_id: s.liveId,
    release_kind,
    settings: s.settings,
    secrets_missing,
    changes,
  })
  return {
    deployment_id: d.id,
    live_deployment_id: s.liveId,
    release_kind,
    summary_hash,
    changes,
  }
}

export const appHandlers: HttpHandler[] = [
  // Seeds the apps before any call, so Files lists the app node too; then the next handler answers.
  http.all('/v1/*', () => {
    apps()
  }),
  route(
    'post',
    '/v1/apps',
    ({ body, tenant }) => {
      const parent = findNode(body.parent_id, tenant)
      if (parent.kind !== 'folder') throw new Fail(422, 'validation_failed', 'The parent is not a folder.')
      if (body.settings?.access === 'public' && !membership(tenant).tenant.app_approval?.public_apps) {
        throw new Fail(403, 'permission_denied', 'Public apps are not approved for this tenant.', 'public_apps_not_allowed')
      }
      if (body.settings?.public_role != null) {
        throw new Fail(422, 'validation_failed', `${body.settings.public_role} is not a role of the live release of this app`, '/settings/public_role')
      }
      const name = placeName(parent.id, body.name, tenant, body.on_conflict)
      // The name's own address belonged to a deleted app of this space (card ADDR-1).
      const former = formerOf(tenant).get(slugOf(name))
      if (former && !body.reuse_retired_address) {
        throw new Fail(409, 'conflict', 'this address was used before by a deleted app of this space', 'slug_retired', {
          slug: slugOf(name),
          used_by_name: former.name,
        })
      }
      if (former) formerOf(tenant).delete(slugOf(name))
      const at = now()
      const node: Node = {
        ...parent,
        id: newId(),
        parent_id: parent.id,
        name,
        kind: 'typed',
        type: 'webapp',
        head_version: null,
        size_bytes: 0,
        revision: 1,
        created_at: at,
        updated_at: at,
        created_by: byUser(),
        updated_by: byUser(),
        my_role: 'manage',
        my_can_share: true,
      }
      db.nodes.push(node)
      const s: AppState = {
        tenant,
        settings: { access: 'platform', public_role: null, telemetry_mode: 'privacy', raw_copy_days: 0, report_widget: { enabled: true, position: 'bottom_right' }, auto_rollback: { enabled: true, error_rate_factor: 3 }, ...body.settings },
        slug: slugOf(name),
        deployments: [],
        liveId: null,
        roles: [],
        grants: [],
        logs: new Map(),
        perms: { ...ALL_PERMS },
        secrets: new Map(),
        domains: [],
        customDomainsEnabled: true,
        apiKeys: [],
        newColumns: [],
        approvals: [],
        metrics: [],
        traces: new Map(),
        telemetryFields: [],
      }
      apps().set(node.id, s)
      return { app: view(node, s), change: record('node.created', node.id, tenant, { name }) }
    },
    { status: 202 },
  ),
  route('get', '/v1/app-addresses', ({ tenant }) => {
    const space = tenant === ids.personal ? 'ws-7k2m9q' : 'linn'
    const url = (slug: string) => `https://${slug}.${space}.ruumapps.net`
    const items = [...formerOf(tenant).entries()]
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([slug, f]) => {
        const target = f.movedTo ? apps().get(f.movedTo) : undefined
        return {
          slug,
          url: url(slug),
          used_by_name: f.name,
          moved_to: f.movedTo && target ? { app_id: f.movedTo, url: url(target.slug) } : null,
        }
      })
    return { items, next_cursor: null }
  }),
  route('put', '/v1/apps/{node_id}/moved-from', ({ params, body, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    const m = formerOf(tenant)
    const add = body.add ?? []
    const remove = body.remove ?? []
    add.forEach((slug, i) => {
      const f = m.get(slug)
      if (!f) throw new Fail(422, 'validation_failed', 'this is not a former app address of this space', `/add/${i}`)
      if (f.movedTo && f.movedTo !== params.node_id) throw new Fail(409, 'conflict', 'the former address shows a moved page for another app', 'moved_elsewhere')
    })
    for (const slug of remove) {
      const f = m.get(slug)
      if (f?.movedTo === params.node_id) f.movedTo = null
    }
    for (const slug of add) m.get(slug)!.movedTo = params.node_id
    const space = s.tenant === ids.personal ? 'ws-7k2m9q' : 'linn'
    const mine = [...m.entries()].filter(([, f]) => f.movedTo === params.node_id).map(([slug]) => slug).sort()
    return { app_id: params.node_id, moved_from: mine.map((slug) => ({ slug, url: `https://${slug}.${space}.ruumapps.net` })) }
  }),
  route('get', '/v1/apps/{node_id}', ({ params, tenant }) => {
    const { node, s } = findApp(params.node_id, tenant)
    advance(s)
    return view(node, s)
  }),
  route('patch', '/v1/apps/{node_id}/settings', ({ params, body, tenant }) => {
    const { node, s } = findApp(params.node_id, tenant)
    if (body.access === 'public' && !membership(tenant).tenant.app_approval?.public_apps) {
      throw new Fail(403, 'permission_denied', 'Public apps need the approval of a Ruum platform admin for this tenant.', 'public_apps_not_allowed')
    }
    if (body.public_role !== undefined && body.public_role !== null) {
      const live = s.deployments.find((d) => d.id === s.liveId)
      const manifestRoles = (live?.manifest as { roles?: Record<string, unknown> } | null | undefined)?.roles
      // As the server: only a role that the live manifest declares.
      const declared = Boolean(manifestRoles && typeof manifestRoles === 'object' && Object.hasOwn(manifestRoles, body.public_role))
      if (!declared) {
        throw new Fail(422, 'validation_failed', `${body.public_role} is not a role of the live release of this app`, '/public_role')
      }
    }
    s.settings = {
      ...s.settings,
      ...body,
      report_widget: { ...s.settings.report_widget, ...body.report_widget },
      auto_rollback: { ...s.settings.auto_rollback, ...body.auto_rollback },
    }
    return { app: view(node, s), change: record('app.settings_changed', node.id, tenant) }
  }),
  route('get', '/v1/apps/{node_id}/deployments', ({ params, query, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    advance(s)
    const env = query.get('environment')
    return page(
      s.deployments.filter((d) => !env || d.environment === env).map((d) => deploymentView(d, s)),
      query,
    )
  }),
  route(
    'post',
    '/v1/apps/{node_id}/deployments',
    ({ params, body, tenant }) => {
      const { s } = findApp(params.node_id, tenant)
      const source = findNode(body.source.node_id, tenant)
      if (source.kind !== body.source.kind) throw new Fail(422, 'validation_failed', `the source is not a ${body.source.kind}`, '/source/kind')
      const files = body.source.kind === 'folder' ? childrenOf(source.id, tenant).filter((n) => n.kind === 'file') : [source]
      if (body.source.kind === 'folder' && !files.some((n) => n.name === 'app.yaml')) {
        // The hint that ET1-2 asks of the server; today's server sends a sentence there.
        throw new Fail(422, 'validation_failed', 'the archive has no app.yaml at its root', 'manifest_missing')
      }
      // A folder with package.json is a node22 app in the mock: its build step runs.
      const server = files.some((n) => n.name === 'package.json')
      const at = now()
      const d: Deployment = {
        ...deployment(params.node_id, { id: newId(), environment: 'preview', state: 'running' }),
        label: body.label ?? null,
        draft: body.draft ?? null,
        source: {
          kind: body.source.kind,
          node_id: source.id,
          version_id: body.source.kind === 'file' ? source.head_version : null,
          ...(body.source.kind === 'folder' ? { files: files.map((n) => ({ node_id: n.id, version_id: n.head_version ?? newId(), path: n.name })) } : {}),
        },
        manifest: { runtime: server ? 'node22' : 'static' },
        stages: ORDER.map((n) =>
          stage(n, n === 'unpack' || n === 'validate' ? 'done' : n === 'test' || (n === 'build' && !server) ? 'skipped' : 'pending', at),
        ),
        check: null,
        created_at: at,
      }
      // The two cheap stages ran before the answer, one after the other (ruum-core stages::initial).
      const [unpack, validate] = d.stages
      unpack.finished_at = later(at, -0.4)
      unpack.started_at = later(at, -0.8)
      validate.started_at = later(at, -0.3)
      const failure = files.map((n) => (Object.hasOwn(mockFailures, n.name) ? mockFailures[n.name] : undefined)).find((f) => f !== undefined)
      if (failure) failing.set(d, failure)
      if (server && files.some((n) => n.name === QUEUED_BUILD_FILE)) queued.set(d, QUEUED_BUILD_STEPS)
      s.deployments.unshift(d)
      s.logs.set(d.id, logsOf(d, at))
      return d
    },
    { status: 202 },
  ),
  route('get', '/v1/apps/{node_id}/deployments/{deployment_id}', async ({ params, query, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    // With slow steps, a waiting read holds until the next step is due, as the server's does.
    if (stepMs && query.get('wait')) await new Promise((r) => setTimeout(r, stepMs))
    advance(s)
    const d = s.deployments.find((x) => x.id === params.deployment_id)
    if (!d) throw new Fail(404, 'not_found', 'Deployment not found.')
    return deploymentView(d, s)
  }),
  // Server-computed publish change summary (`getAppDeploymentChanges`, backlog S-107).
  route('get', '/v1/apps/{node_id}/deployments/{deployment_id}/changes', ({ params, query, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.deploy) throw new Fail(403, 'permission_denied', 'Reading publish changes needs edit on the app.')
    advance(s)
    const d = s.deployments.find((x) => x.id === params.deployment_id)
    if (!d) throw new Fail(404, 'not_found', 'Deployment not found.')
    const summary = computeMockPublishSummary(s, d, tenant)
    if (query.get('skip_migrations') !== 'true') return summary
    return { ...summary, summary_hash: null, changes: { ...summary.changes, migrations: [], planned_columns: [] } }
  }),
  route('post', '/v1/apps/{node_id}/deployments/{deployment_id}/publish', ({ params, body, tenant }) => {
    const { node, s } = findApp(params.node_id, tenant)
    const d = s.deployments.find((x) => x.id === params.deployment_id)
    if (!d) throw new Fail(404, 'not_found', 'Deployment not found.')
    if (!s.perms.publish) throw new Fail(403, 'permission_denied', 'Publishing needs edit on the app.')
    const reqBody = (body ?? {}) as Schemas['PublishAppDeploymentRequest']
    if (reqBody.summary_hash) {
      const current = computeMockPublishSummary(s, d, tenant)
      if (current.summary_hash !== reqBody.summary_hash) {
        throw new Fail(
          409,
          'conflict',
          'what this publish would change is no longer the same as the summary you reviewed',
          'summary_stale',
          { reason: 'summary_changed' },
        )
      }
    }
    if (d.id === s.liveId) return d
    const ok = (d.environment === 'preview' && d.state === 'ready') || (d.environment === 'live' && (d.state === 'superseded' || d.state === 'rolled_back'))
    if (!ok) throw new Fail(409, 'conflict', `a ${d.environment} deployment in state ${d.state} cannot go live`, 'publish a ready preview, or an earlier live deployment')
    if (crossesMigration(s, d) && !reqBody.force) {
      throw new Fail(409, 'conflict', 'a release after this one ran database migrations', 'force_rollback')
    }
    const { classes } = reqBody
    if (classes && classes.length < s.newColumns.length) {
      throw new Fail(409, 'conflict', 'this publish makes or changes table columns; choose who may see each of them', 'classes_needed', {
        planned_columns: s.newColumns,
      })
    }
    const first = s.liveId === null
    const live = goLive(node, s, d)
    record('app.deployed', node.id, tenant)
    // Card APP-1 & PUBROLE-1, as the server does: the first publish takes `access: public` and
    // `public_role` of app.yaml when a person made the deployment and wrote its app.yaml (never an
    // agent's preview or text) and the publisher has the required rights.
    const manifestObj = d.manifest as { access?: unknown; public_role?: unknown; roles?: Record<string, unknown> } | null
    const asks = manifestObj?.access === 'public'
    const manifestRole =
      typeof manifestObj?.public_role === 'string' &&
      manifestObj.roles &&
      typeof manifestObj.roles === 'object' &&
      Object.hasOwn(manifestObj.roles, manifestObj.public_role)
        ? manifestObj.public_role
        : null
    const byPerson = d.created_by.actor.kind === 'user' && d.created_by.on_behalf_of === null && manifestByPerson(d)
    if (first && byPerson && s.perms.configure) {
      if (asks && s.settings.access !== 'public') {
        if (membership(tenant).tenant.app_approval?.public_apps) {
          s.settings = {
            ...s.settings,
            access: 'public',
            public_role: s.settings.public_role ?? manifestRole,
            report_widget: { ...s.settings.report_widget, enabled: false },
          }
          record('app.settings_changed', node.id, tenant)
        }
      } else if (manifestRole && !s.settings.public_role) {
        // No `access: public` asked, or the app is already public (as the server: a stored role
        // is never replaced; Kimi's re-review of PUBROLE-1, finding 4).
        s.settings = { ...s.settings, public_role: manifestRole }
        record('app.settings_changed', node.id, tenant)
      }
    }
    return live
  }),
  route('get', '/v1/apps/{node_id}/logs', ({ params, query, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.read_telemetry) throw new Fail(403, 'permission_denied', 'Reading logs needs edit on the app.')
    const dep = query.get('deployment_id')
    const level = query.get('level')
    const origin = query.get('origin')
    const trace = query.get('trace_id')
    const since = query.get('since')
    const until = query.get('until')
    const q = (query.get('q') ?? '').trim().toLowerCase()
    const all = dep ? (s.logs.get(dep) ?? []) : [...s.logs.values()].flat()
    const filtered = all.filter((r) => {
      if (level && r.level !== level) return false
      if (origin && r.origin !== origin) return false
      if (trace && r.trace_id !== trace) return false
      if (since && r.at < since) return false
      if (until && r.at > until) return false
      if (q) {
        const hay = `${r.message} ${r.template ?? ''} ${r.route ?? ''} ${JSON.stringify(r.fields)}`.toLowerCase()
        if (!hay.includes(q)) return false
      }
      return true
    })
    // Newest first (the contract); records with the same time newest written first.
    const items = [...filtered].reverse().sort((a, b) => b.at.localeCompare(a.at))
    return { ...page(items, query), content_trust: 'untrusted' as const }
  }),
  // Metrics, traces, telemetry fields and pseudonym lookup (cards O-1b, O-2, U-4c).
  route('get', '/v1/apps/{node_id}/metrics', ({ params, query, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.read_telemetry) throw new Fail(403, 'permission_denied', 'Reading metrics needs edit on the app.')
    const until = query.get('until') ?? now()
    const since = query.get('since') ?? new Date(Date.parse(until) - 24 * 3600_000).toISOString()
    const step = Number(query.get('step_seconds') ?? 3600) || 3600
    return { since, until, step_seconds: step, series: s.metrics }
  }),
  route('get', '/v1/apps/{node_id}/traces/{trace_id}', ({ params, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.read_telemetry) throw new Fail(403, 'permission_denied', 'Reading traces needs edit on the app.')
    const trace = s.traces.get(params.trace_id)
    if (!trace) throw new Fail(404, 'not_found', 'Trace not found.')
    return trace
  }),
  route('get', '/v1/apps/{node_id}/telemetry-fields', ({ params, query, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.read_telemetry) throw new Fail(403, 'permission_denied', 'Reading telemetry fields needs edit on the app.')
    const unconfirmed = query.get('unconfirmed') === 'true'
    const items = s.telemetryFields
      .filter((f) => !unconfirmed || !f.confirmed)
      .map((f) => ({ ...f, confirmable_classes: confirmableClasses(f.field, f.kind) }))
    return page(items, query)
  }),
  route('post', '/v1/apps/{node_id}/telemetry-fields/confirm', ({ params, body, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.configure) throw new Fail(403, 'permission_denied', 'Confirming log fields needs manage on the app.')
    const items = body.fields.map((field, i) => {
      const classes = confirmableClasses(field.field, field.kind)
      if (!classes.includes(field.class)) {
        throw new Fail(422, 'validation_failed', 'This field cannot have this class.', undefined, { pointer: `/fields/${i}/class` })
      }
      const existing = s.telemetryFields.find((f) => f.field === field.field && f.kind === field.kind)
      return {
        ...field,
        confirmed: true,
        confirmable_classes: classes,
        first_seen_at: existing?.first_seen_at ?? null,
        suggested_class: null,
        suggestion_reason: null,
      }
    })
    for (const item of items) {
      const index = s.telemetryFields.findIndex((f) => f.field === item.field && f.kind === item.kind)
      if (index < 0) s.telemetryFields.push(item)
      else s.telemetryFields[index] = item
    }
    record('app.telemetry_fields_confirmed', params.node_id, tenant)
    return { items, next_cursor: null }
  }),
  route('post', '/v1/apps/{node_id}/pseudonyms', ({ params, body, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.read_telemetry) throw new Fail(403, 'permission_denied', 'Computing a pseudonym needs edit on the app.')
    // Deterministic short hex stand-in for tests; never stores `body.value`.
    let hash = 2166136261
    for (let i = 0; i < body.value.length; i++) {
      hash ^= body.value.charCodeAt(i)
      hash = Math.imul(hash, 16777619)
    }
    const hex = (hash >>> 0).toString(16).padStart(8, '0')
    return { $ruum: 'pseudonym' as const, id: `p_${hex.slice(0, 6)}` }
  }),
  // Custom domains (card W-5, U-4c).
  route('get', '/v1/apps/{node_id}/domains', ({ params, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    return { default_url: address(s), items: s.domains }
  }),
  route(
    'post',
    '/v1/apps/{node_id}/domains',
    ({ params, body, tenant }) => {
      const { s } = findApp(params.node_id, tenant)
      if (!s.perms.configure) throw new Fail(403, 'permission_denied', 'Adding a domain needs manage on the app.')
      const m = membership(tenant)
      if (m.tenant.kind === 'team' && m.role !== 'owner' && m.role !== 'admin') {
        throw new Fail(403, 'permission_denied', 'Only owners and admins of a team space can add custom domains.', 'tenant_admin_required')
      }
      if (!s.customDomainsEnabled || !m.tenant.app_approval?.custom_domains) {
        throw new Fail(403, 'permission_denied', 'Custom domains are not enabled for this space.', 'custom_domains_not_allowed')
      }
      if (body.host.endsWith('.ruumapps.net') || body.host.endsWith('.ruum.space')) {
        throw new Fail(409, 'conflict', 'Cannot add a host under a Ruum domain.', 'choose a different domain name')
      }
      if (s.domains.some((d) => d.host === body.host)) {
        throw new Fail(409, 'conflict', 'This domain is already added to this app.', 'remove the existing entry of this domain first (removeAppDomain)')
      }
      const id = newId()
      const domain: Schemas['AppDomain'] = {
        id,
        host: body.host,
        state: 'pending_dns',
        dns_records: [
          { type: 'CNAME', name: body.host, value: 'edge.ruumapps.net' },
          { type: 'TXT', name: `_ruum-verify.${body.host}`, value: `ruum-verify=${id.replace(/-/g, '').slice(0, 16)}` },
        ],
        error: null,
        created_at: now(),
      }
      s.domains.unshift(domain)
      record('app.domain_added', params.node_id, tenant)
      return domain
    },
    { status: 201 },
  ),
  route('delete', '/v1/apps/{node_id}/domains/{domain_id}', ({ params, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.configure) throw new Fail(403, 'permission_denied', 'Removing a domain needs manage on the app.')
    const i = s.domains.findIndex((d) => d.id === params.domain_id)
    if (i < 0) throw new Fail(404, 'not_found', 'Domain not found.')
    s.domains.splice(i, 1)
    record('app.domain_removed', params.node_id, tenant)
  }),
  // Partner API keys (card B-3a, U-4c).
  route('get', '/v1/apps/{node_id}/api-keys', ({ params, query, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.configure) throw new Fail(403, 'permission_denied', 'Listing API keys needs manage on the app.')
    return page(s.apiKeys, query)
  }),
  route(
    'post',
    '/v1/apps/{node_id}/api-keys',
    ({ params, body, tenant }) => {
      const { s } = findApp(params.node_id, tenant)
      if (!s.perms.configure) throw new Fail(403, 'permission_denied', 'Creating an API key needs manage on the app.')
      const live = s.deployments.find((d) => d.id === s.liveId)
      const apis = (live?.manifest as { apis?: Record<string, { visibility?: string; audience?: string[]; scopes?: Record<string, unknown> }> } | undefined)?.apis
      const spec = apis?.[body.api]
      if (!spec || spec.visibility !== 'external') {
        throw new Fail(422, 'validation_failed', 'partner API keys work only for external APIs declared in the live manifest', '/api')
      }
      const audience = spec.audience ?? ['users']
      if (!audience.includes('partners')) {
        throw new Fail(422, 'validation_failed', 'this API does not allow partner keys', '/api')
      }
      const at = now()
      const days = body.expires_in_days ?? 90
      const rate = body.rate_limit_per_minute ?? 60
      const randomPart = crypto.randomUUID().replace(/-/g, '') + 'abcdef0123456789abcd'
      const secret = `ruum_appkey_${randomPart}`
      const key: Schemas['AppApiKey'] = {
        id: newId(),
        name: body.name,
        prefix: secret.slice(0, 18),
        api: body.api,
        scopes: [...body.scopes],
        rate_limit_per_minute: rate,
        expires_at: new Date(Date.parse(at) + days * 86400_000).toISOString(),
        last_used_at: null,
        created_by: byUser(),
        created_at: at,
        revoked_at: null,
      }
      // Secret is never stored in s.apiKeys; it is returned once in the 201 response.
      s.apiKeys.unshift(key)
      record('app.api_key_created', params.node_id, tenant)
      return { key, secret }
    },
    { status: 201 },
  ),
  route('delete', '/v1/apps/{node_id}/api-keys/{api_key_id}', ({ params, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.configure) throw new Fail(403, 'permission_denied', 'Revoking an API key needs manage on the app.')
    const key = s.apiKeys.find((k) => k.id === params.api_key_id)
    if (!key) throw new Fail(404, 'not_found', 'API key not found.')
    if (!key.revoked_at) key.revoked_at = now()
    record('app.api_key_revoked', params.node_id, tenant)
  }),
  // Agent publish approvals (cards W-3b, P-126, U-4c).
  route('get', '/v1/apps/{node_id}/approvals', ({ params, query, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.deploy) throw new Fail(403, 'permission_denied', 'Reading publish approvals needs edit on the app.')
    const status = query.get('status')
    const items = s.approvals.filter((a) => !status || a.status === status)
    return page(items, query)
  }),
  route('get', '/v1/apps/{node_id}/approvals/{approval_id}', ({ params, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.deploy) throw new Fail(403, 'permission_denied', 'Reading a publish approval needs edit on the app.')
    const a = s.approvals.find((x) => x.id === params.approval_id)
    if (!a) throw new Fail(404, 'not_found', 'Approval not found.')
    return a
  }),
  route('post', '/v1/apps/{node_id}/approvals/{approval_id}/decision', ({ params, body, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    const a = s.approvals.find((x) => x.id === params.approval_id)
    if (!a) throw new Fail(404, 'not_found', 'Approval not found.')
    const own = a.requested_by.on_behalf_of === ids.ada
    if (!own && !s.perms.configure) throw new Fail(403, 'permission_denied', 'Only the agent user or an app manager may decide.')
    if (!s.perms.publish) throw new Fail(403, 'permission_denied', 'Deciding a publish request needs publish permission.')
    if (a.status !== 'pending') throw new Fail(409, 'conflict', `The approval is ${a.status}, not pending.`)
    if (body.decision === 'approve' && body.review_rules !== REVIEW_RULES) {
      throw new Fail(409, 'conflict', 'This page does not show all that the request names.', 'approval_stale', { reason: 'review_rules' })
    }
    for (const [i, tf] of (body.telemetry_fields ?? []).entries()) {
      if (!confirmableClasses(tf.field, tf.kind).includes(tf.class)) {
        throw new Fail(422, 'validation_failed', 'This field cannot have this class.', undefined, { pointer: `/telemetry_fields/${i}/class` })
      }
    }
    const at = now()
    a.status = body.decision === 'approve' ? 'approved' : 'denied'
    a.decided_by = ids.ada
    a.decided_at = at
    a.comment = body.comment ?? null
    if (body.decision === 'approve') {
      a.expires_at = new Date(Date.parse(at) + 15 * 60_000).toISOString()
      if (body.telemetry_fields) {
        for (const tf of body.telemetry_fields) {
          const existing = s.telemetryFields.find((f) => f.field === tf.field && f.kind === tf.kind)
          if (existing) {
            existing.class = tf.class
            existing.confirmed = true
          }
        }
      }
    }
    record('app.approval_decided', params.node_id, tenant)
    return a
  }),
  route('get', '/v1/apps/{node_id}/roles', ({ params, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    return { items: s.roles.map((r) => ({ ...r, holders: s.grants.filter((g) => g.role === r.name).length })) }
  }),
  route('get', '/v1/apps/{node_id}/role-grants', ({ params, query, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    const role = query.get('role')
    return page(
      s.grants.filter((g) => !role || g.role === role),
      query,
    )
  }),
  route(
    'post',
    '/v1/apps/{node_id}/role-grants',
    ({ params, body, tenant }) => {
      const { s } = findApp(params.node_id, tenant)
      if (!s.roles.some((r) => r.name === body.role && r.active)) throw new Fail(422, 'validation_failed', 'the role is not in the live manifest', 'role')
      const grantee: Schemas['Grantee'] =
        body.grantee.type === 'user'
          ? { ...body.grantee, display_name: userRef(body.grantee.id).display_name ?? undefined }
          : body.grantee
      const g: Schemas['AppRoleGrant'] = { id: newId(), app_id: params.node_id, role: body.role, grantee, granted_by: byUser(), created_at: now() }
      s.grants.push(g)
      return g
    },
    { status: 201 },
  ),
  route('delete', '/v1/apps/{node_id}/role-grants/{role_grant_id}', ({ params, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    const i = s.grants.findIndex((g) => g.id === params.role_grant_id)
    if (i < 0) throw new Fail(404, 'not_found', 'Grant not found.')
    s.grants.splice(i, 1)
  }),
  // Secrets (card W-4): names and state only. The declared secrets come from the live manifest
  // (`secrets` as a list of names or a map); a value sent here is checked and dropped.
  route('get', '/v1/apps/{node_id}/secrets', ({ params, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    return { items: secretList(s) }
  }),
  route(
    'put',
    '/v1/apps/{node_id}/secrets/{secret_name}',
    ({ params, body, tenant }) => {
      const { s } = findApp(params.node_id, tenant)
      if (!s.perms.configure) throw new Fail(403, 'permission_denied', 'Entering a secret needs manage on the app.')
      const cur = secretList(s).find((x) => x.name === params.secret_name) ?? blankSecret(params.secret_name, 'entered')
      if (cur.kind === 'generated') throw new Fail(409, 'conflict', `${cur.name} is a generated secret: Ruum makes its value`, 'rotateAppSecret')
      const next = { ...cur }
      if (body.value !== undefined) {
        next.set = true
        next.set_at = now()
        next.set_by = byUser()
      }
      if (body.preview !== undefined) next.preview = body.preview
      s.secrets.set(cur.name, next)
    },
  ),
  route(
    'delete',
    '/v1/apps/{node_id}/secrets/{secret_name}',
    ({ params, tenant }) => {
      const { s } = findApp(params.node_id, tenant)
      if (!s.perms.configure) throw new Fail(403, 'permission_denied', 'Deleting a secret needs manage on the app.')
      const cur = secretList(s).find((x) => x.name === params.secret_name)
      if (!cur) throw new Fail(404, 'not_found', 'secret not found')
      // The stored row goes too, with its preview flag (second review of W-4, B).
      s.secrets.delete(cur.name)
    },
  ),
  route('post', '/v1/apps/{node_id}/secrets/{secret_name}/rotate', ({ params, tenant }) => {
    const { s } = findApp(params.node_id, tenant)
    if (!s.perms.configure) throw new Fail(403, 'permission_denied', 'Rotating a secret needs manage on the app.')
    const cur = secretList(s).find((x) => x.name === params.secret_name)
    if (!cur) throw new Fail(404, 'not_found', 'secret not found')
    if (cur.kind !== 'generated') throw new Fail(409, 'conflict', `${cur.name} is an entered secret`, 'setAppSecret')
    const next = { ...cur, set: true, rotated_at: now() }
    s.secrets.set(cur.name, next)
    return next
  }),
]
