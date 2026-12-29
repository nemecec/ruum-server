import { t } from '../../i18n'
import { shownName } from '../../ui/untrusted/hidden'

/** History, dry runs and redacted deployment reads can omit the names. */
export function migrationResult(run: { name: string; closed_to_public?: string[]; binding?: string }): string | null {
  if (!run.closed_to_public?.length) return null
  return t('database.migration.closed', {
    migration: run.binding ? `${shownName(run.binding)}/${shownName(run.name)}` : shownName(run.name),
    objects: run.closed_to_public.map(shownName).join(', '),
  })
}
