// Logs tab of an app (P-132, cards O-2, U-4c; docs/ux/apps/screens.md A7):
// filters by deployment, time window, level, origin and search query; "Look up a person"
// (`computeAppPseudonym`) that clears the typed value immediately and filters by stand-in;
// record details panel showing masked/pseudonym fields; and trace inspection (`getAppTrace`).
// Log lines and attributes are untrusted text and render as plain text only.

import { useMemo, useState, type FormEvent } from 'react'
import { RuumApiError } from '../../api/client'
import { useApi } from '../../api/useApi'
import { usePagedApi } from '../../api/usePagedApi'
import { formatDate, formatShortDate } from '../../components/format'
import { t } from '../../i18n'
import {
  Actions,
  Badge,
  Button,
  Card,
  Chip,
  Code,
  Dialog,
  ErrorNote,
  Fact,
  Facts,
  Field,
  List,
  ListEmpty,
  ListRow,
  Loaded,
  LoadMore,
  Note,
  revealHidden,
  Row,
  Select,
  shownName,
  Stack,
  Text,
  TextInput,
  Toolbar,
  type BadgeTone,
} from '../../ui'
import {
  computeAppPseudonym,
  getAppTrace,
  listTelemetryFields,
  searchAppLogs,
  type App,
  type Deployment,
  type LogLevel,
  type LogRecord,
  type TelemetryField,
} from './api'
import { formatLogTime, versionNumbers } from './status'
import { deploymentTitle } from './useAppData'

type TimeRange = '1h' | '24h' | '7d'
type OriginFilter = 'all' | 'backend' | 'frontend' | 'platform'
type LevelFilter = 'all' | LogLevel

const levelTone: Record<LogLevel, BadgeTone> = {
  trace: 'neutral',
  debug: 'neutral',
  info: 'primary',
  warn: 'warning',
  error: 'danger',
  fatal: 'danger',
}

function sinceIso(range: TimeRange, anchor: number): string {
  const ms = range === '1h' ? 3600_000 : range === '24h' ? 24 * 3600_000 : 7 * 24 * 3600_000
  return new Date(anchor - ms).toISOString()
}

export function AppLogsTab({ app, deployments }: { app: App; deployments: Deployment[] }) {
  if (!app.my_permissions?.read_telemetry) {
    return <Note>{t('apps.logs.noPermission', { app: shownName(app.node.name) })}</Note>
  }
  return <LogsViewer app={app} deployments={deployments} />
}

function LogsViewer({ app, deployments }: { app: App; deployments: Deployment[] }) {
  const numbers = useMemo(() => versionNumbers(deployments), [deployments])
  const [anchor, setAnchor] = useState(() => Date.now())
  const [deploymentId, setDeploymentId] = useState('')
  const [range, setRange] = useState<TimeRange>('1h')
  const [level, setLevel] = useState<LevelFilter>('all')
  const [origin, setOrigin] = useState<OriginFilter>('all')
  const [searchInput, setSearchInput] = useState('')
  const [appliedQuery, setAppliedQuery] = useState('')
  const [personStandIn, setPersonStandIn] = useState<string | null>(null)
  const [traceFilter, setTraceFilter] = useState<string | null>(null)
  const [selected, setSelected] = useState<LogRecord | null>(null)
  const [lookupOpen, setLookupOpen] = useState(false)
  const [openTraceId, setOpenTraceId] = useState<string | null>(null)

  const effectiveQ = personStandIn ?? (appliedQuery.trim() || undefined)
  const since = useMemo(() => sinceIso(range, anchor), [range, anchor])

  const logs = usePagedApi(
    (cursor) =>
      searchAppLogs(app.node.id, {
        deployment_id: deploymentId || undefined,
        since,
        level: level === 'all' ? undefined : level,
        origin: origin === 'all' ? undefined : origin,
        q: effectiveQ,
        trace_id: traceFilter ?? undefined,
        cursor,
        limit: 50,
      }),
    [app.node.id, deploymentId, since, level, origin, effectiveQ, traceFilter],
  )

  const hasFilters = Boolean(deploymentId || level !== 'all' || origin !== 'all' || appliedQuery.trim() || personStandIn || traceFilter)

  function clearAll() {
    setDeploymentId('')
    setLevel('all')
    setOrigin('all')
    setSearchInput('')
    setAppliedQuery('')
    setPersonStandIn(null)
    setTraceFilter(null)
    setSelected(null)
  }

  function submitSearch(e: FormEvent) {
    e.preventDefault()
    setPersonStandIn(null)
    setAppliedQuery(searchInput.trim())
  }

  return (
    <Stack gap={4}>
      <Card aria-labelledby="logs-controls-title">
        <Stack gap={3}>
          <Toolbar>
            <h2 id="logs-controls-title">{t('apps.tab.logs')}</h2>
            <Actions>
              <Button size="sm" onClick={() => setLookupOpen(true)}>
                {t('apps.logs.lookup.button')}
              </Button>
              <Button
                size="sm"
                icon="refresh"
                onClick={() => {
                  setAnchor(Date.now())
                  logs.reload()
                }}
              >
                {t('apps.logs.refresh')}
              </Button>
            </Actions>
          </Toolbar>

          <Row gap={3} align="end">
            <Field label={t('apps.logs.filter.deployment')}>
              <Select value={deploymentId} onChange={(e) => setDeploymentId(e.target.value)} width="auto">
                <option value="">{t('apps.logs.filter.allDeployments')}</option>
                {deployments.map((d) => (
                  <option key={d.id} value={d.id}>
                    {deploymentTitle(d, numbers)}
                  </option>
                ))}
              </Select>
            </Field>
            <Field label={t('apps.logs.filter.time')}>
              <Select value={range} onChange={(e) => setRange(e.target.value as TimeRange)} width="auto">
                <option value="1h">{t('apps.logs.range.1h')}</option>
                <option value="24h">{t('apps.logs.range.24h')}</option>
                <option value="7d">{t('apps.logs.range.7d')}</option>
              </Select>
            </Field>
            <Field label={t('apps.logs.filter.level')}>
              <Select value={level} onChange={(e) => setLevel(e.target.value as LevelFilter)} width="auto">
                <option value="all">{t('apps.logs.level.all')}</option>
                <option value="error">{t('apps.logs.level.error')}</option>
                <option value="warn">{t('apps.logs.level.warn')}</option>
                <option value="info">{t('apps.logs.level.info')}</option>
                <option value="debug">{t('apps.logs.level.debug')}</option>
              </Select>
            </Field>
            <Field label={t('apps.logs.filter.origin')}>
              <Select value={origin} onChange={(e) => setOrigin(e.target.value as OriginFilter)} width="auto">
                <option value="all">{t('apps.logs.origin.all')}</option>
                <option value="backend">{t('apps.logs.origin.backend')}</option>
                <option value="frontend">{t('apps.logs.origin.frontend')}</option>
                <option value="platform">{t('apps.logs.origin.platform')}</option>
              </Select>
            </Field>
          </Row>

          <Row as="form" gap={2} align="end" onSubmit={submitSearch}>
            <Field label={t('apps.logs.search')} grow>
              <TextInput
                type="search"
                value={searchInput}
                onChange={(e) => setSearchInput(e.target.value)}
                placeholder={t('apps.logs.searchPlaceholder')}
              />
            </Field>
            <Button type="submit">{t('apps.logs.searchButton')}</Button>
            {hasFilters && (
              <Button variant="quiet" onClick={clearAll}>
                {t('apps.logs.clearFilters')}
              </Button>
            )}
          </Row>

          {personStandIn && (
            <Note
              action={
                <Button size="sm" variant="quiet" onClick={() => setPersonStandIn(null)}>
                  {t('apps.logs.clear')}
                </Button>
              }
            >
              {t('apps.logs.lookup.showing', { standIn: shownName(personStandIn) })}
            </Note>
          )}

          {traceFilter && (
            <Note
              action={
                <Actions>
                  <Button size="sm" onClick={() => setOpenTraceId(traceFilter)}>
                    {t('apps.logs.openTrace')}
                  </Button>
                  <Button size="sm" variant="quiet" onClick={() => setTraceFilter(null)}>
                    {t('apps.logs.clear')}
                  </Button>
                </Actions>
              }
            >
              {t('apps.logs.traceFiltering', { traceId: shownName(traceFilter) })}
            </Note>
          )}
        </Stack>
      </Card>

      <Loaded state={logs} skeleton={4}>
        {({ items }) => (
          <List aria-label={t('apps.logs.listLabel')}>
            {items.length === 0 && (
              <ListEmpty>
                {personStandIn
                  ? t('apps.logs.emptyPerson', { standIn: shownName(personStandIn) })
                  : hasFilters
                    ? t('apps.logs.emptyFiltered')
                    : t('apps.logs.empty')}
              </ListEmpty>
            )}
            {items.map((record, i) => (
              <ListRow key={`${record.at}-${i}`} block current={selected === record}>
                <Row justify="between">
                  <Row gap={2}>
                    <Text as="span" mono size="sm" tone="muted" title={formatDate(record.at)}>
                      {formatLogTime(record.at)}
                    </Text>
                    <Badge tone={levelTone[record.level]}>{t('apps.logs.level.badge', { level: shownName(record.level) })}</Badge>
                    <Badge>{t('apps.logs.origin.badge', { origin: shownName(record.origin) })}</Badge>
                    {record.route && <Code>{shownName(record.route)}</Code>}
                  </Row>
                  <Button size="sm" variant="quiet" onClick={() => setSelected(selected === record ? null : record)}>
                    {selected === record ? t('apps.logs.hideDetails') : t('apps.logs.details')}
                  </Button>
                </Row>
                <Text mono size="sm">
                  {revealHidden(record.message)}
                </Text>
              </ListRow>
            ))}
          </List>
        )}
      </Loaded>

      <LoadMore state={logs} />

      {selected && (
        <LogRecordPanel
          record={selected}
          onFilterTrace={(id) => {
            setTraceFilter(id)
            setSelected(null)
          }}
          onOpenTrace={(id) => setOpenTraceId(id)}
          onClose={() => setSelected(null)}
        />
      )}

      {lookupOpen && (
        <LookupPersonDialog
          appId={app.node.id}
          onFound={(standIn) => {
            setPersonStandIn(standIn)
            setAppliedQuery('')
            setSearchInput('')
            setLookupOpen(false)
          }}
          onClose={() => setLookupOpen(false)}
        />
      )}

      {openTraceId && <TraceDialog appId={app.node.id} traceId={openTraceId} onClose={() => setOpenTraceId(null)} />}
    </Stack>
  )
}

function TelemetryValueView({ value }: { value: LogRecord['fields'][string] }) {
  if (value === null || value === undefined) return <Text as="span" tone="muted">—</Text>
  if (typeof value === 'object' && '$ruum' in value) {
    if (value.$ruum === 'hidden') {
      return <Chip kind="hidden">{t('apps.logs.hiddenField', { cls: shownName(value.class) })}</Chip>
    }
    if (value.$ruum === 'pseudonym') {
      return <Chip kind="standin">{shownName(value.id)}</Chip>
    }
  }
  return <Text as="span" mono>{revealHidden(String(value))}</Text>
}

function LogRecordPanel({
  record,
  onFilterTrace,
  onOpenTrace,
  onClose,
}: {
  record: LogRecord
  onFilterTrace: (traceId: string) => void
  onOpenTrace: (traceId: string) => void
  onClose: () => void
}) {
  const entries = Object.entries(record.fields)
  return (
    <Card aria-labelledby="log-record-title">
      <Stack gap={3}>
        <Toolbar>
          <h3 id="log-record-title">{t('apps.logs.recordTitle')}</h3>
          <Actions>
            <Button size="sm" variant="quiet" onClick={onClose}>
              {t('ui.close')}
            </Button>
          </Actions>
        </Toolbar>
        <Note>{t('apps.logs.untrustedNote')}</Note>
        <Text mono>{revealHidden(record.message)}</Text>
        <Facts>
          <Fact label={t('apps.logs.record.time')}>{formatShortDate(record.at)}</Fact>
          <Fact label={t('apps.logs.filter.level')}>{t('apps.logs.level.badge', { level: shownName(record.level) })}</Fact>
          <Fact label={t('apps.logs.filter.origin')}>{t('apps.logs.origin.badge', { origin: shownName(record.origin) })}</Fact>
          {record.route && (
            <Fact label={t('apps.logs.record.route')}>
              <Code>{shownName(record.route)}</Code>
            </Fact>
          )}
          {record.template && (
            <Fact label={t('apps.logs.record.template')}>
              <Code>{revealHidden(record.template)}</Code>
            </Fact>
          )}
        </Facts>
        {entries.length > 0 && (
          <Stack gap={2}>
            <h4>{t('apps.logs.fields')}</h4>
            <List aria-label={t('apps.logs.fields')}>
              {entries.map(([k, v]) => (
                <ListRow key={k}>
                  <Code>{shownName(k)}</Code>
                  <TelemetryValueView value={v} />
                </ListRow>
              ))}
            </List>
          </Stack>
        )}
        {record.trace_id && (
          <Actions align="start">
            <Button size="sm" onClick={() => onFilterTrace(record.trace_id!)}>
              {t('apps.logs.wholeRequest')}
            </Button>
            <Button size="sm" onClick={() => onOpenTrace(record.trace_id!)}>
              {t('apps.logs.openTrace')}
            </Button>
          </Actions>
        )}
      </Stack>
    </Card>
  )
}

/** Reads the telemetry fields of an app, at most 2,000 (backlog P-194). `more`: there are others. */
async function listAllTelemetryFields(appId: string): Promise<{ items: TelemetryField[]; more: boolean }> {
  const items: TelemetryField[] = []
  let cursor: string | undefined
  for (let i = 0; i < 20; i++) {
    const page = await listTelemetryFields(appId, { limit: 100, ...(cursor ? { cursor } : {}) })
    items.push(...page.items)
    if (!page.next_cursor) return { items, more: false }
    cursor = page.next_cursor
  }
  return { items, more: true }
}

/** "Look up a person" (APP-14, P-194): computes a stand-in once and clears the typed value immediately. */
function LookupPersonDialog({
  appId,
  onFound,
  onClose,
}: {
  appId: string
  onFound: (standIn: string) => void
  onClose: () => void
}) {
  const fields = useApi(() => listAllTelemetryFields(appId), [appId])
  const personalFields = useMemo(
    // Not metric labels: Ruum drops their values and never stores a stand-in.
    () => [...new Set((fields.data?.items ?? []).filter((f) => f.class === 'personal' && f.kind !== 'metric_label').map((f) => f.field))],
    [fields.data],
  )
  const [field, setField] = useState('')
  const [value, setValue] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()

  const selectedField = field && personalFields.includes(field) ? field : (personalFields[0] ?? '')
  const noPersonal = !fields.loading && !fields.error && personalFields.length === 0
  const ready = !fields.loading && !fields.error && personalFields.length > 0

  async function submit(e: FormEvent) {
    e.preventDefault()
    const sent = value.trim()
    if (!sent || !selectedField) return
    // Clear the typed personal value from state right away so it is never kept in memory.
    setValue('')
    setBusy(true)
    setError(undefined)
    try {
      const res = await computeAppPseudonym(appId, selectedField, sent)
      onFound(res.id)
    } catch (err) {
      if (err instanceof RuumApiError && err.code === 'rate_limited') {
        setError(new Error(t('apps.logs.lookup.rateLimited')))
      } else {
        setError(err)
      }
      setBusy(false)
    }
  }

  return (
    <Dialog title={t('apps.logs.lookup.title')} open onClose={() => !busy && onClose()}>
      <Stack as="form" gap={4} onSubmit={submit}>
        <Text tone="muted" size="sm">
          {t('apps.logs.lookup.help')}
        </Text>
        {fields.error ? (
          <ErrorNote error={fields.error} onRetry={fields.reload} />
        ) : noPersonal ? (
          <Note>{t('apps.logs.lookup.noPersonalFields')}</Note>
        ) : (
          <>
            <Field label={t('apps.logs.lookup.field')}>
              <Select value={selectedField} onChange={(e) => setField(e.target.value)} disabled={busy || fields.loading}>
                {personalFields.map((name) => (
                  <option key={name} value={name}>
                    {shownName(name)}
                  </option>
                ))}
              </Select>
            </Field>
            <Field label={t('apps.logs.lookup.value')}>
              <TextInput
                autoComplete="off"
                required
                value={value}
                disabled={busy}
                onChange={(e) => setValue(e.target.value)}
              />
            </Field>
          </>
        )}
        {fields.data?.more && <Note>{t('apps.logs.lookup.moreFields', { n: fields.data.items.length })}</Note>}
        <ErrorNote error={error} />
        <Actions>
          <Button onClick={onClose} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" variant="primary" busy={busy} disabled={busy || !ready || !value.trim()}>
            {t('apps.logs.lookup.submit')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}

function TraceDialog({ appId, traceId, onClose }: { appId: string; traceId: string; onClose: () => void }) {
  const trace = useApi(() => getAppTrace(appId, traceId), [appId, traceId])
  return (
    <Dialog title={t('apps.logs.traceTitle')} open size="md" onClose={onClose}>
      <Stack gap={4}>
        <Text size="sm" tone="muted">
          <Code>{shownName(traceId)}</Code>
        </Text>
        <Loaded state={trace} skeleton={3}>
          {(data) => (
            <List aria-label={t('apps.logs.traceSpans')}>
              {data.spans.length === 0 && <ListEmpty>{t('apps.logs.traceEmpty')}</ListEmpty>}
              {data.spans.map((span) => {
                const dur = Math.max(0, Date.parse(span.end) - Date.parse(span.start))
                return (
                  <ListRow key={span.span_id} block>
                    <Row justify="between">
                      <Row gap={2}>
                        <Text as="span" weight="strong" mono>
                          {span.opaque ? t('apps.logs.opaqueSpan', { app: shownName(span.app_name ?? span.app_id) }) : shownName(span.name)}
                        </Text>
                        <Badge tone={span.status === 'error' ? 'danger' : span.status === 'ok' ? 'success' : 'neutral'}>
                          {t('apps.logs.spanStatus', { status: shownName(span.status) })}
                        </Badge>
                      </Row>
                      <Text as="span" size="sm" tone="muted" numeric>
                        {t('apps.traffic.ms', { ms: String(dur) })}
                      </Text>
                    </Row>
                    {!span.opaque && Object.keys(span.attributes).length > 0 && (
                      <List aria-label={t('apps.logs.fields')}>
                        {Object.entries(span.attributes).map(([k, v]) => (
                          <ListRow key={k}>
                            <Code>{shownName(k)}</Code>
                            <TelemetryValueView value={v} />
                          </ListRow>
                        ))}
                      </List>
                    )}
                  </ListRow>
                )
              })}
            </List>
          )}
        </Loaded>
        <Actions>
          <Button onClick={onClose}>{t('ui.close')}</Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}
