// One preview or version of an app (card UI-APPS; docs/ux/apps/screens.md A5): its steps with their
// live state (the page holds `getAppDeployment?wait=30` while they run), the browser check, the
// address of a preview, the log of its steps, and Publish.

import { useEffect, useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router'
import { useApi } from '../../api/useApi'
import { Actor } from '../../app/names'
import { tenantPath, useTenant } from '../../app/tenant'
import { formatDate, formatTime, formatWhen } from '../../components/format'
import {
  Actions,
  Badge,
  Breadcrumbs,
  Button,
  ButtonAnchor,
  Code,
  CopyField,
  Crumb,
  CurrentCrumb,
  ErrorNote,
  Fact,
  Facts,
  List,
  ListEmpty,
  ListRow,
  Loaded,
  Note,
  Row,
  Spinner,
  Stack,
  Text,
  Toolbar,
} from '../../ui'
import { t, type MessageKey } from '../../i18n'
import { canDeployAgain, deployAgain, deploymentLog, getDeployment, type App, type Deployment, type Stage } from './api'
import { AppErrorNote } from './AppError'
import { PublishDialog } from './AppPage'
import { deploymentTitle, useAppData } from './useAppData'
import { deploymentBadge, isRunning, stepName, versionNumbers, visibleSteps } from './status'

export function DeploymentPage() {
  const { appId = '', deploymentId = '' } = useParams()
  const { tenant } = useTenant()
  // This page follows its deployment with a waiting read (`useLiveDeployment`): no 3 s reload of
  // the app and its deployments on top.
  const app = useAppData(appId, { poll: false })
  const live = useLiveDeployment(appId, deploymentId)
  return (
    <Loaded state={app} skeleton={4}>
      {({ app: a, deployments }) => (
        <>
        {Boolean(app.staleError) && <ErrorNote error={app.staleError} onRetry={app.reload} />}
        <ErrorNote error={live.error} />
        <Loaded state={live.state} skeleton={6}>
          {(d) => (
            <DeploymentView
              d={d}
              app={a}
              deployments={deployments}
              tenantId={tenant.id}
              onChanged={() => {
                app.reload()
                live.state.reload()
              }}
            />
          )}
        </Loaded>
        </>
      )}
    </Loaded>
  )
}

/**
 * The deployment, kept up to date while its steps run: each read holds up to 30 s until the state
 * changes (`wait`), so the page follows the steps without a polling loop of its own.
 */
function useLiveDeployment(appId: string, deploymentId: string) {
  const state = useApi(() => getDeployment(appId, deploymentId), [appId, deploymentId])
  // The newest answer of the waiting reads; a reload of `state` starts from its own answer again.
  const [latest, setLatest] = useState<{ base: Deployment | undefined; d: Deployment } | undefined>()
  const shown = latest && latest.base === state.data && latest.d.id === deploymentId ? latest.d : state.data
  const base = state.data
  const running = shown ? isRunning(shown) : false
  const [error, setError] = useState<unknown>()
  useEffect(() => {
    if (!running) return
    const controller = new AbortController()
    let stop = false
    void (async () => {
      while (!stop) {
        try {
          const d = await getDeployment(appId, deploymentId, 30, controller.signal)
          if (stop) return
          setError(undefined)
          setLatest({ base, d })
          if (!isRunning(d)) return
        } catch (e) {
          if (stop || controller.signal.aborted) return
          // Offline or a server hiccup: say so, and try again in a moment.
          setError(e)
          await new Promise((r) => setTimeout(r, 3000))
        }
      }
    })()
    return () => {
      stop = true
      controller.abort()
    }
  }, [appId, deploymentId, running, base])
  return { state: { ...state, data: shown }, error }
}

function DeploymentView(props: { d: Deployment; app: App; deployments: Deployment[]; tenantId: string; onChanged: () => void }) {
  const { d, app, tenantId } = props
  const navigate = useNavigate()
  const { tenant } = useTenant()
  // The deployments list may not have this one yet (it just started): number it with the rest.
  const all = props.deployments.some((x) => x.id === d.id) ? props.deployments : [d, ...props.deployments]
  const numbers = versionNumbers(all)
  const title = deploymentTitle(d, numbers)
  const badge = deploymentBadge(d)
  const [publishing, setPublishing] = useState(false)
  const [retryError, setRetryError] = useState<unknown>()
  const [retrying, setRetrying] = useState(false)
  const preview = d.environment === 'preview'
  const steps = visibleSteps(d.stages)
  const canPublish = Boolean(app.my_permissions?.publish)
  const files = d.source.files?.length

  async function retry() {
    setRetrying(true)
    setRetryError(undefined)
    try {
      const next = await deployAgain(app.node.id, d, d.label ?? undefined)
      navigate(tenantPath(tenantId, 'apps', app.node.id, 'versions', next.id))
    } catch (e) {
      setRetryError(e)
    } finally {
      setRetrying(false)
    }
  }

  return (
    <Stack gap={4}>
      <Breadcrumbs>
        <Crumb>
          <Link to={tenantPath(tenantId, 'apps')}>{t('apps.title')}</Link>
        </Crumb>
        <Crumb>
          <Link to={tenantPath(tenantId, 'apps', app.node.id)}>{app.node.name}</Link>
        </Crumb>
        <Crumb>
          <Link to={tenantPath(tenantId, 'apps', app.node.id, 'versions')}>{t('apps.tab.versions')}</Link>
        </Crumb>
        <CurrentCrumb>{title}</CurrentCrumb>
      </Breadcrumbs>
      <Toolbar>
        <Row gap={3}>
          <h1>{title}</h1>
          <span role="status" aria-live="polite">
            {badge && <Badge tone={badge.tone}>{badge.text}</Badge>}
          </span>
        </Row>
        <Actions>
          {preview && d.state === 'ready' && d.url && (
            <ButtonAnchor href={d.url} target="_blank" rel="noopener noreferrer">
              {t('apps.preview.open')}
            </ButtonAnchor>
          )}
          {d.state === 'failed' && app.my_permissions?.deploy && canDeployAgain(d) && (
            <Button onClick={retry} busy={retrying} disabled={retrying}>
              {t('apps.preview.retry')}
            </Button>
          )}
          {canPublish && preview && d.state === 'ready' && (
            <Button variant="primary" onClick={() => setPublishing(true)}>
              {t('apps.publish')}
            </Button>
          )}
        </Actions>
      </Toolbar>
      <Text tone="muted">
        {preview ? t('apps.preview.of', { app: app.node.name }) : t('apps.version.of', { app: app.node.name })}
        {' · '}
        <span title={formatDate(d.created_at)}>{formatWhen(d.created_at)}</span>
        {' · '}
        <Actor pair={d.created_by} />
      </Text>
      <AppErrorNote error={retryError} space={tenant.name} deploy />
      {d.state === 'live' && <Note tone="success">{t('apps.version.isLive')}</Note>}
      {preview && d.state === 'ready' && <Note tone="success">{t('apps.preview.readyNote')}</Note>}
      {preview && d.url && d.state !== 'expired' && <CopyField label={t('apps.preview.address')} value={d.url} />}
      <Facts>
        <Fact label={t('apps.fact.code')}>
          {d.source.kind === 'folder'
            ? files
              ? t('apps.fact.code.folderFiles', { n: files })
              : t('apps.fact.code.folder')
            : t('apps.fact.code.file')}
        </Fact>
        {d.manifest && typeof d.manifest.runtime === 'string' && (
          <Fact label={t('apps.fact.runtime')}>
            <Code>{d.manifest.runtime}</Code>
          </Fact>
        )}
      </Facts>
      <section aria-labelledby="steps-title">
        <Stack gap={2}>
          <h2 id="steps-title">{t('apps.steps')}</h2>
          <List ordered>
            {steps.map((s) => (
              <StepRow key={s.name} s={s} />
            ))}
          </List>
        </Stack>
      </section>
      {d.check && (
        <section aria-labelledby="check-title">
          <Stack gap={2}>
            <h2 id="check-title">{t('apps.check')}</h2>
            <CheckResult d={d} />
          </Stack>
        </section>
      )}
      {/* The log needs `edit` (searchAppLogs, read_telemetry): people who only use the app get no section. */}
      {app.my_permissions?.read_telemetry && <DeploymentLog appId={app.node.id} d={d} />}
      {publishing && (
        <PublishDialog
          d={d}
          app={app}
          numbers={numbers}
          back={false}
          onClose={() => setPublishing(false)}
          onDone={(live) => {
            props.onChanged()
            // The new version has its own page.
            if (live) navigate(tenantPath(tenantId, 'apps', app.node.id, 'versions', live.id))
          }}
        />
      )}
    </Stack>
  )
}

const stateKeys: Record<Stage['state'], MessageKey> = {
  pending: 'apps.stepState.pending',
  running: 'apps.stepState.running',
  done: 'apps.stepState.done',
  failed: 'apps.stepState.failed',
  skipped: 'apps.stepState.skipped',
}

/** One step: its name and state; a failed step says what went wrong and what to do (copy.md "Step errors"). */
function StepRow({ s }: { s: Stage }) {
  const tone = s.state === 'failed' ? 'danger' : s.state === 'done' ? 'success' : 'muted'
  return (
    <ListRow block current={s.state === 'running'}>
      <Row justify="between">
        <Text as="span" weight={s.state === 'running' ? 'strong' : undefined}>
          {stepName(s.name)}
        </Text>
        <Row gap={2}>
          {s.state === 'running' && <Spinner />}
          <Text as="span" tone={tone} size="sm">
            {t(stateKeys[s.state])}
          </Text>
        </Row>
      </Row>
      {s.state === 'failed' && (
        <Stack gap={1}>
          <Text size="sm">{stepHelp(s)}</Text>
          {/* The step's message can quote file names and log lines of the app: plain text only. */}
          {s.message && (
            <Text size="sm" mono>
              {s.message}
            </Text>
          )}
          {s.error && (
            <Text size="sm" tone="muted">
              {t('apps.step.code', { code: s.error.hint || s.error.code })}
            </Text>
          )}
        </Stack>
      )}
    </ListRow>
  )
}

/** The people's copy of a failed step, by its hint or code. */
function stepHelp(s: Stage): string {
  const hint = s.error?.hint ?? ''
  if (hint === 'secret_missing') return t('apps.error.secretMissing')
  if (hint === 'binding_not_allowed') return t('apps.error.bindingNotAllowed')
  if (s.error?.code === 'migration_failed') return t('apps.stepHelp.migration')
  if (s.error?.code === 'quota_exceeded' || s.error?.code === 'payload_too_large') return t('apps.error.tooLarge')
  if (s.name === 'start') return t('apps.stepHelp.start')
  if (s.name === 'check') return t('apps.stepHelp.check')
  if (s.name === 'build') return t('apps.stepHelp.build')
  return t('apps.stepHelp.other')
}

function CheckResult({ d }: { d: Deployment }) {
  const c = d.check!
  if (c.passed && !c.console_errors && !c.failed_requests && !c.server_errors) {
    return <Note tone="success">{t('apps.check.passed', { n: c.routes })}</Note>
  }
  return (
    <Stack gap={2}>
      <Note tone={c.passed ? 'warning' : 'danger'}>
        {t('apps.check.problems', { n: c.routes, console: c.console_errors, requests: c.failed_requests, server: c.server_errors })}
      </Note>
      {c.details.length > 0 && (
        <List>
          {c.details.slice(0, 20).map((x, i) => (
            <ListRow key={i} block>
              <Text size="sm" mono>
                {x.route}
              </Text>
              <Text size="sm" mono tone="muted">
                {x.message}
              </Text>
            </ListRow>
          ))}
        </List>
      )}
    </Stack>
  )
}

/**
 * The log of the steps and the first start (`searchAppLogs` of this deployment), oldest first, as a
 * build log. It loads again while the steps run. Log text is untrusted: plain text only.
 */
function DeploymentLog({ appId, d }: { appId: string; d: Deployment }) {
  const running = isRunning(d)
  const log = useApi(() => deploymentLog(appId, d.id), [appId, d.id, d.state, stepsDone(d)])
  return (
    <section aria-labelledby="log-title">
      <Stack gap={2}>
        <h2 id="log-title">{t('apps.log')}</h2>
        {log.error ? (
          <>
            <Text tone="muted">{t('apps.log.unavailable')}</Text>
            <ErrorNote error={log.error} onRetry={log.reload} />
          </>
        ) : (
          <Loaded state={log}>
            {({ items }) => (
              <List aria-label={t('apps.log')}>
                {items.length === 0 && <ListEmpty>{running ? t('apps.log.waiting') : t('apps.log.empty')}</ListEmpty>}
                {[...items].reverse().map((r, i) => (
                  <ListRow key={`${r.at}-${i}`}>
                    <Text as="span" size="sm" tone="muted" numeric title={formatDate(r.at)}>
                      {formatTime(r.at)}
                    </Text>
                    <Text as="span" size="sm" tone={r.level === 'error' || r.level === 'fatal' ? 'danger' : r.level === 'warn' ? 'warning' : 'muted'}>
                      {levelLabel(r.level)}
                    </Text>
                    <Text as="span" size="sm" mono>
                      {r.message}
                    </Text>
                  </ListRow>
                ))}
              </List>
            )}
          </Loaded>
        )}
      </Stack>
    </section>
  )
}

function stepsDone(d: Deployment): number {
  return d.stages.filter((s) => s.state === 'done' || s.state === 'failed').length
}

const levelKeys: Record<string, MessageKey> = {
  fatal: 'apps.log.level.error',
  error: 'apps.log.level.error',
  warn: 'apps.log.level.warn',
  info: 'apps.log.level.info',
  debug: 'apps.log.level.debug',
  trace: 'apps.log.level.debug',
}

function levelLabel(level: string): string {
  const key = levelKeys[level]
  return key ? t(key) : level
}
