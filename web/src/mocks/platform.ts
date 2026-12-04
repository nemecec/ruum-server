// The mock of the platform admin console (card ADMIN-1, contracts/admin/openapi.yaml). Paths,
// bodies and answers are typed by the admin contract (src/api/admin-schema.d.ts). The signed-in
// person is not a platform admin unless a test (or `?mockPlatformAdmin=1` in the browser) says so,
// so the shell looks as before for everyone else. The state follows `db`: `resetDb()` makes a new
// `db`, and the next call starts anew.

import { http, HttpResponse, type HttpHandler } from 'msw'
import type { components } from '../api/admin-schema'
import { db, type MockDb } from './db'

type AdminTenant = components['schemas']['AdminTenant']
type Access = components['schemas']['AdminAccess']
type Change = components['schemas']['AppApprovalChange']

/** The `<issuer>#<subject>` of the mock sign-in. */
export const MOCK_SIGN_IN_ID = 'https://id.ruum.localhost#ada-google'

type State = { admin: boolean; staleSignIn: boolean; tenants: AdminTenant[]; changes: { tenant: string; change: Change }[] }

const states = new WeakMap<MockDb, State>()

function state(): State {
  let s = states.get(db)
  if (!s) {
    const tenants: AdminTenant[] = db.tenants.map(({ tenant }) => {
      const owners = db.members
        .filter((m) => m.tenant_id === tenant.id && m.role === 'owner')
        .map((m) => ({ user_id: m.user_id, display_name: m.display_name, email: m.email }))
      return {
        id: tenant.id,
        name: tenant.name,
        kind: tenant.kind,
        plan: tenant.plan,
        region: tenant.region,
        created_at: tenant.created_at,
        app_slug: tenant.kind === 'personal' ? 'ws-s65t4m' : null,
        app_approval: { public_apps: false, custom_domains: false },
        owners: owners.slice(0, 3),
        owner_count: owners.length,
      }
    })
    tenants.push(
      {
        id: '0190a000-0000-7000-8000-000000000004',
        name: 'Tallinn Bakery',
        kind: 'team',
        plan: 'team',
        region: 'hel1',
        created_at: '2026-11-20T10:00:00Z',
        app_slug: 'tallinn-bakery',
        app_approval: { public_apps: true, custom_domains: false },
        owners: [{ user_id: '0190a000-0000-7000-8000-0000000000e1', display_name: 'Mari Tamm', email: 'mari@example.ee' }],
        owner_count: 3,
      },
      // Another person with the same name as Ada (card ADMIN-2, backlog P-151): told apart by the
      // email, the app address and the ID.
      {
        id: '0190a000-0000-7000-8000-00000000a9e2',
        name: 'Ada Lovelace',
        kind: 'personal',
        plan: 'free',
        region: 'hel1',
        created_at: '2026-11-12T09:00:00Z',
        app_slug: null,
        app_approval: { public_apps: false, custom_domains: false },
        owners: [{ user_id: '0190a000-0000-7000-8000-0000000000e2', display_name: 'Ada Lovelace', email: 'ada.lovelace@example.org' }],
        owner_count: 1,
      },
      // An owner whose email is not verified: the console shows the name only.
      {
        id: '0190a000-0000-7000-8000-00000000b7c3',
        name: 'Jaan Kask',
        kind: 'personal',
        plan: 'free',
        region: 'hel1',
        created_at: '2026-11-25T09:00:00Z',
        app_slug: null,
        app_approval: { public_apps: false, custom_domains: false },
        owners: [{ user_id: '0190a000-0000-7000-8000-0000000000e3', display_name: 'Jaan Kask', email: null }],
        owner_count: 1,
      },
    )
    s = { admin: false, staleSignIn: false, tenants: tenants.sort((a, b) => a.id.localeCompare(b.id)), changes: [] }
    states.set(db, s)
  }
  return s
}

/** Makes the signed-in person a platform admin, or not (tests; the browser's `?mockPlatformAdmin=1`). */
export function setPlatformAdmin(admin: boolean): void {
  state().admin = admin
}

/** The admin's sign-in is older than an hour: changes answer `platform_admin_sign_in_again` (tests). */
export function setStaleSignIn(stale: boolean): void {
  state().staleSignIn = stale
}

/** The changes the console sent, oldest first (tests). */
export function platformChanges(): { tenant: string; change: Change }[] {
  return state().changes
}

function fail(status: number, code: string, message: string, hint?: string) {
  return HttpResponse.json({ error: { code, message, ...(hint ? { hint } : {}) } }, { status })
}

function csrfOk(request: Request): boolean {
  const cookie = typeof document === 'undefined' ? undefined : document.cookie.split('; ').find((c) => c.startsWith('ruum_csrf='))
  return Boolean(cookie) && request.headers.get('Ruum-Csrf') === cookie!.slice('ruum_csrf='.length)
}

const notAdmin = () => fail(403, 'permission_denied', 'Only a Ruum platform admin can use the admin console.', 'platform_admin_required')

export function platformHandlers(): HttpHandler[] {
  return [
    http.get('/v1/platform/access', () => {
      if (!db.signedIn) return fail(401, 'unauthenticated', 'Sign in first.')
      const body: Access = { platform_admin: state().admin, sign_in_identity: MOCK_SIGN_IN_ID }
      return HttpResponse.json(body)
    }),
    http.get('/v1/platform/tenants', ({ request }) => {
      if (!db.signedIn) return fail(401, 'unauthenticated', 'Sign in first.')
      if (!state().admin) return notAdmin()
      if (request.headers.has('Ruum-Tenant')) return fail(422, 'validation_failed', 'The console takes no Ruum-Tenant header.')
      const q = new URL(request.url).searchParams
      const limit = Math.min(Math.max(Number(q.get('limit') ?? 50) || 50, 1), 200)
      const cursor = q.get('cursor')
      const items = state().tenants.filter((t) => !cursor || t.id > cursor)
      const pageItems = items.slice(0, limit)
      const next = items.length > limit ? pageItems[pageItems.length - 1].id : null
      return HttpResponse.json({ items: pageItems, next_cursor: next })
    }),
    http.patch('/v1/platform/tenants/:tenantId/app-approval', async ({ request, params }) => {
      if (!db.signedIn) return fail(401, 'unauthenticated', 'Sign in first.')
      if (!state().admin) return notAdmin()
      if (!csrfOk(request)) return fail(403, 'permission_denied', 'The Ruum-Csrf header is missing or wrong.')
      if (request.headers.has('Ruum-Tenant')) return fail(422, 'validation_failed', 'The console takes no Ruum-Tenant header.')
      if (state().staleSignIn)
        return fail(403, 'permission_denied', 'Changes in the admin console need a sign-in from the last hour.', 'platform_admin_sign_in_again')
      const body = (await request.json()) as Change
      const allowed = new Set(['public_apps', 'custom_domains', 'reason'])
      const reason = typeof body.reason === 'string' ? body.reason.trim() : ''
      if (
        Object.keys(body).some((k) => !allowed.has(k)) ||
        (body.public_apps === undefined && body.custom_domains === undefined) ||
        !reason ||
        reason.length > 500
      ) {
        return fail(422, 'validation_failed', 'Give public_apps or custom_domains, and a reason.')
      }
      const t = state().tenants.find((x) => x.id === params.tenantId)
      if (!t) return fail(404, 'not_found', 'Tenant not found.')
      if (body.public_apps !== undefined) t.app_approval.public_apps = body.public_apps
      if (body.custom_domains !== undefined) t.app_approval.custom_domains = body.custom_domains
      state().changes.push({ tenant: t.id, change: body })
      return HttpResponse.json(t)
    }),
  ]
}
