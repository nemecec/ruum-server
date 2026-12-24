// Mock API for project templates and template setups (cards L-1, L-2, U-4c).
// State lives per `db` instance so `resetDb()` starts fresh in every test.

import type { HttpHandler } from 'msw'
import type { Schemas } from '../api/client'
import { byUser, db, ids } from './db'
import { GALLERY_TEMPLATES } from './issues'
import { Fail, findNode, membership, newId, now, page, placeName, record, route } from './handlers'

type Template = Schemas['Template']
type TemplateSetup = Schemas['TemplateSetup']
type Step = TemplateSetup['steps'][number]

export const templateIds = {
  webappPostgres: 'gallery:webapp-postgres',
  staticSite: 'gallery:static-site',
  internalTool: 'gallery:internal-tool',
  teamKit: '0190a000-0000-7000-8000-000000000f01',
}

type SetupEntry = {
  tenant: string
  setup: TemplateSetup
  failAt?: { index: number; message: string }
}

type TemplateState = {
  templates: (Template & { tenant?: string })[]
  setups: Map<string, SetupEntry>
  nextFailure: { stepIndex: number; message: string } | null
}

/** A project template as the API returns it: `manifest` is its `template.yaml` (template.schema.json). */
function projectTemplate(
  id: string,
  source: 'gallery' | 'tenant',
  manifest: Record<string, unknown> & { name: string; version: string; description: string },
  tenant?: string,
): Template & { tenant?: string } {
  return {
    id,
    kind: 'project',
    source,
    name: manifest.name,
    description: manifest.description,
    version: manifest.version,
    node_id: source === 'tenant' ? id : null,
    manifest: { manifest_version: 1, kind: 'project', ...manifest },
    ...(tenant ? { tenant } : {}),
  }
}

/** The `template.yaml` of each mock project template; a unit test validates them against the schema. */
export const projectTemplateManifests = () => templateState().templates.map((tpl) => tpl.manifest)

function seed(): TemplateState {
  const templates: (Template & { tenant?: string })[] = [
    projectTemplate(templateIds.webappPostgres, 'gallery', {
      name: 'Web app with a database and sign-in',
      description: 'For apps where people sign in and keep data.',
      version: '1.0.0',
      setup: [
        { folder: { path: 'Issues', type: 'issues' } },
        { database: { name: 'app-db', manifest: 'db/manifest.yaml', migrations: 'db/migrations/', sample_data: 'db/sample.sql' } },
        { app: { name: 'web-app', archive: 'app.tar.gz' } },
      ],
    }),
    projectTemplate(templateIds.staticSite, 'gallery', {
      name: 'Static site',
      description: 'Pages, a blog or a portfolio. No server needed.',
      version: '1.0.0',
      setup: [
        { folder: { path: 'Issues', type: 'issues' } },
        { app: { name: 'site', archive: 'site.tar.gz' } },
      ],
    }),
    projectTemplate(templateIds.internalTool, 'gallery', {
      name: 'Internal tool',
      description: 'Lists and forms for your team.',
      version: '1.2.0',
      setup: [
        { database: { name: 'tracker', manifest: 'db/manifest.yaml' } },
        { app: { name: 'tracker-app', archive: 'app.tar.gz' } },
      ],
      placeholders: {
        approver: { description: 'Can approve requests', app_role: 'approver', on: 'tracker-app' },
      },
    }),
    projectTemplate(
      templateIds.teamKit,
      'tenant',
      {
        name: 'Client project kit',
        description: 'Shared starter folder and tracker for client engagements.',
        version: '2',
        setup: [
          { folder: { path: 'Shared with client', from: 'shared/' } },
          { app: { name: 'client-portal', archive: 'portal.tar.gz', preview: false } },
        ],
        placeholders: { client: { description: 'Client contact', role: 'comment' } },
      },
      ids.team,
    ),
  ]
  return { templates, setups: new Map(), nextFailure: null }
}

const states = new WeakMap<object, TemplateState>()

export function templateState(): TemplateState {
  let s = states.get(db)
  if (!s) {
    s = seed()
    states.set(db, s)
  }
  return s
}

/** Test helper: make the next instantiated template setup fail at `stepIndex` with `message`. */
export function failNextTemplateSetup(stepIndex: number, message: string): void {
  templateState().nextFailure = { stepIndex, message }
}

/** The placeholder names of a manifest: `placeholders` is an object keyed by the name (template.schema.json). */
function manifestPlaceholders(manifest: Record<string, unknown>): string[] {
  const raw = manifest.placeholders
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return []
  return Object.keys(raw)
}

type SetupItem = { folder?: { path: string }; database?: { name: string }; app?: { name: string; preview?: boolean } }

/** The steps of a setup, in the order of the manifest's `setup`, then the grants. */
function buildSteps(template: Template, projectId: string, projectName: string): Step[] {
  const setup = Array.isArray(template.manifest.setup) ? (template.manifest.setup as SetupItem[]) : []
  const steps: Step[] = [{ name: projectName, kind: 'folder', state: 'done', node_id: projectId, message: null }]
  const pending = (name: string, kind: Step['kind']): Step => ({ name, kind, state: 'pending', node_id: null, message: null })
  for (const item of setup) {
    if (item.folder) steps.push(pending(item.folder.path, 'folder'))
    if (item.database) steps.push(pending(item.database.name, 'database'))
    if (item.app) {
      steps.push(pending(item.app.name, 'app'))
      if (item.app.preview !== false) steps.push(pending(item.app.name, 'preview'))
    }
  }
  steps.push(pending('access', 'grants'))
  return steps
}

function advanceSetup(entry: SetupEntry) {
  const { setup, failAt } = entry
  if (setup.state !== 'running') return
  const idx = setup.steps.findIndex((s) => s.state === 'running' || s.state === 'pending')
  if (idx < 0) {
    setup.state = 'done'
    return
  }
  const step = setup.steps[idx]
  if (step.state === 'pending') {
    step.state = 'running'
    return
  }
  if (failAt && idx === failAt.index) {
    step.state = 'failed'
    step.message = failAt.message
    for (let i = idx + 1; i < setup.steps.length; i++) {
      if (setup.steps[i].state === 'pending') setup.steps[i].state = 'skipped'
    }
    setup.state = 'failed'
    return
  }
  step.state = 'done'
  if (step.kind === 'app' || step.kind === 'database') {
    step.node_id = newId()
  }
  if (!setup.steps.some((s) => s.state === 'pending' || s.state === 'running')) {
    setup.state = 'done'
  }
}

export const templateHandlers: HttpHandler[] = [
  route('get', '/v1/templates', ({ query, tenant }) => {
    const kind = query.get('kind')
    const source = query.get('source')
    // The issue templates of the gallery (card U-4a) and the project templates (card U-4c).
    const all: (Template & { tenant?: string })[] = [...GALLERY_TEMPLATES, ...templateState().templates]
    const items = all.filter((tpl) => {
      if (tpl.source === 'tenant' && tpl.tenant !== tenant) return false
      if (kind && tpl.kind !== kind) return false
      if (source && tpl.source !== source) return false
      return true
    })
    return page(
      items.map(({ tenant: _t, ...rest }) => rest),
      query,
    )
  }),
  route('get', '/v1/templates/{template_id}', ({ params, tenant }) => {
    const found = templateState().templates.find((tpl) => tpl.id === params.template_id && (tpl.source === 'gallery' || tpl.tenant === tenant))
    if (!found) throw new Fail(404, 'not_found', 'Template not found.')
    const { tenant: _t, ...rest } = found
    return rest
  }),
  route(
    'post',
    '/v1/templates/{template_id}/instantiate',
    ({ params, body, tenant }) => {
      const found = templateState().templates.find((tpl) => tpl.id === params.template_id && (tpl.source === 'gallery' || tpl.tenant === tenant))
      if (!found) throw new Fail(404, 'not_found', 'Template not found.')
      const m = membership(tenant)
      if (m.role === 'guest' && !m.tenant.policy.guests_create_resources) {
        throw new Fail(403, 'permission_denied', 'Guests cannot create projects in this space.', 'guests_create_resources')
      }
      const parent = findNode(body.parent_id, tenant)
      if (parent.kind !== 'folder') throw new Fail(422, 'validation_failed', 'Parent is not a folder.')
      if (parent.my_role !== 'edit' && parent.my_role !== 'manage') {
        throw new Fail(403, 'permission_denied', 'Creating a project needs edit on the folder.')
      }
      const name = placeName(parent.id, body.name, tenant, 'fail')
      const at = now()
      const projectId = newId()
      db.nodes.push({
        ...parent,
        id: projectId,
        parent_id: parent.id,
        name,
        kind: 'folder',
        type: 'project',
        head_version: null,
        size_bytes: 0,
        revision: 1,
        trashed_at: null,
        created_at: at,
        updated_at: at,
        created_by: byUser(),
        updated_by: byUser(),
        my_role: 'manage',
        my_can_share: true,
      })
      const declared = manifestPlaceholders(found.manifest)
      const provided = body.placeholders ?? {}
      const openPlaceholders = declared.filter((p) => !provided[p] || provided[p].length === 0)
      const setup: TemplateSetup = {
        id: newId(),
        template_id: found.id,
        template_version: body.version ?? found.version,
        project_id: projectId,
        state: 'running',
        steps: buildSteps(found, projectId, name),
        open_placeholders: openPlaceholders,
        created_by: byUser(),
        created_at: at,
      }
      const fail = templateState().nextFailure
      templateState().nextFailure = null
      templateState().setups.set(setup.id, {
        tenant,
        setup,
        failAt: fail ? { index: fail.stepIndex, message: fail.message } : undefined,
      })
      record('node.created', projectId, tenant, { name })
      return setup
    },
    { status: 202 },
  ),
  route('get', '/v1/template-setups/{setup_id}', ({ params, tenant }) => {
    const entry = templateState().setups.get(params.setup_id)
    if (!entry || entry.tenant !== tenant) throw new Fail(404, 'not_found', 'Template setup not found.')
    advanceSetup(entry)
    return entry.setup
  }),
]
