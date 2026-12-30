// The API calls of the app pages (card UI-APPS). Operations of contracts/openapi.yaml:
// createApp, getApp, updateAppSettings, list/create/get/publishAppDeployment,
// getAppDeploymentChanges (backlog S-107), searchAppLogs, listAppRoles, list/add/removeAppRoleGrant,
// listAppSecrets, setAppSecret, deleteAppSecret, rotateAppSecret, searchNodes (type `webapp`),
// getTenant, and for apps in the trash (card UI-3) listTrash (`type=webapp`), getNode, restoreNode
// and purgeNode. Every call under /v1/apps carries the tenant header (src/api/client.ts).

import { client, RuumApiError, unwrap, type Schemas } from '../../api/client'

export type App = Schemas['App']
export type Deployment = Schemas['AppDeployment']
export type Stage = Schemas['AppDeploymentStage']
export type LogRecord = Schemas['AppLogRecord']
export type LogLevel = Schemas['LogLevel']
export type AppRole = Schemas['AppRole']
export type RoleGrant = Schemas['AppRoleGrant']
export type AppSettings = Schemas['AppSettings']
export type AppSecret = Schemas['AppSecret']
export type AppDomain = Schemas['AppDomain']
export type AppDomainList = Schemas['AppDomainList']
export type AppApiKey = Schemas['AppApiKey']
export type AppApiKeyCreated = Schemas['AppApiKeyCreated']
export type CreateAppApiKeyRequest = Schemas['CreateAppApiKeyRequest']
export type AppApiTerms = Schemas['AppApiTerms']
export type AppHiddenChange = {
  kind: 'binding' | 'api_binding' | 'binding_removed' | 'migrations' | 'rollback_migrations' | 'source'
  count: number
  ask: 'target_owner' | 'database_manager' | 'app_manager'
}
export type AppPublicAccessSummary = {
  first_publish: boolean
  app_is_public: boolean
  manifest_asks_public: boolean
  opens_public: boolean
  blocked_reason: 'by_agent' | 'no_manage' | 'not_admin' | 'not_approved' | null
  public_role: string | null
  public_role_added: string | null
}
export type AppRemovedBinding = {
  name: string
  kind: 'node' | 'api'
  target_node_id: string
  target_name: string
  role?: Schemas['Role'] | null
  api?: string | null
  scopes: string[]
}
export type AppSourceNames = { from: string; to: string }
/** Server-computed publish changes shared by `getAppDeploymentChanges` and `AppApproval.changes`. */
export type AppPublishChanges = Schemas['AppApproval']['changes'] & {
  bindings_removed_details?: AppRemovedBinding[]
  source_names?: AppSourceNames
  public_access?: AppPublicAccessSummary
  force_required?: boolean
  hidden?: AppHiddenChange[]
}
export type AppPublishSummary = {
  deployment_id: string
  live_deployment_id: string | null
  release_kind: 'publish' | 'rollback' | 'live'
  summary_hash: string
  changes: AppPublishChanges
}
export type AppApproval = Omit<Schemas['AppApproval'], 'changes'> & { changes: AppPublishChanges }
export type DecideAppApprovalRequest = Schemas['DecideAppApprovalRequest']
export type AppMetrics = Schemas['AppMetrics']
export type AppTrace = Schemas['AppTrace']
export type TelemetryField = Schemas['TelemetryField']
export type TelemetryFieldClass = Schemas['TelemetryFieldClass']
export type Pseudonym = Schemas['Pseudonym']
export type AppBinding = Schemas['AppBinding']

/** The node type of a web app (`createApp`). */
export const APP_TYPE = 'webapp'

/** The apps of a space that the person can see, by name (`searchNodes` with `type=webapp`). */
export function listApps(cursor: string | undefined) {
  return unwrap(client.GET('/v1/search', { params: { query: { type: APP_TYPE, ...(cursor ? { cursor } : {}) } } }))
}

/**
 * May the person make previews of this app, as far as the search answer tells (card APP-2)? `edit`
 * or `manage` on the app node (`deploy` needs `edit`); an unknown role counts, and the choice then
 * reads the app (`getApp`, `my_permissions.deploy`) before it goes on. Only a hint for the lists:
 * the server checks the right on every deployment.
 */
export function mayDeploy(n: Schemas['Node']): boolean {
  return n.my_role === undefined || n.my_role === null || n.my_role === 'edit' || n.my_role === 'manage'
}

/**
 * Whether the space has an app that the person may update from a folder (card APP-2): the first
 * page of the apps, one with `edit` or more, or more pages. Decides whether a folder's menus offer
 * "Update an app from this folder"; a failed read offers nothing (the Apps pages still work).
 */
export async function hasDeployableApps(): Promise<boolean> {
  try {
    const page = await listApps(undefined)
    return page.items.some((h) => mayDeploy(h.node)) || Boolean(page.next_cursor)
  } catch {
    return false
  }
}

/**
 * An app in the trash (card UI-3): the app node and its trashed root, the item that Restore and
 * Delete for good act on. `folder` is that root when a folder above the app went to the trash
 * with it (`rootId` is then not the app's ID); `null` when the app went to the trash on its own.
 */
export type TrashedApp = { node: Schemas['Node']; rootId: string; folder: Schemas['Node'] | null }

/** The most apps in the trash that the Apps page reads (5 pages); `more` says when there are more. */
const TRASHED_PAGES = 5

/**
 * The apps in the trash that the person can restore (`listTrash` with `type=webapp`), also those
 * inside a trashed folder. Reads each trashed folder (`getNode`): when one cannot be read, the
 * whole read fails, so no row ever offers Delete for good without saying that a folder goes too
 * (Kimi review of UI-3, finding 2).
 */
export async function listTrashedApps(): Promise<{ items: TrashedApp[]; more: boolean }> {
  const nodes: Schemas['Node'][] = []
  let cursor: string | undefined
  let more = false
  for (let i = 0; i < TRASHED_PAGES; i++) {
    const page = await unwrap(client.GET('/v1/trash', { params: { query: { type: APP_TYPE, limit: 200, ...(cursor ? { cursor } : {}) } } }))
    nodes.push(...page.items)
    if (!page.next_cursor) break
    cursor = page.next_cursor
    more = i === TRASHED_PAGES - 1
  }
  const roots = [...new Set(nodes.map((n) => n.trash_root ?? n.id).filter((r) => !nodes.some((n) => n.id === r)))]
  const folders = new Map<string, Schemas['Node']>()
  await Promise.all(
    roots.map(async (id) => {
      folders.set(id, await unwrap(client.GET('/v1/nodes/{node_id}', { params: { path: { node_id: id } } })))
    }),
  )
  const items = nodes.map((node) => {
    const rootId = node.trash_root ?? node.id
    return { node, rootId, folder: rootId === node.id ? null : folders.get(rootId)! }
  })
  return { items, more }
}

/** Restores the trashed root of an app (the app, or the folder that holds it), with a new name when the old one is taken. */
export function restoreTrashed(rootId: string) {
  return unwrap(client.POST('/v1/nodes/{node_id}/restore', { params: { path: { node_id: rootId } }, body: { on_conflict: 'rename' } }))
}

/** Deletes the trashed root of an app for good (the app, or the folder that holds it, with everything in it). */
export function purgeTrashed(rootId: string) {
  return unwrap(client.DELETE('/v1/nodes/{node_id}', { params: { path: { node_id: rootId } } }))
}

export function getApp(appId: string) {
  return unwrap(client.GET('/v1/apps/{node_id}', { params: { path: { node_id: appId } } }))
}

/**
 * Creates an app in `parentId`; the settings stay the defaults (people you share it with).
 * `reuse`: give it the name's own address even when a deleted app of this space used it (card
 * ADDR-1; the person confirmed that old links will open the new app).
 */
export function createApp(parentId: string, name: string, reuse = false) {
  return unwrap(
    client.POST('/v1/apps', { body: reuse ? { parent_id: parentId, name, reuse_retired_address: true } : { parent_id: parentId, name } }),
  )
}

/**
 * The former address of a refusal of `createApp` (`409`, hint `slug_retired`, card ADDR-1): its
 * slug and, for members, the name of the deleted app that had it. `null` for any other error, and
 * for a refusal without `details.slug` (the deleted app is still being removed: try again later).
 */
export function retiredAddressOf(e: unknown): { slug: string; usedBy: string | null } | null {
  if (!(e instanceof RuumApiError) || e.hint !== 'slug_retired' || e.status !== 409) return null
  const slug = e.details?.slug
  if (typeof slug !== 'string') return null
  const usedBy = e.details?.used_by_name
  return { slug, usedBy: typeof usedBy === 'string' && usedBy.trim() ? usedBy : null }
}

export type RetiredAddress = Schemas['RetiredAppAddress']

/**
 * Every former app address of the space (people who are members; card ADDR-1). All pages: the
 * moved-page edit sends the whole list of an app, so a partial read would drop pages it never saw
 * (Kimi re-check of ADDR-1, finding 2). A cursor that repeats is an error, never a silent stop.
 */
export async function listRetiredAddresses(): Promise<RetiredAddress[]> {
  const all: RetiredAddress[] = []
  const seen = new Set<string>()
  let cursor: string | undefined
  for (;;) {
    const page = await unwrap(client.GET('/v1/app-addresses', { params: { query: { limit: 200, ...(cursor ? { cursor } : {}) } } }))
    all.push(...page.items)
    if (!page.next_cursor) return all
    if (seen.has(page.next_cursor)) throw new Error('the list of former addresses repeats a page')
    seen.add(page.next_cursor)
    cursor = page.next_cursor
  }
}

/**
 * Starts (`add`) or ends (`remove`) the "moved" page of former addresses for this app, one by one:
 * never a whole list, so a page someone else added meanwhile stays. The answer is the app's list.
 */
export function setMovedFrom(appId: string, change: { add?: string[]; remove?: string[] }) {
  return unwrap(client.PUT('/v1/apps/{node_id}/moved-from', { params: { path: { node_id: appId } }, body: change }))
}

/** A preview of the files of a folder: the platform packs its head versions (`source.kind: folder`). */
export function deployFolder(appId: string, folderId: string, label?: string) {
  return unwrap(
    client.POST('/v1/apps/{node_id}/deployments', {
      params: { path: { node_id: appId } },
      body: { source: { kind: 'folder', node_id: folderId }, ...(label ? { label } : {}) },
    }),
  )
}

/**
 * The folder the app comes from now: the live version's, else the newest deployment's (the
 * folder that "New preview" uses), else the folder the app is in. `null` for an archive or a
 * source kind this page does not know.
 */
export function currentFolderOf(app: App, newest: Deployment | null | undefined): string | null {
  const from = app.live_deployment ?? newest ?? null
  if (!from) return app.node.parent_id ?? null
  return from.source.kind === 'folder' ? from.source.node_id : null
}

/**
 * True when the page can make a new preview from the source of `d`: a folder or an archive file.
 * Answers may carry kinds that this client does not know (`build` in step 4); those are never
 * sent back as another kind.
 */
export function canDeployAgain(d: Deployment): boolean {
  return d.source.kind === 'file' || d.source.kind === 'folder'
}

/** A new preview from the same source as an older deployment (the same folder or archive file, its head version). */
export function deployAgain(appId: string, from: Deployment, label?: string) {
  if (!canDeployAgain(from)) throw new Error(`unknown source kind ${from.source.kind}`)
  const kind = from.source.kind as 'file' | 'folder'
  return unwrap(
    client.POST('/v1/apps/{node_id}/deployments', {
      params: { path: { node_id: appId } },
      body: { source: { kind, node_id: from.source.node_id }, ...(label ? { label } : {}) },
    }),
  )
}

/** One page of deployments, newest first; `environment` reads only the live versions or only the previews. */
export function listDeployments(appId: string, opts: { environment?: Schemas['AppEnvironment']; cursor?: string; limit?: number } = {}) {
  const query = {
    ...(opts.environment ? { environment: opts.environment } : {}),
    ...(opts.cursor ? { cursor: opts.cursor } : {}),
    ...(opts.limit ? { limit: opts.limit } : {}),
  }
  return unwrap(client.GET('/v1/apps/{node_id}/deployments', { params: { path: { node_id: appId }, query } }))
}

/** One deployment. With `wait`, the server holds the answer until its state changes (at most 30 s). */
export function getDeployment(appId: string, deploymentId: string, wait = 0, signal?: AbortSignal) {
  return unwrap(
    client.GET('/v1/apps/{node_id}/deployments/{deployment_id}', {
      params: { path: { node_id: appId, deployment_id: deploymentId }, query: wait ? { wait } : {} },
      signal,
    }),
  )
}

/**
 * Server-computed summary of what publishing (or rolling back to) `deploymentId` would change
 * against the currently live deployment (`getAppDeploymentChanges`, backlog S-107). Returns
 * `summary_hash` to send with {@link publish}.
 */
export function getDeploymentChanges(appId: string, deploymentId: string, force = false): Promise<AppPublishSummary> {
  // Typed explicitly here so the code compiles both before and after `npm run gen:api` adds
  // `/v1/apps/{node_id}/deployments/{deployment_id}/changes` to generated `schema.d.ts`.
  const get = client.GET as (
    path: string,
    init: { params: { path: { node_id: string; deployment_id: string }; query: { force?: boolean } } },
  ) => Promise<{ data?: AppPublishSummary; error?: unknown; response: Response }>
  return unwrap(
    get('/v1/apps/{node_id}/deployments/{deployment_id}/changes', {
      params: { path: { node_id: appId, deployment_id: deploymentId }, query: force ? { force: true } : {} },
    }),
  )
}

/** The class a person chose for one column that a publish makes or changes. */
export type PublishClass = NonNullable<Schemas['PublishAppDeploymentRequest']['classes']>[number]

/**
 * Makes a deployment live: Publish for a ready preview, Go back for an older version. `force` goes
 * back across a table change (the tables stay as they are). `classes`: who may see the columns that
 * the version makes or changes; when one is missing, the server answers `409` with the hint
 * `classes_needed` and the columns, and nothing changes. `summaryHash`: the `summary_hash` from
 * {@link getDeploymentChanges}; the server checks again before switching live (`409 summary_stale`
 * if anything changed since the summary).
 */
export async function publish(
  appId: string,
  deploymentId: string,
  force = false,
  classes?: PublishClass[],
  summaryHash?: string,
) {
  const body: Record<string, unknown> = { force }
  if (classes) body.classes = classes
  if (summaryHash) body.summary_hash = summaryHash
  const res = await unwrap(
    client.POST('/v1/apps/{node_id}/deployments/{deployment_id}/publish', {
      params: { path: { node_id: appId, deployment_id: deploymentId } },
      body: body as Schemas['PublishAppDeploymentRequest'],
    }),
  )
  return res
}

/** The log records of one deployment, newest first: its steps and its first start (`origin` any). */
export function deploymentLog(appId: string, deploymentId: string) {
  return unwrap(
    client.GET('/v1/apps/{node_id}/logs', {
      params: { path: { node_id: appId }, query: { deployment_id: deploymentId, limit: 200 } },
    }),
  )
}

export function updateSettings(appId: string, body: Schemas['UpdateAppSettingsRequest']) {
  return unwrap(client.PATCH('/v1/apps/{node_id}/settings', { params: { path: { node_id: appId } }, body }))
}

export function listRoles(appId: string) {
  return unwrap(client.GET('/v1/apps/{node_id}/roles', { params: { path: { node_id: appId } } }))
}

/**
 * Every app role grant, all pages, to the end: a holder that the page does not list could not be
 * removed here (Kimi re-check of UI-APPS: no page cap). `complete` is false only on bad data, when
 * the server sends a cursor it sent before (the read would never end).
 */
export async function listRoleGrants(appId: string): Promise<{ items: RoleGrant[]; complete: boolean }> {
  const items: RoleGrant[] = []
  const seen = new Set<string>()
  let cursor: string | undefined
  for (;;) {
    const page = await unwrap(
      client.GET('/v1/apps/{node_id}/role-grants', { params: { path: { node_id: appId }, query: { limit: 1000, ...(cursor ? { cursor } : {}) } } }),
    )
    items.push(...page.items)
    if (!page.next_cursor) return { items, complete: true }
    if (seen.has(page.next_cursor)) return { items, complete: false }
    seen.add(page.next_cursor)
    cursor = page.next_cursor
  }
}

/**
 * Gives an app role. A person gets a mail, as in the share dialog (notify on); a grant to everyone
 * in the space sends none.
 */
export function addRoleGrant(appId: string, role: string, grantee: Schemas['Grantee']) {
  const notify = grantee.type !== 'tenant_members'
  return unwrap(client.POST('/v1/apps/{node_id}/role-grants', { params: { path: { node_id: appId } }, body: { role, grantee, notify } }))
}

export function removeRoleGrant(appId: string, grantId: string) {
  return unwrap(
    client.DELETE('/v1/apps/{node_id}/role-grants/{role_grant_id}', { params: { path: { node_id: appId, role_grant_id: grantId } } }),
  )
}

/** The space as the server has it now: `app_approval` says whether apps may be public (decision 22). */
export function getTenant(tenantId: string) {
  return unwrap(client.GET('/v1/tenants/{tenant_id}', { params: { path: { tenant_id: tenantId } } }))
}

/** The secrets of an app: names and state, never values (`listAppSecrets`, needs edit). */
export function listSecrets(appId: string) {
  return unwrap(client.GET('/v1/apps/{node_id}/secrets', { params: { path: { node_id: appId } } }))
}

/**
 * Enters the value of an entered secret, or turns its preview flag on or off (`setAppSecret`,
 * people with manage). The value goes to the server once and is never read back.
 */
export function setSecret(appId: string, name: string, body: Schemas['SetAppSecretRequest']) {
  return unwrap(
    client.PUT('/v1/apps/{node_id}/secrets/{secret_name}', { params: { path: { node_id: appId, secret_name: name } }, body }),
  )
}

/** Deletes every value of a secret (`deleteAppSecret`, people with manage). */
export function deleteSecret(appId: string, name: string) {
  return unwrap(client.DELETE('/v1/apps/{node_id}/secrets/{secret_name}', { params: { path: { node_id: appId, secret_name: name } } }))
}

/** A new value for a generated secret (`rotateAppSecret`, manage). */
export function rotateSecret(appId: string, name: string) {
  return unwrap(client.POST('/v1/apps/{node_id}/secrets/{secret_name}/rotate', { params: { path: { node_id: appId, secret_name: name } } }))
}

/** Custom domains of an app (`listAppDomains`, needs view). */
export function listAppDomains(appId: string) {
  return unwrap(client.GET('/v1/apps/{node_id}/domains', { params: { path: { node_id: appId } } }))
}

/** Adds a custom domain to an app (`addAppDomain`, needs manage + space approval + team admin). */
export function addAppDomain(appId: string, host: string) {
  return unwrap(client.POST('/v1/apps/{node_id}/domains', { params: { path: { node_id: appId } }, body: { host } }))
}

/** Removes a custom domain (`removeAppDomain`, needs manage). */
export function removeAppDomain(appId: string, domainId: string) {
  return unwrap(
    client.DELETE('/v1/apps/{node_id}/domains/{domain_id}', {
      params: { path: { node_id: appId, domain_id: domainId } },
    }),
  )
}

/** One page of partner API keys (`listAppApiKeys`, needs manage). */
export function listAppApiKeys(appId: string, cursor?: string) {
  return unwrap(
    client.GET('/v1/apps/{node_id}/api-keys', {
      params: { path: { node_id: appId }, query: { ...(cursor ? { cursor } : {}) } },
    }),
  )
}

/** Creates a partner API key (`createAppApiKey`, needs manage; secret returned once). */
export function createAppApiKey(appId: string, body: CreateAppApiKeyRequest) {
  return unwrap(client.POST('/v1/apps/{node_id}/api-keys', { params: { path: { node_id: appId } }, body }))
}

/** Revokes a partner API key (`revokeAppApiKey`, needs manage). */
export function revokeAppApiKey(appId: string, apiKeyId: string) {
  return unwrap(
    client.DELETE('/v1/apps/{node_id}/api-keys/{api_key_id}', {
      params: { path: { node_id: appId, api_key_id: apiKeyId } },
    }),
  )
}

/** One page of agent publish approval requests (`listAppApprovals`, needs edit). */
export function listAppApprovals(appId: string, opts: { status?: Schemas['ApprovalStatus']; cursor?: string; limit?: number } = {}) {
  return unwrap(
    client.GET('/v1/apps/{node_id}/approvals', {
      params: {
        path: { node_id: appId },
        query: {
          ...(opts.status ? { status: opts.status } : {}),
          ...(opts.cursor ? { cursor: opts.cursor } : {}),
          ...(opts.limit ? { limit: opts.limit } : {}),
        },
      },
    }),
  )
}

/** One publish approval request (`getAppApproval`, needs edit). */
export function getAppApproval(appId: string, approvalId: string) {
  return unwrap(
    client.GET('/v1/apps/{node_id}/approvals/{approval_id}', {
      params: { path: { node_id: appId, approval_id: approvalId } },
    }),
  )
}

/** Approves or denies an agent's publish request (`decideAppApproval`, users only). */
export function decideAppApproval(appId: string, approvalId: string, body: DecideAppApprovalRequest) {
  return unwrap(
    client.POST('/v1/apps/{node_id}/approvals/{approval_id}/decision', {
      params: { path: { node_id: appId, approval_id: approvalId } },
      body,
    }),
  )
}

/** Searches app logs with filters (`searchAppLogs`, needs edit). */
export function searchAppLogs(
  appId: string,
  opts: {
    q?: string
    level?: LogLevel
    origin?: 'backend' | 'frontend' | 'platform'
    deployment_id?: string
    trace_id?: string
    since?: string
    until?: string
    cursor?: string
    limit?: number
  } = {},
) {
  return unwrap(
    client.GET('/v1/apps/{node_id}/logs', {
      params: {
        path: { node_id: appId },
        query: {
          ...(opts.q ? { q: opts.q } : {}),
          ...(opts.level ? { level: opts.level } : {}),
          ...(opts.origin ? { origin: opts.origin } : {}),
          ...(opts.deployment_id ? { deployment_id: opts.deployment_id } : {}),
          ...(opts.trace_id ? { trace_id: opts.trace_id } : {}),
          ...(opts.since ? { since: opts.since } : {}),
          ...(opts.until ? { until: opts.until } : {}),
          ...(opts.cursor ? { cursor: opts.cursor } : {}),
          ...(opts.limit ? { limit: opts.limit } : {}),
        },
      },
    }),
  )
}

/** Metric series of an app (`getAppMetrics`, needs edit). */
export function getAppMetrics(appId: string, opts: { since?: string; until?: string; step_seconds?: number; deployment_id?: string } = {}) {
  return unwrap(
    client.GET('/v1/apps/{node_id}/metrics', {
      params: {
        path: { node_id: appId },
        query: {
          ...(opts.since ? { since: opts.since } : {}),
          ...(opts.until ? { until: opts.until } : {}),
          ...(opts.step_seconds ? { step_seconds: opts.step_seconds } : {}),
          ...(opts.deployment_id ? { deployment_id: opts.deployment_id } : {}),
        },
      },
    }),
  )
}

/** One trace across the app and any called apps (`getAppTrace`, needs edit). */
export function getAppTrace(appId: string, traceId: string) {
  return unwrap(
    client.GET('/v1/apps/{node_id}/traces/{trace_id}', {
      params: { path: { node_id: appId, trace_id: traceId } },
    }),
  )
}

/** Telemetry fields and their privacy classes (`listAppTelemetryFields`, needs edit). */
export function listTelemetryFields(appId: string, opts: { unconfirmed?: boolean; cursor?: string; limit?: number } = {}) {
  return unwrap(
    client.GET('/v1/apps/{node_id}/telemetry-fields', {
      params: {
        path: { node_id: appId },
        query: {
          ...(opts.unconfirmed !== undefined ? { unconfirmed: opts.unconfirmed } : {}),
          ...(opts.cursor ? { cursor: opts.cursor } : {}),
          ...(opts.limit ? { limit: opts.limit } : {}),
        },
      },
    }),
  )
}

export function confirmTelemetryFields(appId: string, fields: TelemetryFieldClass[]) {
  return unwrap(
    client.POST('/v1/apps/{node_id}/telemetry-fields/confirm', {
      params: { path: { node_id: appId } },
      body: { fields },
    }),
  )
}

/** Computes the telemetry pseudonym for a known value (`computeAppPseudonym`, users only, needs edit). */
export function computeAppPseudonym(appId: string, field: string, value: string) {
  return unwrap(
    client.POST('/v1/apps/{node_id}/pseudonyms', {
      params: { path: { node_id: appId } },
      body: { field, value },
    }),
  )
}
