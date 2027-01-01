import { Link } from 'react-router'
import { useApi } from '../../api/useApi'
import { useNavPlace } from '../../app/navPlace'
import { tenantPath, useTenant } from '../../app/tenant'
import { t } from '../../i18n'
import { Breadcrumbs, Crumb, CurrentCrumb, shownName } from '../../ui'
import { loadAncestors, type Node } from './api'

/**
 * The way back from the page of a file or a database (design-system 4.3): the folders above it that
 * the person can open, or "Shared with me" when there is none. The navigation marks the same place.
 *
 * `folders` is not set while they load. `failed`: they could not be read, so nobody knows whether
 * the person may open them; the way back is then only "Files", and it says nothing about a folder.
 */
export function ItemCrumbs({ folders, failed, name }: { folders?: Node[]; failed?: boolean; name?: string }) {
  const { tenant } = useTenant()
  const shared = !failed && folders?.length === 0
  useNavPlace(shared ? 'shared' : failed || folders ? 'files' : null)
  return (
    <Breadcrumbs>
      {shared && (
        <Crumb>
          <Link to={tenantPath(tenant.id, 'shared')}>{t('shell.nav.shared')}</Link>
        </Crumb>
      )}
      {failed && (
        <Crumb>
          <Link to={tenantPath(tenant.id, 'files')}>{t('shell.nav.files')}</Link>
        </Crumb>
      )}
      {!failed &&
        folders?.map((f) => (
          <Crumb key={f.id}>
            <Link to={f.parent_id ? tenantPath(f.tenant_id, 'files', f.id) : tenantPath(f.tenant_id, 'files')}>
              {f.parent_id ? shownName(f.name) : t('shell.nav.files')}
            </Link>
          </Crumb>
        ))}
      {name && <CurrentCrumb>{shownName(name)}</CurrentCrumb>}
    </Breadcrumbs>
  )
}

/** The breadcrumbs of `node`, which reads its folders itself. */
export function ItemWayBack({ node }: { node: Node }) {
  const chain = useApi(() => loadAncestors(node), [node.id, node.parent_id])
  return <ItemCrumbs folders={chain.data?.slice(0, -1)} failed={chain.error !== undefined} name={node.name} />
}
