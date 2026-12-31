// Settings, "Log fields" (backlog T-557): each field that the app records, who sees its values, and
// whether a person confirmed its class. People who manage the app confirm a field here, or change a
// class that they or somebody else confirmed before. Names come from the app's code: text only.

import { useRef, useState } from 'react'
import { usePagedApi } from '../../api/usePagedApi'
import { t } from '../../i18n'
import { Badge, Button, Card, Code, ErrorNote, List, ListEmpty, ListRow, Loaded, LoadMore, Note, Row, shownName, Stack, Text, UntrustedNote, useToast } from '../../ui'
import { confirmTelemetryFields, listTelemetryFields, type App, type TelemetryField } from './api'
import { confirmable, firstChoice, suggestionCounts, TelemetryFieldChoice } from './TelemetryFieldChoice'

export function LogFieldsCard({ app }: { app: App }) {
  const fields = usePagedApi<TelemetryField>((cursor) => listTelemetryFields(app.node.id, { cursor }), [app.node.id])
  const canManage = Boolean(app.my_permissions?.configure)
  return (
    <Card aria-labelledby="log-fields-title">
      <Stack gap={3}>
        <h2 id="log-fields-title">{t('apps.fields.title')}</h2>
        <Loaded state={fields}>
          {({ items }) => (
            <>
              {items.length > 0 && <Text tone="muted">{t('apps.fields.help')}</Text>}
              {!canManage && items.some((f) => !f.confirmed && confirmable(f).length > 0) && <Note>{t('apps.approvals.telemetryNeedsManage')}</Note>}
              {canManage && items.some((f) => f.suggested_class && confirmable(f).length > 0) && (
                <UntrustedNote>{t('apps.fields.untrustedMark')}</UntrustedNote>
              )}
              <List aria-labelledby="log-fields-title">
                {items.length === 0 && <ListEmpty>{t('apps.fields.empty')}</ListEmpty>}
                {items.map((field) => (
                  <LogFieldRow key={`${field.kind}:${field.field}`} appId={app.node.id} canManage={canManage} field={field} />
                ))}
              </List>
            </>
          )}
        </Loaded>
        <LoadMore state={fields} />
      </Stack>
    </Card>
  )
}

function LogFieldRow({ appId, canManage, field }: { appId: string; canManage: boolean; field: TelemetryField }) {
  const { toast } = useToast()
  // The server's answer to a confirmation: the list keeps its pages.
  const [saved, setSaved] = useState<TelemetryField>()
  const f = saved ?? field
  const [choice, setChoice] = useState(() => firstChoice(field))
  const [changing, setChanging] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const row = useRef<HTMLDivElement>(null)
  const name = shownName(f.field)
  const classes = confirmable(f)
  // Ruum records a metric label only when a person confirmed it as Normal.
  const omitted = f.kind === 'metric_label' && (!f.confirmed || f.class !== 'normal')
  // A label with a name of the platform's deny-list: nobody can confirm it, so nothing waits.
  const never = classes.length === 0
  const status = !f.confirmed ? 'apps.fields.unconfirmed' : suggestionCounts(f) ? 'apps.fields.suggestionCounts' : 'apps.fields.confirmed'
  const choosing = canManage && !never && (changing || !f.confirmed)

  function change() {
    setChoice(f.class)
    setChanging(true)
  }

  /** Ends a choice. The button that had the focus goes away, so the focus moves to the row. */
  function done() {
    setChanging(false)
    setError(undefined)
    row.current?.focus()
  }

  async function confirm() {
    if (!choice) return
    setBusy(true)
    setError(undefined)
    try {
      const result = await confirmTelemetryFields(appId, [{ kind: f.kind, field: f.field, class: choice }])
      setSaved(result.items.find((item) => item.field === f.field && item.kind === f.kind))
      toast(t('apps.fields.saved', { name }))
      done()
    } catch (e) {
      setError(e)
    } finally {
      setBusy(false)
    }
  }

  return (
    <ListRow block>
      <div ref={row} tabIndex={-1}>
        <Stack gap={2}>
          <Row gap={2}>
            <Code>{name}</Code>
            <Text size="sm">{t('apps.fields.kind', { kind: f.kind })}</Text>
            {!never && <Badge>{t(status)}</Badge>}
          </Row>
          <Text size="sm">{never ? t('apps.approvals.telemetryLabelNever') : t('apps.fields.visibility', { cls: omitted ? 'omitted' : f.class })}</Text>
          {choosing && (
            <>
              <TelemetryFieldChoice f={f} name={`settings-${f.kind}-${f.field}`} value={choice} disabled={busy} onChange={setChoice} />
              <ErrorNote error={error} />
              <Row>
                <Button aria-label={t('apps.fields.confirm', { name })} disabled={busy || choice === null} busy={busy} onClick={() => void confirm()}>
                  {t('apps.fields.confirmShort')}
                </Button>
                {changing && (
                  <Button variant="quiet" disabled={busy} onClick={done}>
                    {t('ui.cancel')}
                  </Button>
                )}
              </Row>
            </>
          )}
          {canManage && !choosing && classes.length > 1 && (
            <Row>
              <Button size="sm" aria-label={t('apps.fields.change', { name })} onClick={change}>
                {t('apps.new.change')}
              </Button>
            </Row>
          )}
        </Stack>
      </div>
    </ListRow>
  )
}
