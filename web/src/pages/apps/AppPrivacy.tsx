// What an app records about its visitors, and the paragraph for its privacy notice (card
// CONSENT-1; the person's decision 7 of 2026-12-22; docs/ux/apps/copy.md A15 "Errors and
// privacy"). The paragraph says what the app's settings do now, with the days of the space's plan.

import { useState, type FormEvent } from 'react'
import { client, unwrap } from '../../api/client'
import { useApi } from '../../api/useApi'
import { useTenant } from '../../app/tenant'
import { Actions, Button, Card, CopyField, Field, Fieldset, Loading, Note, Radio, Select, shownName, Stack, Text, useToast } from '../../ui'
import { t } from '../../i18n'
import { updateSettings, type App } from './api'
import { AppErrorNote } from './AppError'

type Mode = 'privacy' | 'full'

/** The usual choices for the encrypted copy; the server takes 0 to 30. */
const RAW_DAYS = [0, 1, 3, 7, 14, 28]

/** The longest life of the encrypted copy: the daily clean-up takes a record up to a day early. */
const copyDays = (logDays: number) => Math.max(1, logDays - 1)

/**
 * The paragraph for these settings. Every sentence is true for them: change it with the code. The
 * encrypted copy is in the log records, so it never lives longer than they do.
 */
export function noticeText(mode: Mode, rawDays: number, logDays: number): string {
  return [
    t('apps.privacy.notice.errors'),
    t('apps.privacy.notice.signedIn'),
    ...(mode === 'full' ? [t('apps.privacy.notice.full')] : []),
    t('apps.privacy.notice.cookies'),
    ...(rawDays > 0 ? [t('apps.privacy.notice.raw', { days: Math.min(rawDays, copyDays(logDays)) })] : []),
    t('apps.privacy.notice.deleted', { days: logDays }),
  ].join(' ')
}

/** How long the space's plan keeps log records: the paragraph needs it. */
export type LogDays = { days: number | undefined; failed: boolean; retry: () => void }

/** Reads [`LogDays`]; `wanted` false reads nothing. */
export function useLogDays(tenantId: string, wanted = true): LogDays {
  const limits = useApi(
    () =>
      wanted
        ? unwrap(client.GET('/v1/tenants/{tenant_id}/limits', { params: { path: { tenant_id: tenantId } } }))
        : Promise.resolve(null),
    [tenantId, wanted],
  )
  const days = limits.data?.limits.apps?.telemetry_days
  return { days, failed: wanted && days === undefined && !limits.loading, retry: limits.reload }
}

/** The paragraph with a copy button. Without the plan's days there is none: a wrong number is worse. */
function PrivacyParagraph({ mode, rawDays, log }: { mode: Mode; rawDays: number; log: LogDays }) {
  if (log.days !== undefined) {
    return <CopyField wrap mono={false} label={t('apps.privacy.notice')} value={noticeText(mode, rawDays, log.days)} />
  }
  if (!log.failed) return <Loading />
  return (
    <Note tone="warning" action={<Button onClick={log.retry}>{t('common.tryAgain')}</Button>}>
      {t('apps.privacy.notice.failed')}
    </Note>
  )
}

/**
 * What the person who opens an app to everyone must know. The caller lets the person go on only
 * when `log.days` is there: then the paragraph was on the screen.
 */
export function PublicPrivacy({ app, log }: { app: App; log: LogDays }) {
  return (
    <Stack gap={2}>
      <Text>{t('apps.privacy.public')}</Text>
      <Text>{t('apps.privacy.ownCookies')}</Text>
      <PrivacyParagraph mode={app.settings.telemetry_mode ?? 'privacy'} rawDays={app.settings.raw_copy_days ?? 0} log={log} />
    </Stack>
  )
}

/** Settings, "Errors and privacy". */
export function PrivacyCard({ app, onChanged }: { app: App; onChanged: () => void }) {
  const { tenant } = useTenant()
  const { toast } = useToast()
  const savedMode = app.settings.telemetry_mode ?? 'privacy'
  const savedDays = app.settings.raw_copy_days ?? 0
  const [mode, setMode] = useState<Mode>(savedMode)
  const [rawDays, setRawDays] = useState(savedDays)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const canChange = Boolean(app.my_permissions?.configure)
  const dirty = mode !== savedMode || rawDays !== savedDays
  const log = useLogDays(tenant.id)
  // No longer than the records that hold the copy.
  const choices = [...new Set([...RAW_DAYS.filter((d) => log.days !== undefined && d <= copyDays(log.days)), savedDays])].sort((a, b) => a - b)

  async function save(e: FormEvent) {
    e.preventDefault()
    setBusy(true)
    setError(undefined)
    try {
      await updateSettings(app.node.id, {
        ...(mode !== savedMode ? { telemetry_mode: mode } : {}),
        ...(rawDays !== savedDays ? { raw_copy_days: rawDays } : {}),
      })
      toast(t('apps.settings.saved'))
      onChanged()
    } catch (err) {
      setError(err)
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card aria-labelledby="privacy-title">
      <Stack as="form" gap={3} onSubmit={save}>
        <h2 id="privacy-title">{t('apps.privacy')}</h2>
        <Fieldset legend={t('apps.privacy.mode')}>
          <Radio
            name="telemetry-mode"
            checked={mode === 'privacy'}
            disabled={!canChange}
            onChange={() => setMode('privacy')}
            label={t('apps.privacy.mode.privacy')}
          />
          <Text size="sm" tone="muted">
            {t('apps.privacy.mode.privacyHelp')}
          </Text>
          <Radio
            name="telemetry-mode"
            checked={mode === 'full'}
            disabled={!canChange}
            onChange={() => setMode('full')}
            label={t('apps.privacy.mode.full')}
          />
          <Text size="sm" tone="muted">
            {t('apps.privacy.mode.fullHelp')}
          </Text>
        </Fieldset>
        <Field label={t('apps.privacy.raw')} hint={t('apps.privacy.raw.help')}>
          <Select value={String(rawDays)} disabled={!canChange || busy || log.days === undefined} onChange={(e) => setRawDays(Number(e.target.value))} width="auto">
            {choices.map((d) => (
              <option key={d} value={d}>
                {d === 0 ? t('apps.privacy.raw.off') : t('apps.privacy.raw.days', { days: d })}
              </option>
            ))}
          </Select>
        </Field>
        <PrivacyParagraph mode={mode} rawDays={rawDays} log={log} />
        {dirty && <Text size="sm">{t('apps.privacy.notice.unsaved')}</Text>}
        <Note>{t('apps.privacy.ownCookies')}</Note>
        {!canChange && (
          <Text tone="muted" size="sm">
            {t('apps.settings.readOnly', { app: shownName(app.node.name) })}
          </Text>
        )}
        <AppErrorNote error={error} space={tenant.name} />
        {canChange && (
          <Actions align="start">
            <Button type="submit" variant="primary" busy={busy} disabled={busy || !dirty}>
              {t('apps.privacy.save')}
            </Button>
          </Actions>
        )}
      </Stack>
    </Card>
  )
}
