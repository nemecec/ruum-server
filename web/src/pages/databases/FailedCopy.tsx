import { useNavigate } from 'react-router'
import { tenantPath } from '../../app/tenant'
import { t } from '../../i18n'
import { ConfirmButton, Note } from '../../ui'
import { trashNodes, type Node } from '../files/api'
import { shownName } from './helpers'

/**
 * A database copy that failed. It counts toward the plan until it is deleted for good (T-337), so
 * the note offers the usual way: the trash, and there Delete for good.
 */
export function FailedCopy({ node }: { node: Node }) {
  const navigate = useNavigate()
  return (
    <Note
      tone="danger"
      action={node.my_role === 'manage' && (
        <ConfirmButton
          label={t('files.toTrash')}
          title={t('files.trashApp.title', { name: shownName(node.name) })}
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
      {t('files.failed.databaseCopy')}
    </Note>
  )
}
