// Issues list and board view (card U-4a, docs/ux/apps/screens.md A8, design 9.7).
// Used both on an app's Issues tab (`appId`) and on the folder/project/space Issues page (`within`).
// Supports filters (status, source, kind, assignee), sorting, paging (`usePagedApi` + `LoadMore`),
// List and Board views, empty states, and filing a new issue when permitted.

import { useState } from 'react'
import { Link } from 'react-router'
import type { Schemas } from '../../api/client'
import { useApi } from '../../api/useApi'
import { usePagedApi } from '../../api/usePagedApi'
import { useSession } from '../../app/useSession'
import { useTenant } from '../../app/tenant'
import { formatDate, formatNumber, formatWhen } from '../../components/format'
import { t } from '../../i18n'
import {
  Actions,
  Badge,
  Button,
  Card,
  Columns,
  EmptyState,
  ErrorNote,
  Field,
  Grow,
  List,
  ListEmpty,
  ListRow,
  Loaded,
  LoadMore,
  Menu,
  Row,
  Select,
  shownName,
  Stack,
  Text,
  Toolbar,
  useToast,
} from '../../ui'
import {
  issuePath,
  listIssues,
  loadAssignees,
  updateIssue,
  type AssigneeOption,
  type Issue,
  type IssueSort,
  type IssueSource,
  type IssueStatus,
} from './api'
import { CreateIssueDialog } from './CreateIssueDialog'
import {
  BOARD_COLUMNS,
  canEditIssue,
  groupForBoard,
  issueErrorText,
  issueKindOf,
  kindLabel,
  statusLabel,
  type IssueKind,
} from './helpers'
import { IssueAssigneeText, IssueSourceText, IssueStatusBadges } from './IssueValue'

type StatusFilter = 'all' | IssueStatus
type SourceFilter = 'all' | IssueSource
type KindFilter = 'all' | IssueKind

export function IssuesView(props: {
  tenantId: string
  appId?: string
  appName?: string
  within?: string
  canFile: boolean
  fileFolderId?: string
  fileFolderName?: string
  fileFolderRole?: Schemas['Role'] | null
  initialView?: 'list' | 'board'
  onViewChange?: (view: 'list' | 'board') => void
  onChanged?: () => void
}) {
  const { tenantId, appId, appName, within } = props
  const { role } = useTenant()
  const { me } = useSession()
  const { toast } = useToast()

  const [view, setView] = useState<'list' | 'board'>(props.initialView ?? 'list')
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('all')
  const [sourceFilter, setSourceFilter] = useState<SourceFilter>('all')
  const [kindFilter, setKindFilter] = useState<KindFilter>('all')
  const [assigneeFilter, setAssigneeFilter] = useState<string>('')
  const [sort, setSort] = useState<IssueSort>(appId ? 'last_seen' : 'updated')
  const [creating, setCreating] = useState(false)
  const [moveError, setMoveError] = useState<unknown>()
  const [movingId, setMovingId] = useState<string | null>(null)

  const assigneesApi = useApi(
    () => loadAssignees(tenantId, role !== 'guest', { id: me.user.id, name: me.user.display_name }),
    [tenantId, role, me.user.id, me.user.display_name],
  )

  // In board view we always load across statuses so every column is populated.
  const effectiveStatus = view === 'board' ? undefined : statusFilter === 'all' ? undefined : statusFilter

  const paged = usePagedApi(
    (cursor) =>
      listIssues({
        within,
        app_id: appId,
        status: effectiveStatus,
        source: sourceFilter === 'all' ? undefined : sourceFilter,
        assignee: assigneeFilter || undefined,
        sort,
        cursor,
        limit: 50,
      }),
    [tenantId, within, appId, effectiveStatus, sourceFilter, assigneeFilter, sort],
  )

  const hasFilters = statusFilter !== 'all' || sourceFilter !== 'all' || kindFilter !== 'all' || assigneeFilter !== ''

  function clearFilters() {
    setStatusFilter('all')
    setSourceFilter('all')
    setKindFilter('all')
    setAssigneeFilter('')
  }

  function switchView(next: 'list' | 'board') {
    setView(next)
    props.onViewChange?.(next)
  }

  async function moveStatus(issue: Issue, nextStatus: 'open' | 'in_progress' | 'closed') {
    setMovingId(issue.node.id)
    setMoveError(undefined)
    try {
      await updateIssue(issue.node.id, { status: nextStatus }, issue.node.revision)
      toast(t('issues.statusChanged', { title: shownName(issue.content.title), status: statusLabel(nextStatus) }))
      paged.reload()
      props.onChanged?.()
    } catch (err) {
      setMoveError(err)
    } finally {
      setMovingId(null)
    }
  }

  const assigneeOptions = mergeAssignees(assigneesApi.data ?? [], paged.data?.items ?? [])

  return (
    <Stack gap={4}>
      <Toolbar>
        <Row gap={2} align="end">
          {view === 'list' && (
            <Field label={t('issues.filter.status')}>
              <Select width="auto" value={statusFilter} onChange={(e) => setStatusFilter(e.target.value as StatusFilter)}>
                <option value="all">{t('issues.filter.status.all')}</option>
                <option value="open">{statusLabel('open')}</option>
                <option value="in_progress">{statusLabel('in_progress')}</option>
                <option value="regressed">{statusLabel('regressed')}</option>
                <option value="closed">{statusLabel('closed')}</option>
              </Select>
            </Field>
          )}
          <Field label={t('issues.filter.source')}>
            <Select width="auto" value={sourceFilter} onChange={(e) => setSourceFilter(e.target.value as SourceFilter)}>
              <option value="all">{t('issues.filter.source.all')}</option>
              <option value="monitoring">{t('issues.filter.source.monitoring')}</option>
              <option value="report">{t('issues.filter.source.report')}</option>
              <option value="person">{t('issues.filter.source.person')}</option>
              <option value="agent">{t('issues.filter.source.agent')}</option>
            </Select>
          </Field>
          <Field label={t('issues.filter.kind')}>
            <Select width="auto" value={kindFilter} onChange={(e) => setKindFilter(e.target.value as KindFilter)}>
              <option value="all">{t('issues.filter.kind.all')}</option>
              <option value="bug">{kindLabel('bug')}</option>
              <option value="feature">{kindLabel('feature')}</option>
              <option value="question">{kindLabel('question')}</option>
              <option value="error">{kindLabel('error')}</option>
            </Select>
          </Field>
          <Field label={t('issues.filter.assignee')}>
            <Select width="auto" value={assigneeFilter} onChange={(e) => setAssigneeFilter(e.target.value)}>
              <option value="">{t('issues.filter.assignee.all')}</option>
              {assigneeOptions.map((opt) => (
                <option key={opt.id} value={opt.id}>
                  {opt.kind === 'agent'
                    ? opt.ownerName
                      ? t('actor.agentOf', { name: shownName(opt.name), person: shownName(opt.ownerName) })
                      : shownName(opt.name)
                    : shownName(opt.name)}
                </option>
              ))}
            </Select>
          </Field>
          <Field label={t('issues.sort.label')}>
            <Select width="auto" value={sort} onChange={(e) => setSort(e.target.value as IssueSort)}>
              <option value="updated">{t('issues.sort.updated')}</option>
              <option value="last_seen">{t('issues.sort.last_seen')}</option>
              <option value="count">{t('issues.sort.count')}</option>
              <option value="users">{t('issues.sort.users')}</option>
            </Select>
          </Field>
        </Row>
        <Actions>
          <Row gap={1} role="group" aria-label={t('issues.view.label')}>
            <Button size="sm" variant={view === 'list' ? 'secondary' : 'quiet'} aria-pressed={view === 'list'} onClick={() => switchView('list')}>
              {t('issues.view.list')}
            </Button>
            <Button size="sm" variant={view === 'board' ? 'secondary' : 'quiet'} aria-pressed={view === 'board'} onClick={() => switchView('board')}>
              {t('issues.view.board')}
            </Button>
          </Row>
          {props.canFile && props.fileFolderId && (
            <Button variant="primary" icon="plus" onClick={() => setCreating(true)}>
              {t('issues.new')}
            </Button>
          )}
        </Actions>
      </Toolbar>

      <ErrorNote error={moveError} text={issueErrorText(moveError)} />

      <Loaded state={paged} skeleton={4}>
        {({ items }) => {
          const visible = kindFilter === 'all' ? items : items.filter((i) => issueKindOf(i.content.template_ref.template_id) === kindFilter)
          if (visible.length === 0) {
            if (hasFilters) {
              return (
                <EmptyState title={t('issues.empty.filtered.title')}>
                  <Button onClick={clearFilters}>{t('issues.empty.clearFilters')}</Button>
                </EmptyState>
              )
            }
            return (
              <EmptyState
                title={appId ? t('issues.empty.app.title') : t('issues.empty.folder.title')}
                text={appId ? t('issues.empty.app.text') : t('issues.empty.folder.text')}
              >
                {props.canFile && props.fileFolderId && (
                  <Button variant="primary" onClick={() => setCreating(true)}>
                    {t('issues.new')}
                  </Button>
                )}
              </EmptyState>
            )
          }

          if (view === 'board') {
            const grouped = groupForBoard(visible)
            return (
              <Columns aria-label={t('issues.board.label')}>
                {BOARD_COLUMNS.map((col) => {
                  const colItems = grouped[col]
                  const headingId = `board-col-${col}`
                  return (
                    <Card key={col} as="section" aria-labelledby={headingId}>
                      <Row justify="between">
                        <h2 id={headingId}>{statusLabel(col)}</h2>
                        <Badge>{formatNumber(colItems.length)}</Badge>
                      </Row>
                      <List>
                        {colItems.length === 0 && <ListEmpty>{t('issues.board.empty')}</ListEmpty>}
                        {colItems.map((issue) => (
                          <BoardCardRow
                            key={issue.node.id}
                            issue={issue}
                            tenantId={tenantId}
                            appName={appName}
                            column={col}
                            busy={movingId === issue.node.id}
                            onMove={(target) => void moveStatus(issue, target)}
                          />
                        ))}
                      </List>
                    </Card>
                  )
                })}
              </Columns>
            )
          }

          return (
            <List aria-label={t('issues.list.label')}>
              {visible.map((issue) => (
                <IssueListRow key={issue.node.id} issue={issue} tenantId={tenantId} appName={appName} />
              ))}
            </List>
          )
        }}
      </Loaded>

      <LoadMore state={paged} />

      {creating && props.fileFolderId && (
        <CreateIssueDialog
          parentId={props.fileFolderId}
          folderName={props.fileFolderName}
          folderRole={props.fileFolderRole}
          appId={appId}
          appName={appName}
          onClose={() => setCreating(false)}
          onCreated={() => {
            paged.reload()
            props.onChanged?.()
          }}
        />
      )}
    </Stack>
  )
}

function IssueListRow({ issue, tenantId, appName }: { issue: Issue; tenantId: string; appName?: string }) {
  const kind = issueKindOf(issue.content.template_ref.template_id)
  const counts = issue.counts
  const lastAt = counts?.last_seen_at ?? issue.node.updated_at
  return (
    <ListRow block>
      <Row justify="between" gap={2}>
        <Row gap={2}>
          <IssueStatusBadges issue={issue} />
          <Link to={issuePath(tenantId, issue.node.id)}>{shownName(issue.content.title)}</Link>
          <Badge tone="neutral">{kindLabel(kind)}</Badge>
        </Row>
        {counts && (
          <Text as="span" size="sm" numeric>
            {t('issues.counts.short', {
              occurrences: counts.occurrences,
              users: counts.users,
            })}
          </Text>
        )}
      </Row>
      <Row gap={2}>
        <Text as="span" tone="muted" size="sm">
          <IssueSourceText issue={issue} appName={appName} />
          {' · '}
          <span title={formatDate(lastAt)}>
            {counts ? t('issues.lastSeen', { when: formatWhen(lastAt) }) : formatWhen(lastAt)}
          </span>
          {issue.content.assignee && (
            <>
              {' · '}
              {t('issues.assignedTo')}{' '}
              <IssueAssigneeText assignee={issue.content.assignee} />
            </>
          )}
        </Text>
      </Row>
    </ListRow>
  )
}

function BoardCardRow(props: {
  issue: Issue
  tenantId: string
  appName?: string
  column: 'open' | 'in_progress' | 'closed'
  busy: boolean
  onMove: (target: 'open' | 'in_progress' | 'closed') => void
}) {
  const { issue, tenantId, column, busy } = props
  const kind = issueKindOf(issue.content.template_ref.template_id)
  const editable = canEditIssue(issue.node.my_role)
  const targets = BOARD_COLUMNS.filter((c) => c !== column)
  return (
    <ListRow block>
      <Row justify="between" gap={2}>
        <Grow>
          <Stack gap={1}>
            <Link to={issuePath(tenantId, issue.node.id)}>{shownName(issue.content.title)}</Link>
            <Row gap={1}>
              {issue.content.status === 'regressed' && <Badge tone="warning">{statusLabel('regressed')}</Badge>}
              <Badge tone="neutral">{kindLabel(kind)}</Badge>
            </Row>
          </Stack>
        </Grow>
        {editable && (
          <Menu
            icon="more"
            ariaLabel={t('issues.board.moveMenu', { title: shownName(issue.content.title) })}
            quiet
            size="sm"
            align="end"
            disabled={busy}
            items={targets.map((target) => ({
              label: t('issues.board.moveTo', { status: statusLabel(target) }),
              onSelect: () => props.onMove(target),
            }))}
          />
        )}
      </Row>
      <Text as="span" tone="muted" size="sm">
        <IssueSourceText issue={issue} appName={props.appName} />
        {issue.counts && (
          <>
            {' · '}
            {t('issues.counts.short', {
              occurrences: issue.counts.occurrences,
              users: issue.counts.users,
            })}
          </>
        )}
        {issue.content.assignee && (
          <>
            {' · '}
            <IssueAssigneeText assignee={issue.content.assignee} />
          </>
        )}
      </Text>
    </ListRow>
  )
}

/** Merges space members/agents with any assignees already present on the loaded issues. */
function mergeAssignees(options: AssigneeOption[], issues: Issue[]): AssigneeOption[] {
  const map = new Map(options.map((o) => [o.id, o]))
  for (const item of issues) {
    const a = item.content.assignee
    if (!a || map.has(a.id)) continue
    if (a.kind === 'user' || a.kind === 'agent') {
      map.set(a.id, { id: a.id, kind: a.kind, name: a.display_name ?? t('actor.someone') })
    }
  }
  return [...map.values()]
}
