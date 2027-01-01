import { useCallback, useEffect, useState } from 'react'
import { Link, Navigate, useParams, useSearchParams } from 'react-router'
import { RuumApiError } from '../../api/client'
import { retryable } from '../../api/errors'
import { useApi } from '../../api/useApi'
import { usePagedApi } from '../../api/usePagedApi'
import { Actor } from '../../app/names'
import { tenantPath, useTenant } from '../../app/tenant'
import { useSession } from '../../app/useSession'
import { FailedPage } from '../../components/FailedPage'
import { formatBytes, formatTime } from '../../components/format'
import { t, tr } from '../../i18n'
import { Badge, EmptyState, ErrorNote, Loaded, Loading, Note, PageBody, Tabs, Text, Toolbar, type BadgeTone } from '../../ui'
import { NotFoundPage } from '../NotFound'
import { isNoAccess, loadAncestors } from '../files/api'
import { ItemCrumbs } from '../files/ItemCrumbs'
import { AgentAccess } from './AgentAccess'
import { FailedCopy } from './FailedCopy'
import { getDatabase, getNode, listAllAgents, listApprovals, type Database } from './api'
import { BackupsTab } from './BackupsTab'
import { GiveAccessDialog } from './GiveAccessDialog'
import { databasePath, decidable, readGivePrefill, shownName, statusWord, useNow, type AgentContext } from './helpers'
import { Overview } from './Overview'
import { RequestDialog } from './RequestDialog'

const statusTone: Record<Database['status']['state'], BadgeTone> = {
  provisioning: 'primary',
  ready: 'success',
  updating: 'primary',
  degraded: 'warning',
  suspended: 'warning',
  failed: 'danger',
  deleted: 'neutral',
}

/**
 * A database (`/t/<space>/databases/<id>`, screens S2 and S6): the header, the breadcrumbs of its
 * folder and the tabs Overview and Agent access. `?request=<id>` opens a request of an agent (the
 * `review_url` of the server), `?give=<kind>&agent=<id>&minutes=<n>` the give-access prompt,
 * prefilled. Neither decides or gives anything without the person's click.
 */
export function DatabasePage({ tab }: { tab: 'overview' | 'access' | 'backups' }) {
  const { nodeId = '' } = useParams()
  const { tenant } = useTenant()
  return <DatabaseResource key={tenant.id + '/' + nodeId} nodeId={nodeId} tenantId={tenant.id} tab={tab} />
}

function DatabaseResource({ nodeId, tenantId, tab }: { nodeId: string; tenantId: string; tab: 'overview' | 'access' | 'backups' }) {
  const database = useApi(() => getDatabase(tenantId, nodeId), [tenantId, nodeId])

  if (database.error instanceof RuumApiError && database.error.status === 404) return <NotADatabase tenantId={tenantId} nodeId={nodeId} />
  if (database.error instanceof RuumApiError && database.error.status === 403) return <NoPermission />

  const stale = database.data !== undefined && Boolean(database.error) && retryable(database.error)
  if (database.error && !stale) return <DatabaseFailed tenantId={tenantId} nodeId={nodeId} error={database.error} onRetry={database.reload} />
  return (
    <PageBody>
      <ErrorNote error={stale ? database.error : undefined} onRetry={database.reload} />
      <Loaded state={stale ? { ...database, error: undefined } : database} skeleton={4}>
        {(db) => <DatabaseView key={db.node.id} db={db} tab={tab} tenantId={tenantId} reloadDatabase={database.reload} />}
      </Loaded>
    </PageBody>
  )
}

/**
 * The database did not answer. Its name and folders come from the file tree, which often still does;
 * when it does not either, the page keeps the way back to Files.
 */
function DatabaseFailed({ tenantId, nodeId, error, onRetry }: { tenantId: string; nodeId: string; error: unknown; onRetry: () => void }) {
  const known = useApi(async () => {
    const node = await getNode(tenantId, nodeId)
    return { node, folders: (await loadAncestors(node).catch(() => undefined))?.slice(0, -1) }
  }, [tenantId, nodeId])
  // An item that the person may not open (any more) is not named.
  const seen = isNoAccess(known.error) ? undefined : known.data
  const name = seen?.node.name
  return (
    <FailedPage
      crumbs={<ItemCrumbs folders={seen?.folders} failed={!seen?.folders} name={name} />}
      title={name && shownName(name)}
      error={error}
      onRetry={() => {
        onRetry()
        known.reload()
      }}
    />
  )
}

function DatabaseView({ db, tab, tenantId, reloadDatabase }: { db: Database; tab: 'overview' | 'access' | 'backups'; tenantId: string; reloadDatabase: () => void }) {
  const nodeId = db.node.id
  const { me } = useSession()
  const meId = me.user.id
  const [search, setSearch] = useSearchParams()
  const [giving, setGiving] = useState(false)
  // Lists of the tabs load again when this changes (after each action and on window focus, U2A-D3).
  const [version, setVersion] = useState(0)
  const pending = usePagedApi((cursor) => listApprovals(tenantId, nodeId, cursor, 'pending'), [tenantId, nodeId, version])
  const agents = useApi(() => listAllAgents(tenantId), [tenantId, version])
  const ancestors = useApi(() => loadAncestors(db.node), [nodeId, db.node.parent_id])
  const now = useNow()

  const reloadAll = useCallback(() => {
    reloadDatabase()
    setVersion((v) => v + 1)
  }, [reloadDatabase])

  useEffect(() => {
    window.addEventListener('focus', reloadAll)
    return () => window.removeEventListener('focus', reloadAll)
  }, [reloadAll])

  const requestId = search.get('request')
  const giveFromLink = search.has('give')

  function closeParams(...names: string[]) {
    const next = new URLSearchParams(search)
    for (const n of names) next.delete(n)
    setSearch(next, { replace: true })
  }

  const ctx: AgentContext = { // A failed reload drops what an earlier load knew: the agent checks fail closed.
    agents: agents.error ? [] : (agents.data ?? []),
    agentsLoaded: agents.data !== undefined || agents.error !== undefined,
    agentsError: agents.error,
    ancestors: ancestors.error ? null : (ancestors.data?.map((n) => n.id) ?? null),
    ancestorsError: ancestors.error, now }
  const waiting = decidable(pending.data?.items ?? [], db, meId, ctx)
  const own = ctx.agents.filter((a) => a.owner_id === meId)
  return (
    <>
      <ItemCrumbs folders={ancestors.data?.slice(0, -1)} failed={Boolean(ancestors.error)} name={db.node.name} />
      <Toolbar>
        <h1>{shownName(db.node.name)}</h1>
        <Badge tone={statusTone[db.status.state]}>{statusWord(db.status.state)}</Badge>
      </Toolbar>
      <Text tone="muted">{t('database.engine', { engine: db.manifest.engine, version: db.manifest.version })}</Text>
      <Tabs
        label={t('database.tabs')}
        items={[
          { to: databasePath(tenantId, nodeId), label: t('database.tab.overview'), end: true },
          {
            to: databasePath(tenantId, nodeId, 'access'),
            label: waiting.length ? t('database.tab.accessCount', { n: waiting.length }) : t('database.tab.access'),
          },
          { to: databasePath(tenantId, nodeId, 'backups'), label: t('database.tab.backups') },
        ]}
      />
      {db.status.state === 'failed' && db.status.reason === 'copy_failed'
        ? <FailedCopy node={db.node} />
        : <StatusLine db={db} />}
      {db.branch_of && <BranchBanner db={db} tenantId={tenantId} />}
      {tab === 'overview' ? (
        <Overview db={db} tenantId={tenantId} waiting={waiting} onReview={(id) => setSearch({ request: id })} version={version} />
      ) : tab === 'backups' ? (
        <BackupsTab db={db} tenantId={tenantId} version={version} onChanged={reloadAll} />
      ) : (
        <AgentAccess
          db={db}
          tenantId={tenantId}
          meId={meId}
          ctx={ctx}
          pending={pending}
          ownAgents={own}
          agentsLoading={agents.loading && !agents.data}
          onReview={(id) => setSearch({ request: id })}
          onGive={() => setGiving(true)}
          onChanged={reloadAll}
          version={version}
        />
      )}
      {requestId && (
        <RequestDialog
          key={requestId}
          tenantId={tenantId}
          db={db}
          approvalId={requestId}
          meId={meId}
          ctx={ctx}
          onClose={() => closeParams('request')}
          onDecided={reloadAll}
        />
      )}
      {(giving || giveFromLink) && (
        <GiveAccessDialog
          tenantId={tenantId}
          db={db}
          meId={meId}
          ctx={ctx}
          agentsLoading={agents.loading && !agents.data}
          prefill={giveFromLink ? readGivePrefill(search) : null}
          onClose={() => {
            setGiving(false)
            if (giveFromLink) closeParams('give', 'agent', 'minutes')
          }}
          onGiven={reloadAll}
        />
      )}
    </>
  )
}

/** What a state other than Ready means, in words (copy.md 3.8, "Status"). */
function StatusLine({ db }: { db: Database }) {
  const name = db.node.name
  const reason = db.status.reason ?? 'other'
  switch (db.status.state) {
    case 'provisioning':
      return <Note>{t('database.line.provisioning', { name })}</Note>
    case 'updating':
      return <Note>{t('database.line.updating', { name })}</Note>
    case 'suspended':
      return (
        <Note tone="warning">
          {db.node.trashed_at
            ? t('database.line.trash', { name })
            : t('database.line.overLimit', { name, limit: formatBytes(db.limits.max_size_bytes) })}
        </Note>
      )
    case 'degraded':
      return <Note tone="warning">{t('database.line.degraded', { name, reason: t('database.reason', { reason }) })}</Note>
    case 'failed':
      return <Note tone="danger">{t('database.line.failed', { name, reason: t('database.reason', { reason }) })}</Note>
    default:
      return null
  }
}

/** The branch banner of S7, on every tab of a branch. */
function BranchBanner({ db, tenantId }: { db: Database; tenantId: string }) {
  const parentId = db.branch_of ?? ''
  const parent = useApi(() => getNode(tenantId, parentId).catch(() => null), [tenantId, parentId])
  return (
    <Note>
      {tr('database.branchBanner', {
        name: parent.data?.name ?? t('database.branchBanner.parent'),
        data: db.branch_data ?? 'masked',
        who: <Actor pair={db.node.created_by} />,
        time: formatTime(db.node.created_at),
      })}
    </Note>
  )
}

/** A node that is not a database: a folder goes to Files, a file to its own page. */
function NotADatabase({ tenantId, nodeId }: { tenantId: string; nodeId: string }) {
  const node = useApi(() => getNode(tenantId, nodeId), [tenantId, nodeId])
  if (node.data) {
    const n = node.data
    return <Navigate to={n.kind === 'folder' ? tenantPath(n.tenant_id, 'files', n.id) : tenantPath(n.tenant_id, 'item', n.id)} replace />
  }
  if (node.error instanceof RuumApiError && node.error.status === 403) return <NoPermission />
  if (node.error && retryable(node.error)) return <FailedPage crumbs={<ItemCrumbs failed />} error={node.error} onRetry={node.reload} />
  if (node.error) return <NotFoundPage inShell />
  return (
    <PageBody>
      <Loading />
    </PageBody>
  )
}

/** The common "No permission" state (journeys, common states). */
function NoPermission() {
  return (
    <PageBody>
      <EmptyState icon="info" title={t('database.noPermission')}>
        <Link to="/">{t('common.goToFiles')}</Link>
      </EmptyState>
    </PageBody>
  )
}
