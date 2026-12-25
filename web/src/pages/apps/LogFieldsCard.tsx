import { useState } from 'react'
import { usePagedApi } from '../../api/usePagedApi'
import { t } from '../../i18n'
import { Badge, Button, Card, Code, ErrorNote, List, ListEmpty, ListRow, Loaded, LoadMore, Row, shownName, Stack, Text, useToast } from '../../ui'
import { confirmTelemetryFields, listTelemetryFields, type App, type TelemetryField } from './api'
import { confirmable, firstChoice, TelemetryFieldChoice } from './TelemetryFieldChoice'

export function LogFieldsCard({ app }: { app: App }) {
  const fields = usePagedApi<TelemetryField>((cursor) => listTelemetryFields(app.node.id, { cursor }), [app.node.id])
  return (
    <Card aria-labelledby="log-fields-title">
      <Stack gap={3}>
        <h2 id="log-fields-title">{t('apps.fields.title')}</h2>
        <Loaded state={fields}>
          {({ items }) => (
            <List aria-labelledby="log-fields-title">
              {items.length === 0 && <ListEmpty>{t('apps.fields.empty')}</ListEmpty>}
              {items.map((field) => (
                <LogFieldRow key={`${field.kind}:${field.field}`} app={app} field={field} />
              ))}
            </List>
          )}
        </Loaded>
        <LoadMore state={fields} />
      </Stack>
    </Card>
  )
}

function LogFieldRow({ app, field }: { app: App; field: TelemetryField }) {
  const { toast } = useToast()
  const [saved, setSaved] = useState<TelemetryField>()
  const [choice, setChoice] = useState(() => firstChoice(field))
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const f = saved ?? field
  const name = shownName(f.field)
  const omitted = f.kind === 'metric_label' && (!f.confirmed || f.class !== 'normal')
  const canConfirm = app.my_permissions?.configure && !f.confirmed

  async function confirm() {
    if (!choice) return
    setBusy(true)
    setError(undefined)
    try {
      const result = await confirmTelemetryFields(app.node.id, [{ kind: f.kind, field: f.field, class: choice }])
      setSaved(result.items.find((item) => item.field === f.field && item.kind === f.kind))
      toast(t('apps.fields.saved', { name }))
    } catch (e) {
      setError(e)
    } finally {
      setBusy(false)
    }
  }

  return (
    <ListRow block>
      <Stack gap={2}>
        <Row gap={2}>
          <Code>{name}</Code>
          <Text size="sm">{t('apps.fields.kind', { kind: f.kind })}</Text>
          <Badge>{t(f.confirmed ? 'apps.fields.confirmed' : 'apps.fields.unconfirmed')}</Badge>
        </Row>
        <Text size="sm">{t('apps.fields.visibility', { cls: omitted ? 'omitted' : f.class })}</Text>
        {canConfirm && (
          <>
            <TelemetryFieldChoice f={f} name={`settings-${f.kind}-${f.field}`} value={choice} disabled={busy} onChange={setChoice} />
            <ErrorNote error={error} />
            {confirmable(f).length > 0 && (
              <Row>
                <Button disabled={busy || choice === null} busy={busy} onClick={() => void confirm()}>
                  {t('apps.fields.confirm', { name })}
                </Button>
              </Row>
            )}
          </>
        )}
      </Stack>
    </ListRow>
  )
}
