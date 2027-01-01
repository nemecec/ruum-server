import { Navigate, useNavigate, useParams } from 'react-router'
import { client, RuumApiError, unwrap } from '../../api/client'
import { useApi } from '../../api/useApi'
import { tenantPath, useTenant } from '../../app/tenant'
import { Loaded, PageBody, shownName, useToast } from '../../ui'
import { isNoAccess, trashNodes } from './api'
import { isIssueNode, issuePath } from '../issues/api'
import { EmailShareCheck } from './EmailShareCheck'
import { ItemCrumbs, ItemWayBack } from './ItemCrumbs'
import { NodeDetails } from './NodeDetails'
import { VersionsPanel } from './VersionsPanel'
import { useState } from 'react'
import { t } from '../../i18n'

/**
 * One item by its ID (`/t/<space>/item/<id>`): the page for a file that was opened by a link, also
 * one that was shared alone, whose folder the person cannot open. A folder goes to the file browser.
 */
export function ItemPage() {
  const { nodeId = '' } = useParams()
  const { tenant } = useTenant()
  return <Item key={`${tenant.id}/${nodeId}`} nodeId={nodeId} />
}

function Item({ nodeId }: { nodeId: string }) {
  const { tenant } = useTenant()
  const { toast } = useToast()
  const navigate = useNavigate()
  const [versions, setVersions] = useState(false)
  const node = useApi(() => unwrap(client.GET('/v1/nodes/{node_id}', { params: { path: { node_id: nodeId } } })), [nodeId])

  // A share email links here; a share to the person's email may need a bind check first.
  if (node.error instanceof RuumApiError && node.error.status === 404)
    return <EmailShareCheck nodeId={nodeId} tenantId={tenant.id} onRetry={node.reload} loading={node.loading} />
  const known = isNoAccess(node.error) ? undefined : node.data
  if (known?.kind === 'folder') return <Navigate to={tenantPath(known.tenant_id, 'files', known.id)} replace />
  if (known && isIssueNode(known)) return <Navigate to={issuePath(known.tenant_id, known.id)} replace />
  return (
    <PageBody narrow>
      {known ? <ItemWayBack node={known} /> : node.error ? <ItemCrumbs failed /> : null}
      <Loaded state={node}>
        {(n) =>
          versions ? (
            <VersionsPanel node={n} onClose={() => setVersions(false)} onRestored={node.reload} />
          ) : (
            <NodeDetails
              node={n}
              onChanged={node.reload}
              onShowVersions={() => setVersions(true)}
              onMove={() =>
                navigate(n.parent_id ? `${tenantPath(n.tenant_id, 'files', n.parent_id)}?node=${n.id}` : tenantPath(n.tenant_id, 'files'))
              }
              onTrash={async () => {
                const { undo } = await trashNodes([n])
                toast(t('files.trashed.one', { name: shownName(n.name) }), {
                  undo: async () => {
                    await undo()
                    node.reload()
                    return t('files.restored.one', { name: shownName(n.name) })
                  },
                })
                navigate(tenantPath(n.tenant_id, 'shared'))
              }}
            />
          )
        }
      </Loaded>
    </PageBody>
  )
}
