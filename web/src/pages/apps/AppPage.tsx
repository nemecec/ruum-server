// The page of one app (card UI-APPS; docs/ux/apps/screens.md A3, A4, A15): its status and address,
// and the tabs Overview, Versions and Settings. A person does here what an agent does over MCP:
// make a preview from the app's folder, publish it, go back to an older version, and change who
// can use the app.

import { useId, useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router'
import { RuumApiError } from '../../api/client'
import { Actor } from '../../app/names'
import { tenantPath, useTenant } from '../../app/tenant'
import { formatDate, formatWhen } from '../../components/format'
import {
  Actions,
  Badge,
  Breadcrumbs,
  ButtonAnchor,
  Button,
  CopyField,
  Crumb,
  CurrentCrumb,
  Dialog,
  ErrorNote,
  Fact,
  Facts,
  Field,
  hasHidden,
  List,
  ListEmpty,
  ListRow,
  Loaded,
  Loading,
  Note,
  Row,
  shownName,
  Stack,
  Tabs,
  Text,
  TextInput,
  Toolbar,
  UntrustedNote,
  useToast,
} from '../../ui'
import { t, tr } from '../../i18n'
import { useApi } from '../../api/useApi'
import { canDeployAgain, databaseOfBranch, deployAgain, deployFolder, getTenant, listAppApprovals, listSecrets, manifestByPerson, publish, type App, type AppApproval, type Deployment, type PublishClass } from './api'
import { AppAccessTab } from './AppAccessTab'
import { AppApiKeysTab } from './AppApiKeysTab'
import { AppApprovalDialog, AppApprovalsInbox } from './AppApprovalDialog'
import { AppDomainsTab } from './AppDomainsTab'
import { AppErrorNote } from './AppError'
import type { DataClass } from '../databases/api'
import { ColumnChoice } from '../databases/ClassChoice'
import { startClass } from '../databases/classes'
import { AppLogsTab } from './AppLogsTab'
import { AppSettingsTab, ManifestAccessOfSpace, manifestPublicRole } from './AppSettings'
import { PublicPrivacy, useLogDays } from './AppPrivacy'
import { ChangeSummary } from './ChangeSummary'
import { changeTexts, deploymentChanges } from './changes'
import { appBadge, deploymentBadge, versionNumbers } from './status'
import { TrafficTiles } from './TrafficTiles'
import { deploymentTitle, isOpenPreview, MAX_OLDER_PREVIEW_PAGES, PREVIEW_LIMIT, useAppData, useOlderOpenPreviews, type AppData } from './useAppData'
import { SourceFolder, type DeploymentPageState } from './DeploymentPage'
import { useFolderPaths } from './folderPaths'
import { UpdateFromFolderDialog } from './UpdateFromFolder'
import { issuePath, listIssues, loadTargetFolder, type Issue } from '../issues/api'
import { canFileInFolder, isOpenStatus } from '../issues/helpers'
import { IssuesView } from '../issues/IssuesView'
import { IssueStatusBadges } from '../issues/IssueValue'

export function AppPage() {
  const { appId = '', tab = 'overview', approvalId } = useParams()
  const { tenant } = useTenant()
  const state = useAppData(appId)
  return (
    <Loaded state={state} skeleton={4}>
      {(data) => (
        <>
          {/* A failed reload keeps the page and any open dialog; the note offers a new try. */}
          {Boolean(state.staleError) && <ErrorNote error={state.staleError} onRetry={state.reload} />}
          <AppView data={data} tab={tab} approvalId={approvalId} tenantId={tenant.id} reload={state.reload} />
        </>
      )}
    </Loaded>
  )
}

function AppView({ data, tab, approvalId, tenantId, reload }: { data: AppData; tab: string; approvalId?: string; tenantId: string; reload: () => void }) {
  const { app, deployments } = data
  const navigate = useNavigate()
  const id = app.node.id
  const badge = appBadge(app)
  const base = tenantPath(tenantId, 'apps', id)
  const [deploying, setDeploying] = useState(false)
  // "Use another folder..." (card APP-2): a preview of this app from a folder the person picks.
  const [otherFolder, setOtherFolder] = useState(false)
  const [reviewingApproval, setReviewingApproval] = useState<string | null>(null)
  // Open issues for the tab count and Overview summary (card U-4a, screens.md A3, A8).
  const [issuesTick, setIssuesTick] = useState(0)
  const appIssues = useApi(
    () => listIssues({ app_id: id, limit: 100 }).catch(() => ({ items: [] as Issue[], next_cursor: null })),
    [tenantId, id, issuesTick],
  )
  const openIssues = (appIssues.data?.items ?? []).filter((i) => isOpenStatus(i.content.status))
  const perms = app.my_permissions
  // Pending publish requests of agents (card W-3b, P-126, P-132): listAppApprovals needs edit (`deploy`).
  const [approvalsTick, setApprovalsTick] = useState(0)
  const appApprovals = useApi(
    () => (perms?.deploy ? listAppApprovals(id, { status: 'pending', limit: 20 }).catch(() => ({ items: [] as AppApproval[], next_cursor: null })) : Promise.resolve({ items: [] as AppApproval[], next_cursor: null })),
    [tenantId, id, perms?.deploy, approvalsTick],
  )
  const pendingApprovals = appApprovals.data?.items ?? []
  const activeApprovalId = approvalId ?? reviewingApproval
  // A new preview comes from the source of the newest deployment, or from the app's folder; a
  // source kind that this page does not know (`build`, step 4) is not sent back as another kind.
  const canMakePreview = Boolean(perms?.deploy) && (deployments.length === 0 || canDeployAgain(deployments[0]))
  return (
    <Stack gap={4}>
      <Breadcrumbs>
        <Crumb>
          <Link to={tenantPath(tenantId, 'apps')}>{t('apps.title')}</Link>
        </Crumb>
        <CurrentCrumb>{shownName(app.node.name)}</CurrentCrumb>
      </Breadcrumbs>
      <Toolbar>
        <Row gap={3}>
          <h1>{shownName(app.node.name)}</h1>
          <span role="status">
            <Badge tone={badge.tone}>{badge.text}</Badge>
          </span>
        </Row>
        <Actions>
          {canMakePreview && <Button onClick={() => setDeploying(true)}>{t('apps.preview.make')}</Button>}
          {perms?.deploy && <Button onClick={() => setOtherFolder(true)}>{t('apps.update.otherFolder')}</Button>}
          {app.live_deployment && (
            <ButtonAnchor variant="primary" href={app.url} target="_blank" rel="noopener noreferrer">
              {t('apps.open')}
            </ButtonAnchor>
          )}
        </Actions>
      </Toolbar>
      {app.live_deployment ? (
        <CopyField label={t('apps.address')} value={app.url} />
      ) : (
        <Text tone="muted">{t('apps.address.later')}</Text>
      )}
      <Tabs
        label={t('apps.tabs')}
        items={[
          { to: base, label: t('apps.tab.overview'), end: true },
          { to: `${base}/versions`, label: t('apps.tab.versions'), end: true },
          ...(perms?.read_telemetry ? [{ to: `${base}/logs`, label: t('apps.tab.logs'), end: true }] : []),
          { to: `${base}/issues`, label: openIssues.length > 0 ? t('issues.tab.count', { n: openIssues.length }) : t('issues.tab'), end: true },
          { to: `${base}/access`, label: t('apps.tab.access'), end: true },
          { to: `${base}/domains`, label: t('apps.tab.domains'), end: true },
          ...(perms?.configure ? [{ to: `${base}/api-keys`, label: t('apps.tab.apiKeys'), end: true }] : []),
          { to: `${base}/settings`, label: t('apps.tab.settings') },
        ]}
      />
      {tab === 'versions' ? (
        <VersionsTab app={app} deployments={deployments} olderPreviews={data.olderPreviews} tenantId={tenantId} onChanged={reload} />
      ) : tab === 'logs' ? (
        <AppLogsTab app={app} deployments={deployments} />
      ) : tab === 'issues' ? (
        <AppIssuesTab app={app} tenantId={tenantId} onChanged={() => setIssuesTick((n) => n + 1)} />
      ) : tab === 'access' ? (
        <AppAccessTab app={app} deployments={deployments} tenantId={tenantId} />
      ) : tab === 'domains' ? (
        <AppDomainsTab app={app} />
      ) : tab === 'api-keys' ? (
        <AppApiKeysTab app={app} />
      ) : tab === 'settings' ? (
        <AppSettingsTab app={app} onChanged={reload} />
      ) : (
        <OverviewTab
          app={app}
          deployments={deployments}
          olderPreviews={data.olderPreviews}
          openIssues={openIssues}
          pendingApprovals={pendingApprovals}
          tenantId={tenantId}
          onChanged={reload}
          onReviewApproval={(aid) => setReviewingApproval(aid)}
          onDeploy={canMakePreview ? () => setDeploying(true) : undefined}
        />
      )}
      {activeApprovalId && (
        <AppApprovalDialog
          key={activeApprovalId}
          app={app}
          approvalId={activeApprovalId}
          onClose={() => {
            setReviewingApproval(null)
            if (approvalId) navigate(base, { replace: true })
          }}
          onDecided={() => {
            setApprovalsTick((n) => n + 1)
            reload()
          }}
        />
      )}
      {deploying && <MakePreviewDialog app={app} deployments={deployments} onClose={() => setDeploying(false)} />}
      {otherFolder && <UpdateFromFolderDialog app={app} deployments={deployments} onClose={() => setOtherFolder(false)} />}
    </Stack>
  )
}

/** The link to the page of a preview or a version. */
function deploymentPath(tenantId: string, d: Deployment): string {
  return tenantPath(tenantId, 'apps', d.app_id, 'versions', d.id)
}

function OverviewTab(props: {
  app: App
  deployments: Deployment[]
  /** Where the previews before those of `deployments` start, or null. */
  olderPreviews: string | null
  openIssues: Issue[]
  pendingApprovals: AppApproval[]
  tenantId: string
  onChanged: () => void
  onReviewApproval: (approvalId: string) => void
  onDeploy?: () => void
}) {
  const { app, deployments, openIssues, pendingApprovals, tenantId } = props
  const numbers = versionNumbers(deployments)
  const live = app.live_deployment
  const older = useOlderOpenPreviews(app.node.id, props.olderPreviews)
  const previews = withOlder(deployments.filter(isOpenPreview), deployments, older)
  // The folder the app is built from: the live version's, else the newest preview's (UX-4, C5).
  const from = live ?? deployments[0]
  const source = from?.source.kind === 'folder' ? from.source.node_id : undefined
  return (
    <Stack gap={4}>
      <AppApprovalsInbox app={app} approvals={pendingApprovals} onReview={props.onReviewApproval} />
      {!live && (
        <Note>
          {t('apps.notLive', { name: shownName(app.node.name) })}
          {props.onDeploy && previews.length === 0 && !searching(older) && (
            <>
              {' '}
              <Button variant="link" onClick={props.onDeploy}>
                {t('apps.preview.make')}
              </Button>
            </>
          )}
        </Note>
      )}
      {app.status.state === 'updating' && <Note role="status">{t('apps.publishing', { name: shownName(app.node.name) })}</Note>}
      <ManifestAccessOfSpace app={app} onChanged={props.onChanged} />
      <Facts>
        <Fact label={t('apps.fact.live')}>
          {live ? (
            <>
              {t('apps.fact.version', { n: numbers.get(live.id) ?? 1 })}
              {live.published_at && (
                <>
                  {', '}
                  <span title={formatDate(live.published_at)}>{t('apps.fact.published', { when: formatWhen(live.published_at) })}</span>
                  {' · '}
                  <Actor pair={live.created_by} />
                </>
              )}
            </>
          ) : (
            t('apps.fact.notYet')
          )}
        </Fact>
        <Fact label={t('apps.fact.access')}>
          {app.settings.access === 'public' ? t('apps.settings.access.public') : t('apps.settings.access.platform')}
        </Fact>
        {source && (
          <Fact label={t('apps.fact.folder')}>
            <SourceFolder tenantId={tenantId} folderId={source} />
          </Fact>
        )}
      </Facts>
      <TrafficTiles app={app} />
      {openIssues.length > 0 && (
        <section aria-labelledby="overview-issues-title">
          <Stack gap={2}>
            <Row justify="between">
              <h2 id="overview-issues-title">{t('issues.title')}</h2>
              <Link to={tenantPath(tenantId, 'apps', app.node.id, 'issues')}>{t('issues.seeAll')}</Link>
            </Row>
            <List>
              {openIssues.slice(0, 3).map((issue) => (
                <ListRow key={issue.node.id}>
                  <Row gap={2}>
                    <IssueStatusBadges issue={issue} />
                    <Link to={issuePath(tenantId, issue.node.id)}>{shownName(issue.content.title)}</Link>
                  </Row>
                  {issue.counts && (
                    <Text as="span" tone="muted" size="sm" numeric>
                      {t('issues.counts.short', { occurrences: issue.counts.occurrences, users: issue.counts.users })}
                    </Text>
                  )}
                </ListRow>
              ))}
            </List>
          </Stack>
        </section>
      )}
      <PreviewsSection items={previews} older={older} numbers={numbers} app={app} tenantId={tenantId} onChanged={props.onChanged} />
    </Stack>
  )
}

function AppIssuesTab({ app, tenantId, onChanged }: { app: App; tenantId: string; onChanged: () => void }) {
  const folder = useApi(() => loadTargetFolder(app.node.parent_id ?? undefined), [tenantId, app.node.parent_id])
  const target = folder.data ?? null
  const canFile = canFileInFolder(target?.my_role)
  const folderName = target ? (target.parent_id ? target.name : t('shell.nav.files')) : undefined
  return (
    <IssuesView
      tenantId={tenantId}
      appId={app.node.id}
      appName={app.node.name}
      canFile={canFile}
      fileFolderId={target?.id}
      fileFolderName={folderName}
      fileFolderRole={target?.my_role}
      onChanged={onChanged}
    />
  )
}

function VersionsTab(props: { app: App; deployments: Deployment[]; olderPreviews: string | null; tenantId: string; onChanged: () => void }) {
  const { app, deployments, tenantId } = props
  const numbers = versionNumbers(deployments)
  const older = useOlderOpenPreviews(app.node.id, props.olderPreviews)
  const previews = withOlder(
    deployments.filter((d) => d.environment === 'preview' && d.state !== 'expired' && d.state !== 'superseded'),
    deployments,
    older,
  )
  const ended = deployments.filter((d) => d.environment === 'preview' && (d.state === 'expired' || d.state === 'superseded'))
  const live = deployments.filter((d) => d.environment === 'live')
  return (
    <Stack gap={5}>
      <PreviewsSection items={previews} older={older} numbers={numbers} app={app} tenantId={tenantId} onChanged={props.onChanged} />
      <section aria-labelledby="versions-title">
        <Stack gap={2}>
          <h2 id="versions-title">{t('apps.versions')}</h2>
          <DeploymentList items={live} numbers={numbers} app={app} tenantId={tenantId} onChanged={props.onChanged} empty={t('apps.versions.empty')} />
        </Stack>
      </section>
      {ended.length > 0 && (
        <section aria-labelledby="ended-title">
          <Stack gap={2}>
            <h2 id="ended-title">{t('apps.previews.ended')}</h2>
            <DeploymentList items={ended} numbers={numbers} app={app} tenantId={tenantId} onChanged={props.onChanged} empty="" />
          </Stack>
        </section>
      )}
    </Stack>
  )
}

type OlderPreviews = ReturnType<typeof useOlderOpenPreviews>

/** The first look for older open previews still runs. */
const searching = (older: OlderPreviews) => older.loading && older.data === undefined

/** The previews of the newest page, then the open ones found behind it. */
function withOlder(recent: Deployment[], deployments: Deployment[], older: OlderPreviews): Deployment[] {
  const known = new Set(deployments.map((d) => d.id))
  return [...recent, ...(older.data?.items ?? []).filter((d) => !known.has(d.id))]
}

/** The list of previews, with what the bounded look for older ones found or left out (P-159). */
function PreviewsSection(props: {
  items: Deployment[]
  older: OlderPreviews
  numbers: Map<string, number>
  app: App
  tenantId: string
  onChanged: () => void
}) {
  const { items, older } = props
  return (
    <section aria-labelledby="previews-title">
      <Stack gap={2}>
        <h2 id="previews-title">{t('apps.previews')}</h2>
        {items.length === 0 && searching(older) ? (
          <Loading />
        ) : (
          <DeploymentList
            items={items}
            numbers={props.numbers}
            app={props.app}
            tenantId={props.tenantId}
            onChanged={() => {
              props.onChanged()
              older.reload()
            }}
            empty={t('apps.previews.empty')}
          />
        )}
        {older.error ? <ErrorNote error={older.error} onRetry={older.reload} /> : null}
        {older.data?.more && (
          <Text tone="muted" size="sm">
            {t('apps.previews.notAll', { n: PREVIEW_LIMIT * (1 + MAX_OLDER_PREVIEW_PAGES) })}
          </Text>
        )}
      </Stack>
    </section>
  )
}

function DeploymentList(props: { items: Deployment[]; numbers: Map<string, number>; app: App; tenantId: string; onChanged: () => void; empty: string }) {
  const { items, numbers, app, tenantId } = props
  // Where each version came from (card APP-2): the folder of a folder source, one read per folder.
  const paths = useFolderPaths(items.flatMap((d) => (d.source.kind === 'folder' ? [d.source.node_id] : [])))
  return (
    <List>
      {items.length === 0 && <ListEmpty>{props.empty}</ListEmpty>}
      {items.map((d) => {
        const badge = deploymentBadge(d)
        const folderId = d.source.kind === 'folder' ? d.source.node_id : null
        const path = folderId ? paths.get(folderId) : undefined
        return (
          <ListRow key={d.id} block>
            <Row justify="between">
              <Row gap={2}>
                <Link to={deploymentPath(tenantId, d)}>{deploymentTitle(d, numbers)}</Link>
                {badge && <Badge tone={badge.tone}>{badge.text}</Badge>}
              </Row>
              <DeploymentActions d={d} app={app} numbers={numbers} onChanged={props.onChanged} />
            </Row>
            <Text tone="muted" size="sm">
              {d.environment === 'live' && d.label ? `${shownName(d.label)} · ` : ''}
              <span title={formatDate(d.published_at ?? d.created_at)}>
                {d.environment === 'live' && d.published_at ? t('apps.fact.published', { when: formatWhen(d.published_at) }) : formatWhen(d.created_at)}
              </span>
              {' · '}
              <Actor pair={d.created_by} />
              {folderId && path && (
                <>
                  {' · '}
                  {tr('apps.deployment.fromFolder', { folder: <Link to={tenantPath(tenantId, 'files', folderId)}>{path}</Link> })}
                </>
              )}
            </Text>
          </ListRow>
        )
      })}
    </List>
  )
}

/** Open, Publish (a ready preview) and Go back (an older version). */
export function DeploymentActions({ d, app, numbers, onChanged }: { d: Deployment; app: App; numbers: Map<string, number>; onChanged: () => void }) {
  const [asking, setAsking] = useState<'publish' | 'back' | null>(null)
  const canPublish = Boolean(app.my_permissions?.publish)
  const preview = d.environment === 'preview'
  return (
    <Actions>
      {preview && d.state === 'ready' && d.url && (
        <ButtonAnchor size="sm" href={d.url} target="_blank" rel="noopener noreferrer" aria-label={t('apps.preview.open.named', { name: deploymentTitle(d, numbers) })}>
          {t('apps.preview.open')}
        </ButtonAnchor>
      )}
      {canPublish && preview && d.state === 'ready' && (
        <Button size="sm" variant="primary" onClick={() => setAsking('publish')} aria-label={t('apps.publish.named', { name: deploymentTitle(d, numbers) })}>
          {t('apps.publish')}
        </Button>
      )}
      {canPublish && d.reclaimed_at && (
        <Text tone="muted" size="sm">
          {t('apps.back.gone')}
        </Text>
      )}
      {canPublish && !preview && !d.reclaimed_at && (d.state === 'superseded' || d.state === 'rolled_back') && (
        <Button size="sm" onClick={() => setAsking('back')} aria-label={t('apps.back.named', { name: deploymentTitle(d, numbers) })}>
          {t('apps.back')}
        </Button>
      )}
      {asking && <PublishDialog d={d} app={app} numbers={numbers} back={asking === 'back'} onClose={() => setAsking(null)} onDone={onChanged} />}
    </Actions>
  )
}

/** A column that the version makes or changes, as `error.details.planned_columns` lists it. */
type NewColumn = AppApproval['changes']['planned_columns'][number]
const newColumnKey = (c: NewColumn) => JSON.stringify([c.database_id, c.schema, c.table, c.column])

/**
 * Publish a preview, or go back to an older version (copy.md 3.9, "Publish, requests and going
 * back"). The dialog is the confirmation; a person publishes at once. It shows what changes against
 * the live version first (components.md 4.31): new access, app roles and their powers, tables and
 * secrets, from the deployment's own app.yaml, so a preview that an agent or another member made
 * cannot change who may do what unseen. Going back across a table change asks once more ("Go back
 * anyway", `force`): the tables stay as they are. While the request runs, nothing closes the
 * dialog: the publish goes on at the server, and the dialog says how it ended.
 */
export function PublishDialog(props: {
  d: Deployment
  app: App
  numbers: Map<string, number>
  back: boolean
  onClose: () => void
  /** With the new live deployment (each publish and each Go back is a new version). */
  onDone: (live: Deployment | null) => void
}) {
  const { d, app, numbers, back } = props
  const { toast } = useToast()
  const navigate = useNavigate()
  const { tenant, isAdmin } = useTenant()
  const [force, setForce] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  // Who can see the new columns (journeys.md, DATABASES-1): the server names them when the publish
  // does not say, and nothing goes live before the person chose. The classes in the migrations are
  // only suggestions, whoever wrote them.
  const [columns, setColumns] = useState<NewColumn[]>([])
  const [colClasses, setColClasses] = useState<Record<string, DataClass>>({})
  const changesTables = !back && Object.keys((d.manifest as { migrations?: object } | null)?.migrations ?? {}).length > 0
  const messageId = useId()
  const live = app.live_deployment
  const liveNumber = live ? (numbers.get(live.id) ?? 1) : null
  // The new live deployment is a new version of the app node: the next number.
  const next = Math.max(0, ...numbers.values()) + 1
  const name = deploymentTitle(d, numbers)
  const appName = shownName(app.node.name)
  // A preview binds masked branches: the summary compares them by their database (read first; the
  // button stays off until then).
  const branchIds = [...new Set(d.bindings.filter((b) => b.kind === 'database_branch').map((b) => b.target_node_id))]
  const branchKey = branchIds.join(',')
  const parents = useApi(
    async () => new Map(await Promise.all(branchIds.map(async (id) => [id, await databaseOfBranch(tenant.id, id)] as const))),
    [tenant.id, branchKey],
  )
  const changes = branchIds.length && !parents.data ? null : deploymentChanges(d, live, parents.data ?? new Map())
  const hidden = [
    app.node.name,
    d.label,
    d.created_by.actor.display_name,
    ...changeTexts(changes ?? []),
    ...columns.flatMap((c) => [c.schema, c.table, c.column, c.type]),
  ].some((x) => hasHidden(x, true))
  // Check whether any entered secrets declared by this deployment still have no value (P-132).
  const declaredSecretNames = (() => {
    const raw = (d.manifest as { secrets?: unknown } | null)?.secrets
    if (Array.isArray(raw)) return raw.filter((x): x is string => typeof x === 'string')
    if (raw && typeof raw === 'object') {
      return Object.entries(raw as Record<string, unknown>)
        .filter(([, v]) => !(v && typeof v === 'object' && 'generate' in (v as object)))
        .map(([k]) => k)
    }
    return [] as string[]
  })()
  const needsSecretCheck = Boolean(app.my_permissions?.deploy) && declaredSecretNames.length > 0
  const secretsState = useApi(
    () => (needsSecretCheck ? listSecrets(app.node.id).catch(() => null) : Promise.resolve(null)),
    [app.node.id, needsSecretCheck],
  )
  const missingSecrets = secretsState.data
    ? declaredSecretNames.filter((n) => {
        const s = secretsState.data!.items.find((x) => x.name === n)
        return !s || (s.kind === 'entered' && !s.set)
      })
    : []
  const title = back ? t('apps.back.title', { name }) : t('apps.publish.title', { name })
  // Card APP-2: a version from another folder than the live one says so, with both folders.
  const newFolder = d.source.kind === 'folder' ? d.source.node_id : null
  const liveFolder = live?.source.kind === 'folder' ? live.source.node_id : null
  const folderChanged = Boolean(newFolder && liveFolder && newFolder !== liveFolder && live?.id !== d.id)
  // Card APP-1: the first publish takes `access: public` of app.yaml when this person may make the
  // app public (the space's approval, an owner or admin, `manage`); the server decides the same.
  const asksPublic =
    !back && !live && (d.manifest as { access?: unknown } | null)?.access === 'public' && (app.settings.access ?? 'platform') !== 'public'
  // Card PUBROLE-1 (Kimi's re-review, finding 4): an app that is already open to everyone before
  // its first live version is public as soon as it is published, so the dialog says so and names
  // the role that visitors without an account get.
  const alreadyPublic = !back && !live && app.settings.access === 'public'
  const pubRole = manifestPublicRole(d.manifest as Record<string, unknown> | null | undefined)
  const storedRole = app.settings.public_role ?? null
  // The server takes app.yaml's `public_role` at the first publish only when no role is stored.
  const roleFromYaml = alreadyPublic && !storedRole && pubRole !== null
  const space = useApi(
    () => (asksPublic || alreadyPublic ? getTenant(tenant.id) : Promise.resolve(null)),
    [tenant.id, asksPublic, alreadyPublic],
  )
  // An agent's preview never decides `access`, also when a person publishes it (review of APP-1,
  // item 1), and neither does an app.yaml an agent wrote, also when a person deployed it (Kimi
  // re-check of the fix): the server reads who wrote the source version, and so does the dialog.
  const byAgent = d.created_by.actor.kind !== 'user' || d.created_by.on_behalf_of !== null
  const needsWriter = (asksPublic || roleFromYaml) && !byAgent
  const written = useApi(() => (needsWriter ? manifestByPerson(d) : Promise.resolve(null)), [d.id, needsWriter])
  const agentPart = byAgent || written.data === false
  // The outcome is known only once the space's approval and the writer of app.yaml are read: until
  // then (or when a read failed) neither outcome is promised and Publish waits (Kimi review of
  // APP-1, finding 1).
  const approval = space.data?.app_approval?.public_apps
  const writerKnown = !needsWriter || (!written.loading && !written.error && typeof written.data === 'boolean')
  const accessKnown =
    !(asksPublic || alreadyPublic) || (!space.loading && !space.error && typeof approval === 'boolean' && writerKnown)
  const notApproved = approval === false
  // The server checks the person's tenant role in every space kind (a guest of a personal space
  // with `manage` is not an owner; Kimi review of APP-1, finding 2).
  const notAdmin = !isAdmin
  const opensPublic =
    asksPublic && accessKnown && approval === true && !notAdmin && !agentPart && Boolean(app.my_permissions?.configure)
  const staysShared = asksPublic && accessKnown && !opensPublic
  // Visitors without an account get the stored role when the new version declares it, else
  // app.yaml's role when a person wrote it and may configure the app: the server decides the same
  // (it never replaces a stored role at a publish).
  const isPublicAfter = alreadyPublic && accessKnown && approval === true
  const log = useLogDays(tenant.id, opensPublic || isPublicAfter)
  const noticeShown = !(opensPublic || isPublicAfter) || log.days !== undefined
  const newRoles = (d.manifest as { roles?: unknown } | null)?.roles
  const declared = (role: string) =>
    Boolean(newRoles && typeof newRoles === 'object' && !Array.isArray(newRoles) && Object.hasOwn(newRoles, role))
  const yamlRoleApplies = opensPublic || (roleFromYaml && !agentPart && Boolean(app.my_permissions?.configure))
  const roleAfter = !(opensPublic || isPublicAfter)
    ? null
    : storedRole
      ? declared(storedRole)
        ? storedRole
        : null
      : yamlRoleApplies
        ? pubRole
        : null
  const message = back
    ? force
      ? t('apps.back.migration')
      : t('apps.back.text', { name, live: liveNumber ?? 0 })
    : liveNumber
      ? t('apps.publish.text', { n: next, app: appName, live: liveNumber })
      : opensPublic
        ? t('apps.publish.firstPublic', { n: next, app: appName })
        : isPublicAfter
          ? t('apps.publish.firstOpen', { n: next, app: appName })
          : t('apps.publish.first', { n: next, app: appName })

  async function confirm() {
    setBusy(true)
    setError(undefined)
    let res: Deployment | null = null
    try {
      const classes: PublishClass[] | undefined = changesTables
        ? columns.map((c) => ({
            database_id: c.database_id,
            schema: c.schema,
            table: c.table,
            column: c.column,
            class: colClasses[newColumnKey(c)] ?? startClass(c),
          }))
        : undefined
      const answer = await publish(app.node.id, d.id, force, classes)
      res = 'id' in answer ? answer : null
    } catch (e) {
      setBusy(false)
      if (e instanceof RuumApiError && e.hint === 'classes_needed' && Array.isArray(e.details?.planned_columns)) {
        setColumns(e.details.planned_columns as NewColumn[])
        return
      }
      // A rollback across a table change needs `force` (publishAppDeployment).
      if (back && !force && e instanceof RuumApiError && e.status === 409 && e.code === 'conflict' && e.hint === 'force_rollback') {
        setForce(true)
        return
      }
      setError(e)
      return
    }
    props.onClose()
    props.onDone(res)
    const published = res
    if (!back && published?.migrations.some((m) => m.closed_to_public?.length)) {
      // The version page names what each migration closed: too long for a toast.
      toast(t('apps.publish.doneClosed', { app: appName, n: next }), {
        action: {
          label: t('apps.publish.showVersion'),
          run: () => navigate(tenantPath(tenant.id, 'apps', app.node.id, 'versions', published.id)),
        },
      })
      return
    }
    toast(
      back ? t('apps.back.done', { name }) : t('apps.publish.done', { app: appName, n: next }),
      back && live
        ? {
            undo: async () => {
              await publish(app.node.id, live.id, false, undefined, app.node.tenant_id)
              props.onDone(null)
              return t('apps.back.undone', { n: liveNumber ?? 1 })
            },
          }
        : undefined,
    )
  }

  return (
    // Escape and the close button do nothing while the request runs (design-system 4.12).
    <Dialog title={title} open onClose={() => !busy && props.onClose()} describedBy={messageId}>
      <Stack gap={4}>
        {hidden && <Note tone="warning">{t('apps.changes.hiddenChars')}</Note>}
        {byAgent && <UntrustedNote>{t('apps.publish.agentPreviewMark')}</UntrustedNote>}
        <ChangeSummary d={d} changes={changes} />
        {missingSecrets.length > 0 && (
          <Note tone="warning">{t('apps.approvals.secretsMissing', { names: missingSecrets.map(shownName).join(', ') })}</Note>
        )}
        {folderChanged && (
          <Note tone="warning">
            {tr('apps.publish.otherFolder', {
              folder: <SourceFolder tenantId={tenant.id} folderId={newFolder!} explainHidden />,
              live: <SourceFolder tenantId={tenant.id} folderId={liveFolder!} explainHidden />,
            })}
          </Note>
        )}
        {columns.length > 0 && (
          <Stack gap={2}>
            <h3>{t('apps.approvals.columnsTitle')}</h3>
            <Text role="status">{t('apps.publish.columnsHelp')}</Text>
            <Text tone="muted" size="sm">
              {t('apps.approvals.classesHelp')}
            </Text>
            {columns.map((c) => {
              const key = newColumnKey(c)
              return (
                <ColumnChoice
                  key={key}
                  c={c}
                  scope={c.database_id}
                  value={colClasses[key] ?? startClass(c)}
                  disabled={busy}
                  onChange={(cls) => setColClasses((prev) => ({ ...prev, [key]: cls }))}
                />
              )
            })}
          </Stack>
        )}
        {/* A status: the question changes in place when going back needs a second yes. */}
        <Text id={messageId} role={back ? 'status' : undefined}>
          {message}
        </Text>
        {(opensPublic || isPublicAfter) && (
          <Text>{roleAfter ? t('apps.settings.publicRole.role', { role: shownName(roleAfter) }) : t('apps.settings.publicRole.none')}</Text>
        )}
        {(opensPublic || isPublicAfter) && <PublicPrivacy app={app} log={log} />}
        {staysShared && (
          <Note tone="warning">
            <Stack gap={2}>
              <Text>{t('apps.publish.publicNotYet', { app: appName })}</Text>
              {notApproved ? (
                <Text>{t('apps.error.publicNotApproved', { space: shownName(tenant.name) })}</Text>
              ) : notAdmin ? (
                <Text>{t('apps.error.publicNotOwner', { space: shownName(tenant.name) })}</Text>
              ) : agentPart ? (
                <Text>{t('apps.publish.publicAgentPreview')}</Text>
              ) : null}
            </Stack>
          </Note>
        )}
        {(asksPublic || alreadyPublic) && space.error ? <ErrorNote error={space.error} onRetry={space.reload} /> : null}
        {needsWriter && written.error ? <ErrorNote error={written.error} onRetry={written.reload} /> : null}
        <AppErrorNote error={error} space={tenant.name} />
        <Actions>
          <Button onClick={props.onClose} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button variant="primary" disabled={busy || changes === null || !accessKnown || !noticeShown} busy={busy} onClick={() => void confirm()}>
            {back ? (force ? t('apps.back.anyway') : t('apps.back')) : t('apps.publish')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}

/**
 * Make a preview (copy.md 3.9): from the folder of the newest deployment, or from the folder the app
 * is in. An optional label names it in the lists ("Sortable plant list").
 */
function MakePreviewDialog({ app, deployments, onClose }: { app: App; deployments: Deployment[]; onClose: () => void }) {
  const navigate = useNavigate()
  const { tenant } = useTenant()
  const [label, setLabel] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const last = deployments[0]
  const fromFolder = last ? (last.source.kind === 'folder' ? last.source.node_id : null) : (app.node.parent_id ?? null)
  return (
    <Dialog title={t('apps.preview.make.title', { name: shownName(app.node.name) })} open onClose={() => !busy && onClose()}>
      <Stack
        as="form"
        gap={4}
        onSubmit={async (e) => {
          e.preventDefault()
          setBusy(true)
          setError(undefined)
          try {
            const text = label.trim() || undefined
            const d = last ? await deployAgain(app.node.id, last, text) : await deployFolder(app.node.id, app.node.parent_id!, text)
            onClose()
            // The new preview's page shows its steps at once, from this answer (UX-4).
            navigate(deploymentPath(tenant.id, d), { state: { deployment: d } satisfies DeploymentPageState })
          } catch (err) {
            setError(err)
            setBusy(false)
          }
        }}
      >
        <Text>{t('apps.preview.make.text')}</Text>
        {/* Which folder it packs (card APP-2): after "Use another folder", the newest preview's. */}
        {fromFolder && <Text>{tr('apps.preview.make.from', { folder: <SourceFolder tenantId={tenant.id} folderId={fromFolder} explainHidden /> })}</Text>}
        <Field label={t('apps.preview.label')} hint={t('apps.preview.labelHint')}>
          <TextInput maxLength={200} value={label} onChange={(e) => setLabel(e.target.value)} placeholder={t('apps.preview.labelPlaceholder')} />
        </Field>
        <AppErrorNote error={error} space={tenant.name} deploy />
        <Actions>
          <Button onClick={onClose} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" variant="primary" busy={busy} disabled={busy}>
            {t('apps.preview.make')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}

