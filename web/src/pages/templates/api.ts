// Template API calls (cards L-1, L-2, U-4c): listing project templates, reading one template,
// instantiating a template into a new project folder, and polling setup progress (`wait`).

import { client, unwrap, type Schemas } from '../../api/client'
import { tenantPath } from '../../app/tenant'
import { shownName } from '../../ui'

export type Template = Schemas['Template']
export type TemplateSetup = Schemas['TemplateSetup']
export type TemplateSetupStep = TemplateSetup['steps'][number]
export type InstantiateTemplateRequest = Schemas['InstantiateTemplateRequest']

/** The route to the template gallery (New project from template). */
export function templatesPath(tenantId: string, parentId?: string): string {
  const base = tenantPath(tenantId, 'templates')
  return parentId ? `${base}?parent=${encodeURIComponent(parentId)}` : base
}

/** The route to one template setup's progress page. */
export function templateSetupPath(tenantId: string, setupId: string): string {
  return tenantPath(tenantId, 'templates', 'setups', setupId)
}

/**
 * The version as people see it. A gallery template has a short release (`1.2.0`). The version of a
 * space's own template is an ID with a content hash, up to 80 characters: its end tells two apart.
 * Hidden characters are marked. Send the whole version back to the server, never this one.
 */
export function shownTemplateVersion(version: string): string {
  return version.length > 20 ? `…${shownName(version.slice(-8))}` : shownName(version)
}

/** Lists project templates (gallery and tenant templates). */
export function listProjectTemplates(opts: { source?: 'gallery' | 'tenant'; cursor?: string; limit?: number } = {}) {
  return unwrap(
    client.GET('/v1/templates', {
      params: {
        query: {
          kind: 'project',
          ...(opts.source ? { source: opts.source } : {}),
          ...(opts.cursor ? { cursor: opts.cursor } : {}),
          ...(opts.limit ? { limit: opts.limit } : {}),
        },
      },
    }),
  )
}

/** Reads one template and its manifest (`template.yaml`). */
export function getTemplate(templateId: string) {
  return unwrap(client.GET('/v1/templates/{template_id}', { params: { path: { template_id: templateId } } }))
}

/** Starts creating a new project from `templateId`. Answers 202 with the setup. */
export function instantiateTemplate(templateId: string, body: InstantiateTemplateRequest) {
  return unwrap(
    client.POST('/v1/templates/{template_id}/instantiate', {
      params: { path: { template_id: templateId } },
      body,
    }),
  )
}

/** Reads the progress of a template setup. With `wait`, holds up to that many seconds until a step changes. */
export function getTemplateSetup(setupId: string, wait = 0, signal?: AbortSignal) {
  return unwrap(
    client.GET('/v1/template-setups/{setup_id}', {
      params: {
        path: { setup_id: setupId },
        query: wait ? { wait } : {},
      },
      signal,
    }),
  )
}
