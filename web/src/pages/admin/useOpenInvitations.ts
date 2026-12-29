import { useCallback, useEffect, useState } from 'react'
import { client, unwrap, type Schemas } from '../../api/client'

type Invitation = Schemas['Invitation']

/**
 * All open invitations of a space, over all pages; null while they load, `unknown` when they cannot
 * be read. Nothing may wait for them. `drop` takes out one that was cancelled. Without a tenant it
 * reads nothing.
 */
export function useOpenInvitations(tenantId: string | null) {
  // With the tenant they belong to: after a switch of the space the old ones never count.
  const [read, setRead] = useState<{ tenantId: string; items: Invitation[] | 'unknown' } | null>(null)
  const [version, setVersion] = useState(0)
  useEffect(() => {
    if (!tenantId) return
    const id = tenantId
    const controller = new AbortController()
    async function readAll() {
      const all: Invitation[] = []
      let cursor: string | null | undefined
      do {
        const page: Schemas['InvitationPage'] = await unwrap(
          client.GET('/v1/tenants/{tenant_id}/invitations', {
            params: { path: { tenant_id: id }, query: cursor ? { cursor, limit: 1000 } : { limit: 1000 } },
            signal: controller.signal,
          }),
        )
        all.push(...page.items)
        cursor = page.next_cursor
      } while (cursor && !controller.signal.aborted)
      return all
    }
    readAll().then(
      (items) => !controller.signal.aborted && setRead({ tenantId: id, items }),
      () => !controller.signal.aborted && setRead({ tenantId: id, items: 'unknown' }),
    )
    return () => controller.abort()
  }, [tenantId, version])
  const reload = useCallback(() => setVersion((v) => v + 1), [])
  const drop = useCallback(
    (id: string) => setRead((now) => (now && now.items !== 'unknown' ? { ...now, items: now.items.filter((i) => i.id !== id) } : now)),
    [],
  )
  return { items: read && read.tenantId === tenantId ? read.items : null, reload, drop }
}
