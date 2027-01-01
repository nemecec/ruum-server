// The people's copy of the app answers that carry a hint (copy.md 3.9, "Step errors" and Settings).
// The hint names the cause exactly (`public_apps_not_allowed`, decision 22), so the page can say
// what to do instead of the generic copy of the error code. Any other error goes to the shared
// error note (ERR-1 owns it), which keeps its "Details".

import { RuumApiError } from '../../api/client'
import { ErrorNote, shownName } from '../../ui'
import { t } from '../../i18n'

/**
 * The place in app.yaml that a problem names, when the sentence can say it. Names in app.yaml are
 * free text of its author (a header name, for example), so only a short path of plain names
 * passes; "/" and "" are the whole file and name no place. Details always have the full answer.
 */
function manifestPlace(pointer: unknown): string | null {
  if (typeof pointer !== 'string' || pointer.length > 80) return null
  return /^(\/[A-Za-z0-9_]{1,64}){1,6}$/.test(pointer) ? pointer : null
}

/**
 * The copy for an app error, or `null` when the shared error note says it best. The server's
 * `message` never goes into the sentence (rule R7); the error note shows it under "Details".
 * `folder`: the name of the folder of a new preview, for the copy of a folder without app.yaml.
 */
export function appErrorText(e: unknown, space: string, deploy = false, folder?: string): string | null {
  if (!(e instanceof RuumApiError) || e.status >= 500) return null
  switch (e.hint) {
    case 'public_apps_not_allowed':
      return t('apps.error.publicNotApproved', { space: shownName(space) })
    case 'custom_domains_not_allowed':
      return t('apps.domains.notApproved', { space: shownName(space) })
    case 'tenant_admin_required':
      return t('apps.error.publicNotOwner', { space: shownName(space) })
    case 'slug_retired':
      return t('apps.error.slugRetired')
    case 'binding_not_allowed':
      return t('apps.error.bindingNotAllowed')
    case 'secret_missing':
      return typeof e.details?.secret === 'string' && e.details.secret
        ? t('apps.error.secretMissingNamed', { name: shownName(e.details.secret) })
        : t('apps.error.secretMissing')
    case 'approval_stale':
      // This page is older than the server: it did not show all that the request names.
      return t(e.details?.reason === 'review_rules' ? 'apps.error.reviewRules' : 'apps.error.stale')
    case 'summary_stale':
      return t('apps.error.summaryStale')
  }
  if (e.code === 'plan_limit_reached' && e.details?.limit === 'always_on_apps') return t('apps.error.alwaysOnLimit')
  if (e.code === 'conflict' && e.details?.reason === 'space_busy') return t('apps.error.spaceBusy')
  if (e.code === 'plan_limit_reached') return t('apps.error.planLimit')
  if (e.code === 'payload_too_large') return t('apps.error.tooLarge')
  if (deploy && e.code === 'validation_failed' && e.status === 422) {
    if (e.hint === 'manifest_missing') return t('apps.error.noManifest', { folder: folder ? shownName(folder) : '', hasFolder: folder ? 'yes' : 'no' })
    if (e.hint === 'manifest_too_large') return t('apps.error.manifestLarge')
    if (e.hint === 'manifest_not_utf8') return t('apps.error.manifestEncoding')
    const invalid = e.hint === 'manifest_invalid' || (e.details?.stage === 'validate' &&
      (typeof e.details.code === 'string' || typeof e.details.line === 'number'))
    if (invalid) {
      const pointer = manifestPlace(e.details?.pointer)
      return pointer ? t('apps.error.manifestAt', { pointer }) : t('apps.error.manifestInvalid')
    }
    return t('apps.error.manifest')
  }
  return null
}

/** `deploy`: the error of a new preview, where a `validation_failed` is about app.yaml or the source. */
export function AppErrorNote({ error, space, deploy, folder }: { error: unknown; space: string; deploy?: boolean; folder?: string }) {
  if (!error) return null
  const text = appErrorText(error, space, deploy, folder)
  // The note keeps the code, the server's message and its hint under "Details" (rule R7).
  return <ErrorNote error={error} text={text ?? undefined} />
}
