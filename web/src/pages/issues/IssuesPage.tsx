// Project / folder / space Issues page (`/t/<space>/issues`, optional `?within=<folderId>&view=board`).
// Card U-4a, docs/ux/apps/README.md "Pages and URLs".

import { Link, useSearchParams } from 'react-router'
import { useApi } from '../../api/useApi'
import { tenantPath, useTenant } from '../../app/tenant'
import { t } from '../../i18n'
import { Breadcrumbs, Crumb, CurrentCrumb, shownName, Stack } from '../../ui'
import { loadAncestors } from '../files/api'
import { loadTargetFolder } from './api'
import { canFileInFolder } from './helpers'
import { IssuesView } from './IssuesView'

export function IssuesPage() {
  const { tenant } = useTenant()
  const [params, setParams] = useSearchParams()
  const within = params.get('within') || undefined
  const initialView = params.get('view') === 'board' ? 'board' : 'list'

  const folderState = useApi(async () => {
    const folder = await loadTargetFolder(within)
    if (!folder) return { folder: null, ancestors: [] }
    const ancestors = within ? await loadAncestors(folder) : []
    return { folder, ancestors }
  }, [tenant.id, within])

  const folder = folderState.data?.folder ?? null
  const ancestors = folderState.data?.ancestors ?? []
  const canFile = canFileInFolder(folder?.my_role)
  const folderName = folder ? (folder.parent_id ? folder.name : t('shell.nav.files')) : undefined

  function onViewChange(view: 'list' | 'board') {
    const next = new URLSearchParams(params)
    if (view === 'board') next.set('view', 'board')
    else next.delete('view')
    setParams(next, { replace: true })
  }

  return (
    <Stack gap={4}>
      {ancestors.length > 0 && (
        <Breadcrumbs>
          {ancestors.map((a) => {
            const label = a.parent_id ? shownName(a.name) : t('shell.nav.files')
            return (
              <Crumb key={a.id}>
                <Link to={a.parent_id ? tenantPath(tenant.id, 'files', a.id) : tenantPath(tenant.id, 'files')}>{label}</Link>
              </Crumb>
            )
          })}
          <CurrentCrumb>{t('issues.title')}</CurrentCrumb>
        </Breadcrumbs>
      )}
      <h1>{within && folder?.parent_id ? t('issues.folderTitle', { folder: shownName(folder.name) }) : t('issues.title')}</h1>
      <IssuesView
        tenantId={tenant.id}
        within={within}
        canFile={canFile}
        fileFolderId={folder?.id}
        fileFolderName={folderName}
        fileFolderRole={folder?.my_role}
        initialView={initialView}
        onViewChange={onViewChange}
      />
    </Stack>
  )
}
