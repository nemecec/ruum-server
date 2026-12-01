import { Navigate, useLocation, useParams } from 'react-router'
import { useApi } from '../../api/useApi'
import { useTenant } from '../../app/tenant'
import { Loading, PageBody } from '../../ui'
import { ItemPage } from '../files/ItemPage'
import { getNode } from './api'
import { databasePath, isDatabaseNode } from './helpers'

/**
 * The item page, and the give-access link of the server: the hint of `403 write_grant_required`
 * is `/t/<space>/item/<id>?give=...` (`grant_prompt_url`), so a database node with `?give=` goes
 * to its Agent access tab with the same query, where the prompt opens prefilled. Every other item
 * page is the item page as before.
 */
export function ItemRoute() {
  const { search } = useLocation()
  return new URLSearchParams(search).has('give') ? <GiveLink search={search} /> : <ItemPage />
}

function GiveLink({ search }: { search: string }) {
  const { nodeId = '' } = useParams()
  const { tenant } = useTenant()
  const node = useApi(() => getNode(tenant.id, nodeId).catch(() => null), [tenant.id, nodeId])
  if (node.loading && node.data === undefined)
    return (
      <PageBody>
        <Loading />
      </PageBody>
    )
  if (node.data && isDatabaseNode(node.data)) return <Navigate to={`${databasePath(node.data.tenant_id, node.data.id, 'access')}${search}`} replace />
  return <ItemPage />
}
