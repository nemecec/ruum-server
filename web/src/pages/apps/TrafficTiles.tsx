// Last-24-hour traffic tiles on the App Overview tab (P-132, card O-2, U-4c;
// docs/ux/apps/screens.md A3): visits, error rate and speed (p95/p50 latency).
// Shown only when the app is live and the person has `read_telemetry`.

import { useApi } from '../../api/useApi'
import { currentIntl, t } from '../../i18n'
import { formatNumber } from '../../components/format'
import { Badge, Card, Columns, Loaded, Row, Stack, Text } from '../../ui'
import { getAppMetrics, type App, type AppMetrics } from './api'

type Series = AppMetrics['series'][number]

function numericValues(series: Series | undefined): number[] {
  if (!series) return []
  return series.points.map((p) => p[1]).filter((v): v is number => typeof v === 'number' && Number.isFinite(v))
}

function summarize(metrics: AppMetrics) {
  const byName = new Map(metrics.series.map((s) => [s.name, s]))
  const requests = byName.get('requests')
  const errors = byName.get('errors')
  const reqVals = numericValues(requests)
  const errVals = numericValues(errors)
  const latVals = numericValues(byName.get('latency_p95') ?? byName.get('latency_p50'))
  const visits = reqVals.reduce((sum, n) => sum + n, 0)
  const speedMs = latVals.length ? Math.round(latVals.reduce((sum, n) => sum + n, 0) / latVals.length) : null
  return { visits, errorRatio: errorRatio(errors, requests, visits), speedMs, hasData: reqVals.length > 0 || errVals.length > 0 || latVals.length > 0 }
}

/**
 * The share of failed requests over the window. `errors` comes as a count or as a ratio per step
 * (its `unit`): a count is divided by all requests, a ratio is weighted by the requests of its step.
 */
function errorRatio(errors: Series | undefined, requests: Series | undefined, visits: number): number {
  if (!errors) return 0
  if (errors.unit === 'count') return visits > 0 ? numericValues(errors).reduce((sum, n) => sum + n, 0) / visits : 0
  const perStep = new Map((requests?.points ?? []).map(([at, v]) => [at, typeof v === 'number' ? v : 0]))
  let weighted = 0
  let weight = 0
  for (const [at, v] of errors.points) {
    if (typeof v !== 'number' || !Number.isFinite(v)) continue
    const w = perStep.get(at) ?? 0
    weighted += v * w
    weight += w
  }
  if (weight > 0) return weighted / weight
  const vals = numericValues(errors)
  return vals.length ? vals.reduce((sum, n) => sum + n, 0) / vals.length : 0
}

export function TrafficTiles({ app }: { app: App }) {
  const liveId = app.live_deployment?.id
  const canRead = Boolean(app.my_permissions?.read_telemetry)
  // The last 24 hours, counted from each load (the app or its live version changed).
  const metrics = useApi(() => {
    if (!liveId || !canRead) return Promise.resolve(null)
    const end = Date.now()
    return getAppMetrics(app.node.id, {
      since: new Date(end - 24 * 3600_000).toISOString(),
      until: new Date(end).toISOString(),
      step_seconds: 3600,
    })
  }, [app.node.id, liveId, canRead])

  if (!liveId || !canRead) return null

  return (
    <section aria-labelledby="traffic-tiles-title">
      <Stack gap={2}>
        <h2 id="traffic-tiles-title">{t('apps.traffic.heading')}</h2>
        <Loaded state={metrics} skeleton={2}>
          {(data) => {
            if (!data) return null
            const s = summarize(data)
            if (!s.hasData || s.visits === 0) {
              return <Text tone="muted">{t('apps.traffic.empty')}</Text>
            }
            const pct = currentIntl().formatNumber(s.errorRatio, { style: 'percent', maximumFractionDigits: 1 })
            const highErrors = s.errorRatio > 0.01
            return (
              <Columns>
                <Card aria-label={t('apps.traffic.visits')}>
                  <Stack gap={1}>
                    <Text tone="muted" size="sm">
                      {t('apps.traffic.visits')}
                    </Text>
                    <Text size="lg" weight="strong" numeric>
                      {formatNumber(Math.round(s.visits))}
                    </Text>
                  </Stack>
                </Card>
                <Card aria-label={t('apps.traffic.errors')}>
                  <Stack gap={1}>
                    <Row gap={2}>
                      <Text tone="muted" size="sm">
                        {t('apps.traffic.errors')}
                      </Text>
                      {highErrors && <Badge tone="warning">{t('apps.traffic.errorsHigh')}</Badge>}
                    </Row>
                    <Text size="lg" weight="strong" numeric tone={highErrors ? 'warning' : 'default'}>
                      {pct}
                    </Text>
                  </Stack>
                </Card>
                <Card aria-label={t('apps.traffic.speed')}>
                  <Stack gap={1}>
                    <Text tone="muted" size="sm">
                      {t('apps.traffic.speed')}
                    </Text>
                    <Text size="lg" weight="strong" numeric>
                      {s.speedMs !== null ? t('apps.traffic.ms', { ms: formatNumber(s.speedMs) }) : t('apps.traffic.noSpeed')}
                    </Text>
                  </Stack>
                </Card>
              </Columns>
            )
          }}
        </Loaded>
      </Stack>
    </section>
  )
}
