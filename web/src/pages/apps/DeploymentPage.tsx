// One preview or version of an app (card UI-APPS; docs/ux/apps/screens.md A5): its steps with their
// live state (the page holds `getAppDeployment?wait=30` while they run), the browser check, the
// address of a preview, the log of its steps, and Publish. Card UX-4: the steps are a numbered
// stepper with one summary line, the page shows them at once (all waiting before the first
// answer), and the log is oldest first, grouped by step, folded unless a step failed.

import { useEffect, useState } from 'react'
import { Link, useLocation, useNavigate, useParams } from 'react-router'
import { useApi } from '../../api/useApi'
import { Actor } from '../../app/names'
import { tenantPath, useTenant } from '../../app/tenant'
import { formatDate, formatWhen } from '../../components/format'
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
  Skeleton,
  Stack,
  Step,
  Stepper,
  Text,
  Toolbar,
} from '../../ui'
import { t, type MessageKey } from '../../i18n'
import { canDeployAgain, deployAgain, deploymentLog, getDeployment, type App, type Deployment, type LogRecord, type Stage } from './api'
import { AppErrorNote } from './AppError'
import { stepErrorReport, stepProblem, stepWaitingFor } from './stepErrors'
import { useSession } from '../../app/useSession'
import { PublishDialog } from './AppPage'
import { deploymentTitle, useAppData } from './useAppData'
import { loadAncestors, type Node } from '../files/api'
import { client, unwrap } from '../../api/client'
import {
  deploymentBadge,
  FIRST_STEPS,
  formatLogTime,
  groupLog,
  isRunning,
  stepName,
  stepStateLabel,
  stepSummary,
  stepTime,
  versionNumbers,
  visibleSteps,
} from './status'

/** What the page that made a deployment hands to its page (router state): the first frame shows its steps. */
export type DeploymentPageState = { deployment?: Deployment }

export function DeploymentPage() {
  const { appId = '', deploymentId = '' } = useParams()
  const { tenant } = useTenant()
  const passed = (useLocation().state as DeploymentPageState | null)?.deployment
  // This page follows its deployment with a waiting read (`useLiveDeployment`): no 3 s reload of
  // the app and its deployments on top.
  const app = useAppData(appId, { poll: false })
  const live = useLiveDeployment(appId, deploymentId, passed?.id === deploymentId ? passed : undefined)
  const d = live.state.data
  if (app.error) return <ErrorNote error={app.error} onRetry={app.reload} />
  if (!d && live.state.error) return <ErrorNote error={live.state.error} onRetry={live.state.reload} />
  // The steps show at once: before the first answer they all wait (R5, no blank page).
  if (!app.data || !d) return <FirstFrame d={d} />
  return (
    <>
      {Boolean(app.staleError) && <ErrorNote error={app.staleError} onRetry={app.reload} />}
      <ErrorNote error={live.error} />
      {live.state.error ? <ErrorNote error={live.state.error} onRetry={live.state.reload} /> : null}
      <DeploymentView
        d={d}
        app={app.data.app}
        deployments={app.data.deployments}
        tenantId={tenant.id}
        onChanged={() => {
          app.reload()
          live.state.reload()
        }}
      />
    </>
  )
}

/** The page before the app and the deployment are read: the title still loads, the steps are there. */
function FirstFrame({ d }: { d: Deployment | undefined }) {
  const steps = d ? visibleSteps(d.stages) : FIRST_STEPS
  return (
    <Stack gap={4}>
      <Skeleton lines={2} />
      <StepsSection d={d} steps={steps} />
    </Stack>
  )
}

/**
 * The deployment, kept up to date while its steps run: each read holds up to 30 s until the state
 * changes (`wait`), so the page follows the steps without a polling loop of its own.
 */
function useLiveDeployment(appId: string, deploymentId: string, initial: Deployment | undefined) {
  const state = useApi(() => getDeployment(appId, deploymentId), [appId, deploymentId])
  // The answer of another deployment (the page moved to a new preview) is not this one.
  const own = state.data?.id === deploymentId ? state.data : undefined
  // The newest answer of the waiting reads; a reload of `state` starts from its own answer again.
  const [latest, setLatest] = useState<{ base: Deployment | undefined; d: Deployment } | undefined>()
  const shown = latest && latest.base === own && latest.d.id === deploymentId ? latest.d : (own ?? initial)
  const base = own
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
  return { state: { ...state, data: shown, error: own || !initial ? state.error : undefined }, error }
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
          {/* The summary line above the steps is the one live region (R5): the badge is not announced again. */}
          {badge && <Badge tone={badge.tone}>{badge.text}</Badge>}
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
      {preview && d.url && d.state !== 'expired' && (
        <Stack gap={1}>
          <CopyField label={t('apps.preview.address')} value={d.url} />
          <Text size="sm" tone="muted">
            {t('apps.preview.address.hint')}
          </Text>
        </Stack>
      )}
      <Facts>
        {d.source.kind === 'folder' ? (
          <Fact label={t('apps.fact.folder')}>
            <SourceFolder tenantId={tenantId} folderId={d.source.node_id} files={d.source.files?.length} />
          </Fact>
        ) : (
          <Fact label={t('apps.fact.code')}>{t('apps.fact.code.file')}</Fact>
        )}
        {d.manifest && typeof d.manifest.runtime === 'string' && (
          <Fact label={t('apps.fact.runtime')}>
            <Code>{d.manifest.runtime}</Code>
          </Fact>
        )}
      </Facts>
      <StepsSection d={d} steps={steps} />
      {d.check && (
        <section aria-labelledby="check-title">
          <Stack gap={2}>
            <h2 id="check-title">{t('apps.check')}</h2>
            <CheckResult d={d} />
          </Stack>
        </section>
      )}
      {/* The log needs `edit` (searchAppLogs, read_telemetry): people who only use the app get no section. */}
      {app.my_permissions?.read_telemetry && <DeploymentLog appId={app.node.id} d={d} steps={steps} />}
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

/**
 * The steps as a numbered stepper (components.md 4.30, R5): one summary line in a `role="status"`
 * region above them ("Step 3 of 6: Building…"), a line that says they run one after another, and
 * per step its state, its time and, when it failed, what went wrong and what to do.
 * `d` is undefined before the first answer: every step waits.
 */
function StepsSection({ d, steps }: { d: Deployment | undefined; steps: Stage[] }) {
  const running = d ? isRunning(d) : true
  const now = useNow(running)
  const summary = d ? stepSummary(d, steps) : t('apps.steps.summary.running', { n: 1, total: steps.length, step: stepName(steps[0]?.name ?? '') })
  const current = running ? (steps.find((s) => s.state === 'running') ?? steps.find((s) => s.state === 'pending')) : undefined
  return (
    <section aria-labelledby="steps-title">
      <Stack gap={2}>
        <h2 id="steps-title">{t('apps.steps')}</h2>
        <Text role="status" aria-live="polite" weight="strong">
          {summary}
        </Text>
        <Text size="sm" tone="muted">
          {t('apps.steps.order')}
        </Text>
        <Stepper label={t('apps.steps')}>
          {steps.map((s, i) => (
            <Step
              key={s.name}
              n={i + 1}
              state={s.state}
              stateLabel={stepStateLabel(s.state)}
              name={stepName(s.name)}
              meta={stepTime(s, now)}
              current={s === current}
            >
              {s.state === 'running' && s.message && (
                <Text as="span" size="sm" tone="muted">
                  {s.message}
                </Text>
              )}
              {s.state === 'failed' && <FailedStep s={s} d={d} />}
              {stepWaitingFor(s) !== null && (
                <Text as="span" size="sm" tone="muted">
                  {t('apps.stepWait.buildSlot', { limit: stepWaitingFor(s) ?? 1 })}
                </Text>
              )}
            </Step>
          ))}
        </Stepper>
      </Stack>
    </section>
  )
}

/** The time now, once a second while `on` (the running step's elapsed time). */
function useNow(on: boolean): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (!on) return
    const id = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(id)
  }, [on])
  return now
}

/**
 * A failed step opens (card P-142): what went wrong and what to do in plain words (copy.md "Step
 * errors", `stepErrors.ts`), then "Technical details", folded: the code, the hint, the step's
 * message, the ID of the preview or version and a copy button. A failed step has no ERR-1
 * reference: it fails after the `202`, in the background, and the server's log lines of it carry
 * the deployment ID, which the details show. The hint to give the details to an agent shows only
 * when the person has a connected agent in this space.
 */
function FailedStep({ s, d }: { s: Stage; d: Deployment | undefined }) {
  const problem = stepProblem(s)
  return (
    <>
      <Text size="sm">{problem.text}</Text>
      {d && <TechnicalDetails s={s} d={d} />}
    </>
  )
}

function TechnicalDetails({ s, d }: { s: Stage; d: Deployment }) {
  const [copied, setCopied] = useState(false)
  const hasAgent = useHasAgent()
  const details = s.error?.details && Object.keys(s.error.details).length > 0 ? JSON.stringify(s.error.details) : null
  return (
    <details>
      <summary>{t('apps.stepError.details')}</summary>
      <Stack gap={2}>
        <Facts>
          <Fact label={t('apps.stepError.step')}>
            <Code>{s.name}</Code>
          </Fact>
          {s.error && (
            <Fact label={t('apps.stepError.code')}>
              <Code>{s.error.code}</Code>
            </Fact>
          )}
          {s.error?.hint && (
            <Fact label={t('apps.stepError.hint')}>
              <Code>{s.error.hint}</Code>
            </Fact>
          )}
          <Fact label={t('apps.stepError.id', { preview: d.environment === 'preview' ? 'yes' : 'no' })}>
            <Code>{d.id}</Code>
          </Fact>
        </Facts>
        {/* The step's message can quote file names and log lines of the app: plain text only. */}
        {s.message && (
          <Stack gap={1}>
            <Text size="sm" tone="muted">
              {t('apps.stepError.message')}
            </Text>
            <Text size="sm" mono>
              {s.message}
            </Text>
          </Stack>
        )}
        {details && (
          <Text size="sm" mono>
            {details}
          </Text>
        )}
        {hasAgent && <Text size="sm">{t('apps.stepError.agent')}</Text>}
        <Row gap={2}>
          <Button
            size="sm"
            icon={copied ? 'check' : 'copy'}
            aria-label={t('apps.stepError.copy')}
            onClick={async () => {
              try {
                await navigator.clipboard.writeText(stepErrorReport(s, d.id))
                setCopied(true)
              } catch {
                setCopied(false)
              }
            }}
          >
            {copied ? t('ui.copy.done') : t('ui.copy')}
          </Button>
        </Row>
      </Stack>
    </details>
  )
}

/**
 * True when the person has a connected agent in this space: one of their own agents that is not
 * paused (`listAgents`, first 100). False while it loads or when the list cannot be read.
 */
function useHasAgent(): boolean {
  const { tenant } = useTenant()
  const { me } = useSession()
  const agents = useApi(
    () => unwrap(client.GET('/v1/agents', { params: { header: { 'Ruum-Tenant': tenant.id }, query: { limit: 100 } } })),
    [tenant.id],
  )
  return Boolean(agents.data?.items.some((a) => a.owner_id === me.user.id && !a.disabled_at))
}

/**
 * The folder that a deployment's files come from, as a path from the top of the space
 * ("/Garden site"), with a link to it in Files. While it loads, or when the person cannot see
 * it, the fact says only that it is a folder.
 */
export function SourceFolder({ tenantId, folderId, files }: { tenantId: string; folderId: string; files?: number }) {
  const chain = useApi(() => folderChain(folderId), [folderId])
  const count = files ? t('apps.fact.files', { n: files }) : null
  if (!chain.data) return <>{files ? t('apps.fact.code.folderFiles', { n: files }) : t('apps.fact.code.folder')}</>
  const path = '/' + chain.data.filter((n) => n.parent_id).map((n) => n.name).join('/')
  return (
    <>
      <Link to={tenantPath(tenantId, 'files', folderId)}>{path}</Link>
      {count && (
        <>
          {', '}
          {count}
        </>
      )}
    </>
  )
}

/**
 * The paths of the source folders of `ids` ("/Projects/Garden site"), one read per folder however
 * many deployments name it (card APP-2: the version lists show where each version came from). A
 * folder that cannot be read is left out: its rows show no folder.
 */
export function useFolderPaths(ids: string[]): Map<string, string> {
  const key = [...new Set(ids)].sort().join(',')
  const paths = useApi(async () => {
    const out = new Map<string, string>()
    await Promise.all(
      (key ? key.split(',') : []).map(async (id) => {
        try {
          out.set(id, '/' + (await folderChain(id)).filter((n) => n.parent_id).map((n) => n.name).join('/'))
        } catch {
          // No access or gone: the row shows no folder.
        }
      }),
    )
    return out
  }, [key])
  return paths.data ?? new Map()
}

async function folderChain(folderId: string): Promise<Node[]> {
  const folder = await unwrap(client.GET('/v1/nodes/{node_id}', { params: { path: { node_id: folderId } } }))
  return loadAncestors(folder)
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
 * The log of the steps and the first start (`searchAppLogs` of this deployment): oldest first,
 * grouped under the step that wrote it, folded under "Show log" unless a step failed (R5). The
 * times have seconds; the level shows only for warnings and errors. It loads again while the
 * steps run. Log text is untrusted: plain text only. The lines are the build system's own
 * English text; the note above them says so.
 */
function DeploymentLog({ appId, d, steps }: { appId: string; d: Deployment; steps: Stage[] }) {
  const running = isRunning(d)
  const failed = steps.some((s) => s.state === 'failed') || d.state === 'failed'
  // Folded unless a step failed; a step that fails while the page is open unfolds it, until the
  // person folds it themselves.
  const [toggled, setToggled] = useState<boolean | null>(null)
  const open = toggled ?? failed
  return (
    <section aria-labelledby="log-title">
      <Stack gap={2}>
        <Row gap={3}>
          <h2 id="log-title">{t('apps.log')}</h2>
          <Button size="sm" variant="quiet" aria-expanded={open} aria-controls="log-body" onClick={() => setToggled(!open)}>
            {open ? t('apps.log.hide') : t('apps.log.show')}
          </Button>
        </Row>
        {open && <LogBody appId={appId} d={d} steps={steps} running={running} />}
      </Stack>
    </section>
  )
}

/** The unfolded log: read when it opens, and again while the steps run. */
function LogBody({ appId, d, steps, running }: { appId: string; d: Deployment; steps: Stage[]; running: boolean }) {
  const log = useApi(() => deploymentLog(appId, d.id), [appId, d.id, d.state, stepsDone(d)])
  return (
    <Stack gap={2} id="log-body">
      <Text size="sm" tone="muted">
        {t('apps.log.note')}
      </Text>
      {log.error ? (
        <>
          <Text tone="muted">{t('apps.log.unavailable')}</Text>
          <ErrorNote error={log.error} onRetry={log.reload} />
        </>
      ) : (
        <Loaded state={log}>{(page) => <LogGroups items={page.items} steps={steps} running={running} />}</Loaded>
      )}
    </Stack>
  )
}

function LogGroups({ items, steps, running }: { items: LogRecord[]; steps: Stage[]; running: boolean }) {
  const groups = groupLog(items, steps)
  if (groups.length === 0) {
    return (
      <List aria-label={t('apps.log')}>
        <ListEmpty>{running ? t('apps.log.waiting') : t('apps.log.empty')}</ListEmpty>
      </List>
    )
  }
  return (
    <Stack gap={3}>
      {groups.map((g) => {
        const name = g.step ? stepName(g.step.name) : t('apps.log.group.other')
        const id = `log-${g.step?.name ?? 'other'}`
        return (
          <Stack gap={1} key={id}>
            <h3 id={id}>
              {g.n !== null && <>{g.n}. </>}
              {name}
            </h3>
            <List aria-labelledby={id}>
              {g.lines.map((r, i) => (
                <ListRow key={`${r.at}-${i}`}>
                  <Text as="span" size="sm" tone="muted" numeric title={formatDate(r.at)}>
                    {formatLogTime(r.at)}
                  </Text>
                  {levelKeys[r.level] && (
                    <Text as="span" size="sm" tone={r.level === 'warn' ? 'warning' : 'danger'}>
                      {t(levelKeys[r.level]!)}
                    </Text>
                  )}
                  <Text as="span" size="sm" mono>
                    {r.message}
                  </Text>
                </ListRow>
              ))}
            </List>
          </Stack>
        )
      })}
    </Stack>
  )
}

function stepsDone(d: Deployment): number {
  return d.stages.filter((s) => s.state === 'done' || s.state === 'failed').length
}

/** The level shows only for warnings and errors; info and debug lines carry no word. */
const levelKeys: Partial<Record<string, MessageKey>> = {
  fatal: 'apps.log.level.error',
  error: 'apps.log.level.error',
  warn: 'apps.log.level.warn',
}
