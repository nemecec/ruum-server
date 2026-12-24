import { useNavigate } from 'react-router'
import { tenantPath } from '../../app/tenant'
import { t } from '../../i18n'
import { ConfirmButton, Note } from '../../ui'
import { trashNodes, type Node } from './api'

/** Failed typed items count until purged. Use the usual trash and delete-for-good flow. */
export function FailedItem({ node }: { node: Node }) {
  const navigate = useNavigate()
  return (
    <Note
      tone="danger"
      action={node.my_role === 'manage' && (
        <ConfirmButton
          label={t('files.toTrash')}
          title={t('files.trashApp.title', { name: node.name })}
          message={t('files.failed.delete')}
          confirmLabel={t('files.toTrash')}
          danger
          onConfirm={async () => {
            await trashNodes([node])
            navigate(tenantPath(node.tenant_id, 'trash'))
          }}
        />
      )}
    >
      {t(node.type === 'database' ? 'files.failed.databaseCopy' : 'files.failed.app')}
    </Note>
  )
}
