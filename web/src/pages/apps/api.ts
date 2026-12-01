// The API calls of the app pages (card UI-APPS). Only existing operations of contracts/openapi.yaml:
// createApp, getApp, updateAppSettings, list/create/get/publishAppDeployment, searchAppLogs,
// listAppRoles, list/add/removeAppRoleGrant, searchNodes (type `webapp`) and getTenant. Every call
// under /v1/apps carries the tenant header (src/api/client.ts).

import { client, unwrap, type Schemas } from '../../api/client'

export type App = Schemas['App']
export type Deployment = Schemas['AppDeployment']
export type Stage = Schemas['AppDeploymentStage']
export type LogRecord = Schemas['AppLogRecord']
export type AppRole = Schemas['AppRole']
export type RoleGrant = Schemas['AppRoleGrant']
export type AppSettings = Schemas['AppSettings']

/** The node type of a web app (`createApp`). */
export const APP_TYPE = 'webapp'

/** The apps of a space that the person can see, by name (`searchNodes` with `type=webapp`). */
export function listApps(cursor: string | undefined) {
  return unwrap(client.GET('/v1/search', { params: { query: { type: APP_TYPE, ...(cursor ? { cursor } : {}) } } }))
}

export function getApp(appId: string) {
  return unwrap(client.GET('/v1/apps/{node_id}', { params: { path: { node_id: appId } } }))
}

/** Creates an app in `parentId`; the settings stay the defaults (people you share it with). */
export function createApp(parentId: string, name: string) {
  return unwrap(client.POST('/v1/apps', { body: { parent_id: parentId, name } }))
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

/** A new preview from the same source as an older deployment (the same folder or archive file, its head version). */
export function deployAgain(appId: string, from: Deployment, label?: string) {
  const kind = from.source.kind === 'file' ? 'file' : 'folder'
  return unwrap(
    client.POST('/v1/apps/{node_id}/deployments', {
      params: { path: { node_id: appId } },
      body: { source: { kind, node_id: from.source.node_id }, ...(label ? { label } : {}) },
    }),
  )
}

export function listDeployments(appId: string, cursor?: string) {
  return unwrap(
    client.GET('/v1/apps/{node_id}/deployments', { params: { path: { node_id: appId }, query: cursor ? { cursor } : {} } }),
  )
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
 * Makes a deployment live: Publish for a ready preview, Go back for an older version. `force` goes
 * back across a table change (the tables stay as they are).
 */
export async function publish(appId: string, deploymentId: string, force = false) {
  const res = await unwrap(
    client.POST('/v1/apps/{node_id}/deployments/{deployment_id}/publish', {
      params: { path: { node_id: appId, deployment_id: deploymentId } },
      body: { force },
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

export function listRoleGrants(appId: string) {
  return unwrap(client.GET('/v1/apps/{node_id}/role-grants', { params: { path: { node_id: appId }, query: { limit: 200 } } }))
}

export function addRoleGrant(appId: string, role: string, grantee: Schemas['Grantee']) {
  return unwrap(client.POST('/v1/apps/{node_id}/role-grants', { params: { path: { node_id: appId } }, body: { role, grantee, notify: false } }))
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
