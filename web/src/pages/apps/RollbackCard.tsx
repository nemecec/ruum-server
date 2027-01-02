// Settings, "Go back by itself" (card U-W3C; docs/ux/apps/screens.md A15): whether Ruum goes back
// to an earlier version, or suggests it, when errors go up after a publish.

import { useState, type FormEvent } from 'react'
import { RuumApiError } from '../../api/client'
import { useTenant } from '../../app/tenant'
import { Actions, Button, Card, Checkbox, ErrorNote, shownName, Stack, Text, useToast } from '../../ui'
import { t } from '../../i18n'
import { updateSettings, type App } from './api'
import { appErrorText } from './AppError'

/** The server's default of `auto_rollback.error_rate_factor`. */
const DEFAULT_FACTOR = 3

export function RollbackCard({ app, onChanged }: { app: App; onChanged: () => void }) {
  const { tenant } = useTenant()
  const { toast } = useToast()
  const saved = app.settings.auto_rollback?.enabled ?? true
  const [enabled, setEnabled] = useState(saved)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const canChange = Boolean(app.my_permissions?.configure)

  async function save(e: FormEvent) {
    e.preventDefault()
    setBusy(true)
    setError(undefined)
    try {
      await updateSettings(app.node.id, { auto_rollback: { enabled } })
      toast(t('apps.settings.saved'))
      onChanged()
    } catch (err) {
      setError(err)
    } finally {
      setBusy(false)
    }
  }

  // The change waits for a publish that runs; after 30 s the server answers `409 conflict`.
  // An answer that names its own reason keeps its own words.
  const text =
    appErrorText(error, tenant.name) ??
    (error instanceof RuumApiError && error.status === 409 && error.code === 'conflict' ? t('apps.rollback.busy') : undefined)
  return (
    <Card aria-labelledby="rollback-title">
      <Stack as="form" gap={3} onSubmit={save}>
        <h2 id="rollback-title">{t('apps.rollback')}</h2>
        <Checkbox
          checked={enabled}
          disabled={!canChange || busy}
          aria-describedby="rollback-help"
          onChange={(e) => setEnabled(e.target.checked)}
          label={t('apps.rollback.label')}
        />
        <Stack gap={2} id="rollback-help">
          <Text size="sm" tone="muted">
            {t('apps.rollback.help', { factor: app.settings.auto_rollback?.error_rate_factor ?? DEFAULT_FACTOR })}
          </Text>
          <Text size="sm" tone="muted">
            {t('apps.rollback.unsure')}
          </Text>
        </Stack>
        {!canChange && (
          <Text tone="muted" size="sm">
            {t('apps.settings.readOnly', { app: shownName(app.node.name) })}
          </Text>
        )}
        <ErrorNote error={error} text={text} />
        {canChange && (
          <Actions align="start">
            <Button type="submit" variant="primary" busy={busy} disabled={busy || enabled === saved}>
              {t('apps.rollback.save')}
            </Button>
          </Actions>
        )}
      </Stack>
    </Card>
  )
}
