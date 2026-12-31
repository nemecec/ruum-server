// The typed client of the platform admin console (card ADMIN-1). Its types come from
// contracts/admin/openapi.yaml (src/api/admin-schema.d.ts, `npm run gen:api`), a contract of its
// own (decision 0006-17). It sends the same headers as the main client: the CSRF header and an
// idempotency key on writes, never the tenant header (the console spans spaces).

import createClient from 'openapi-fetch'
import { ruumHeaders } from './client'
import type { components, paths } from './admin-schema'

export type AdminSchemas = components['schemas']
export type AdminTenant = AdminSchemas['AdminTenant']
export type AdminAccess = AdminSchemas['AdminAccess']

export const adminClient = createClient<paths>({
  baseUrl: typeof window === 'undefined' ? '' : window.location.origin,
  credentials: 'same-origin',
  fetch: (request: Request) => globalThis.fetch(request),
})
adminClient.use(ruumHeaders)

/**
 * Whether the person is a platform admin, asked once per page load (the answer changes only when
 * the operator changes the server's list, and then the person reloads). A failed call counts as
 * "no" and is asked again next time.
 */
let access: Promise<AdminAccess> | null = null

export function platformAccess(): Promise<AdminAccess> {
  if (!access) {
    const asked = adminClient.GET('/v1/platform/access').then(({ data, response }) => {
      if (!response.ok || !data) throw new Error(`HTTP ${response.status}`)
      return data
    })
    access = asked
    asked.catch(() => {
      if (access === asked) access = null
    })
  }
  return access
}

/** Forgets the cached answer (`clearSession`, tests). */
export function resetPlatformAccess(): void {
  access = null
}
