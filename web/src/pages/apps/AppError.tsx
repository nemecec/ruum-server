// The people's copy of the app answers that carry a hint (copy.md 3.9, "Step errors" and Settings).
// The hint names the cause exactly (`public_apps_not_allowed`, decision 22), so the page can say
// what to do instead of the generic copy of the error code. Any other error goes to the shared
// error note (ERR-1 owns it), which keeps its "Details".

import { RuumApiError } from '../../api/client'
import { ErrorNote, Note } from '../../ui'
import { t } from '../../i18n'

/** The copy for an app error, or `null` when the shared error note says it best. */
export function appErrorText(e: unknown, space: string, deploy = false): string | null {
  if (!(e instanceof RuumApiError)) return null
  switch (e.hint) {
    case 'public_apps_not_allowed':
      return t('apps.error.publicNotApproved', { space })
    case 'tenant_admin_required':
      return t('apps.error.publicNotOwner', { space })
    case 'slug_retired':
      return t('apps.error.slugRetired')
    case 'binding_not_allowed':
      return t('apps.error.bindingNotAllowed')
    case 'secret_missing':
      return t('apps.error.secretMissing')
    case 'approval_stale':
      return t('apps.error.stale')
  }
  if (e.code === 'plan_limit_reached') return t('apps.error.planLimit')
  if (e.code === 'payload_too_large') return t('apps.error.tooLarge')
  // A bad app.yaml or source: the message names the place (`/bindings/db`, `/source/kind`).
  if (deploy && e.code === 'validation_failed' && e.status === 422) return t('apps.error.manifest', { message: e.message })
  return null
}

/** `deploy`: the error of a new preview, where a `validation_failed` is about app.yaml or the source. */
export function AppErrorNote({ error, space, deploy }: { error: unknown; space: string; deploy?: boolean }) {
  if (!error) return null
  const text = appErrorText(error, space, deploy)
  if (!text) return <ErrorNote error={error} />
  return (
    <Note tone="danger" role="alert">
      {text}
    </Note>
  )
}
