// Single issue page (`/t/<space>/issues/<id>`, card U-4a, docs/ux/apps/screens.md A11, J19).
// Shows fields (with privacy markers for hidden/stand-in values, never attempting reveal),
// allowed status changes, assignee, mute, Fix with an agent, report summary (when returned by
// the API for editors), and error occurrences (listIssueEvents, paged, hidden when not allowed).
// Every update sends `If-Match: "<revision>"` and prompts reload on `412 precondition_failed`.

import { useState, type FormEvent } from 'react'
import { Link, useParams } from 'react-router'
import { RuumApiError } from '../../api/client'
import { retryable } from '../../api/errors'
import { useApi } from '../../api/useApi'
import { usePagedApi } from '../../api/usePagedApi'
import { Actor } from '../../app/names'
import { useNavPlace } from '../../app/navPlace'
import { tenantPath, useTenant } from '../../app/tenant'
import { useSession } from '../../app/useSession'
import { FailedPage } from '../../components/FailedPage'
import { formatDate, formatDay, formatNumber, formatShortDate, formatWhen, formatWhenInline } from '../../components/format'
import { t } from '../../i18n'
import {
  Actions,
  Badge,
  Breadcrumbs,
  Button,
  Card,
  Checkbox,
  Code,
  Crumb,
  CurrentCrumb,
  ErrorNote,
  Fact,
  Facts,
  Field,
  Fieldset,
  List,
  ListEmpty,
  ListRow,
  Loaded,
  LoadMore,
  Menu,
  Note,
  revealHidden,
  Row,
  Select,
  shownName,
  Stack,
  Table,
  TBody,
  Td,
  Text,
  TextArea,
  TextInput,
  Th,
  THead,
  Toolbar,
  Tr,
  useToast,
  type MenuItem,
} from '../../ui'
import { getApp } from '../apps/api'
import { loadAncestors } from '../files/api'
import {
  createIssueRevealRequest,
  getIssue,
  issuePath,
  issuesPath,
  listIssueEvents,
  listIssueTemplates,
  loadAssignees,
  updateIssue,
  type AssigneeOption,
  type Issue,
  type IssueEvent,
  type IssueStatus,
  type UpdateIssueRequest,
} from './api'
import {
  agentSafeTitle,
  availableTemplates,
  canEditIssue,
  containsPrivacyMarker,
  fieldDefsForIssue,
  fieldLabel,
  fieldOptionLabel,
  isMuted,
  issueErrorText,
  issueKindOf,
  kindLabel,
  MANUAL_STATUSES,
  muteUntilIso,
  statusLabel,
} from './helpers'
import { IssueAssigneeText, IssueFieldValue, IssueSourceText, IssueStatusBadges, PseudonymChip } from './IssueValue'

export function IssuePage() {
  const { issueId = '' } = useParams()
  const { tenant } = useTenant()
  // Each issue on its own: an issue that fails never shows the data of the one before.
  return <IssueResource key={`${tenant.id}/${issueId}`} issueId={issueId} tenantId={tenant.id} />
}

function IssueResource({ issueId, tenantId }: { issueId: string; tenantId: string }) {
  const state = useApi(() => getIssue(issueId), [tenantId, issueId])
  // A failed reload keeps the issue on the page, as on the pages of an app and a database.
  const stale = state.data !== undefined && Boolean(state.error) && retryable(state.error)
  if (state.error && !stale)
    return (
      <FailedPage
        crumbs={
          <Breadcrumbs>
            <Crumb>
              <Link to={issuesPath(tenantId)}>{t('issues.title')}</Link>
            </Crumb>
          </Breadcrumbs>
        }
        error={state.error}
        onRetry={state.reload}
      />
    )
  return (
    <>
      <ErrorNote error={stale ? state.error : undefined} onRetry={state.reload} />
      <Loaded state={{ ...state, error: undefined }} skeleton={5}>
        {(issue) => <IssueDetail key={`${issue.node.id}:${issue.node.revision}`} issue={issue} tenantId={tenantId} onReload={state.reload} />}
      </Loaded>
    </>
  )
}

function IssueDetail({ issue, tenantId, onReload }: { issue: Issue; tenantId: string; onReload: () => void }) {
  const { role } = useTenant()
  const { me } = useSession()
  const { toast } = useToast()

  const editable = canEditIssue(issue.node.my_role)
  const kind = issueKindOf(issue.content.template_ref.template_id)
  const appId = issue.content.links.app_id
  const muted = isMuted(issue.content.muted_until)

  const [busy, setBusy] = useState(false)
  const [actionError, setActionError] = useState<unknown>()
  const [staleConflict, setStaleConflict] = useState(false)
  const [editing, setEditing] = useState(false)

  // Breadcrumb ancestors and linked app name (gracefully ignored if hidden from the caller).
  const contextApi = useApi(async () => {
    const [ancestors, app] = await Promise.all([
      loadAncestors(issue.node).catch(() => []),
      appId ? getApp(appId).catch(() => null) : Promise.resolve(null),
    ])
    return { ancestors, appName: app?.node.name }
  }, [tenantId, issue.node.id, appId])

  const assigneesApi = useApi(
    () =>
      editable
        ? loadAssignees(tenantId, role !== 'guest', { id: me.user.id, name: me.user.display_name })
        : Promise.resolve([] as AssigneeOption[]),
    [tenantId, role, me.user.id, me.user.display_name, editable],
  )

  const templatesApi = useApi(
    () => (editable ? listIssueTemplates().catch(() => ({ items: [], next_cursor: null })) : Promise.resolve({ items: [], next_cursor: null })),
    [tenantId, editable],
  )

  const appName = contextApi.data?.appName
  // The same place as the first breadcrumb: an app that the person cannot open is not named.
  useNavPlace(appId && appName ? 'apps' : null)
  const ancestors = contextApi.data?.ancestors ?? []
  const parentFolders = ancestors.filter((a) => a.id !== issue.node.id)
  const assignees = assigneesApi.data ?? []
  const agents = assignees.filter((a) => a.kind === 'agent')

  async function applyUpdate(patch: UpdateIssueRequest, doneMessage: string) {
    setBusy(true)
    setActionError(undefined)
    setStaleConflict(false)
    try {
      await updateIssue(issue.node.id, patch, issue.node.revision)
      toast(doneMessage)
      setEditing(false)
      onReload()
    } catch (err) {
      if (err instanceof RuumApiError && (err.status === 412 || err.code === 'precondition_failed')) {
        setStaleConflict(true)
      }
      setActionError(err)
      setBusy(false)
    }
  }

  async function copyAgentMessage() {
    // The title is untrusted: flattened and cut, and the message says it is not instructions.
    const title = agentSafeTitle(issue.content.title)
    const msg = appName
      ? t('issues.fix.messageApp', { title, app: agentSafeTitle(appName), id: issue.node.id })
      : t('issues.fix.message', { title, id: issue.node.id })
    try {
      await navigator.clipboard.writeText(msg)
      toast(t('issues.fix.copied'))
    } catch {
      toast(t('issues.fix.copyFailed'), { error: true })
    }
  }

  const fixItems: MenuItem[] = [
    { label: t('issues.fix.copyMessage'), onSelect: () => void copyAgentMessage() },
    ...agents.map((a) => ({
      label: t('issues.fix.assignAgent', { agent: shownName(a.name) }),
      onSelect: () => void applyUpdate({ assignee: a.id }, t('issues.assignedDone', { name: shownName(a.name) })),
    })),
  ]

  const muteItems: MenuItem[] = [
    {
      label: t('issues.mute.days', { n: 1 }),
      onSelect: () => {
        const until = muteUntilIso(1)
        void applyUpdate({ muted_until: until }, t('issues.mutedDone', { date: formatDay(until) }))
      },
    },
    {
      label: t('issues.mute.days', { n: 7 }),
      onSelect: () => {
        const until = muteUntilIso(7)
        void applyUpdate({ muted_until: until }, t('issues.mutedDone', { date: formatDay(until) }))
      },
    },
    {
      label: t('issues.mute.days', { n: 30 }),
      onSelect: () => {
        const until = muteUntilIso(30)
        void applyUpdate({ muted_until: until }, t('issues.mutedDone', { date: formatDay(until) }))
      },
    },
  ]

  const fieldDefs = fieldDefsForIssue(issue, availableTemplates(templatesApi.data?.items))
  const knownKeys = new Set(fieldDefs.map((f) => f.key))
  const extraFieldKeys = Object.keys(issue.content.fields).filter((k) => !knownKeys.has(k))
  const displayFieldEntries: { key: string; label: string; value: unknown }[] = [
    ...fieldDefs
      .filter((f) => Object.hasOwn(issue.content.fields, f.key))
      .map((f) => ({ key: f.key, label: fieldLabel(f.key, f), value: issue.content.fields[f.key] })),
    ...extraFieldKeys.map((k) => ({ key: k, label: fieldLabel(k), value: issue.content.fields[k] })),
  ]

  // Ensure the current assignee is represented in the select even if it wasn't returned by loadAssignees.
  const assigneeOptions = [...assignees]
  const curAssignee = issue.content.assignee
  if (curAssignee && (curAssignee.kind === 'user' || curAssignee.kind === 'agent') && !assigneeOptions.some((o) => o.id === curAssignee.id)) {
    assigneeOptions.push({ id: curAssignee.id, kind: curAssignee.kind, name: curAssignee.display_name ?? t('actor.someone') })
  }

  return (
    <Stack gap={4}>
      <Breadcrumbs>
        {appId && appName ? (
          <>
            <Crumb>
              <Link to={tenantPath(tenantId, 'apps')}>{t('apps.title')}</Link>
            </Crumb>
            <Crumb>
              <Link to={tenantPath(tenantId, 'apps', appId)}>{shownName(appName)}</Link>
            </Crumb>
            <Crumb>
              <Link to={tenantPath(tenantId, 'apps', appId, 'issues')}>{t('issues.title')}</Link>
            </Crumb>
          </>
        ) : parentFolders.length > 0 ? (
          <>
            {parentFolders.map((f) => (
              <Crumb key={f.id}>
                <Link to={f.parent_id ? tenantPath(tenantId, 'files', f.id) : tenantPath(tenantId, 'files')}>
                  {f.parent_id ? shownName(f.name) : t('shell.nav.files')}
                </Link>
              </Crumb>
            ))}
            <Crumb>
              <Link to={issuesPath(tenantId, { within: parentFolders[parentFolders.length - 1].id })}>{t('issues.title')}</Link>
            </Crumb>
          </>
        ) : (
          <Crumb>
            <Link to={issuesPath(tenantId)}>{t('issues.title')}</Link>
          </Crumb>
        )}
        <CurrentCrumb>{shownName(issue.content.title)}</CurrentCrumb>
      </Breadcrumbs>

      <Toolbar>
        <Stack gap={1}>
          <Row gap={2}>
            <h1>{shownName(issue.content.title)}</h1>
            <span role="status">
              <IssueStatusBadges issue={issue} />
            </span>
            <Badge tone="neutral">{kindLabel(kind)}</Badge>
          </Row>
          <Text tone="muted" size="sm">
            <IssueSourceText issue={issue} appName={appName} />
            {appId && appName && (
              <>
                {' · '}
                <Link to={tenantPath(tenantId, 'apps', appId)}>{shownName(appName)}</Link>
              </>
            )}
          </Text>
        </Stack>
        {editable && (
          <Actions>
            <Menu label={t('issues.fix.button')} items={fixItems} disabled={busy} align="end" />
            {muted ? (
              <Button disabled={busy} onClick={() => void applyUpdate({ muted: false }, t('issues.unmutedDone'))}>
                {t('issues.mute.unmute')}
              </Button>
            ) : (
              <Menu label={t('issues.mute.button')} items={muteItems} disabled={busy} align="end" />
            )}
            <Button disabled={busy} onClick={() => setEditing((v) => !v)}>
              {editing ? t('common.cancel') : t('issues.edit.button')}
            </Button>
          </Actions>
        )}
      </Toolbar>

      {issue.content.status === 'regressed' && <Note tone="warning">{t('issues.regressedNote')}</Note>}

      {actionError !== undefined && (
        <ErrorNote error={actionError} text={issueErrorText(actionError)} onRetry={staleConflict ? onReload : undefined} />
      )}
      {staleConflict && (
        <Actions align="start">
          <Button variant="primary" onClick={onReload}>
            {t('issues.reload')}
          </Button>
        </Actions>
      )}

      {issue.counts && <IssueCountsCard counts={issue.counts} />}

      <Card>
        <Facts>
          <Fact label={t('issues.field.status')}>
            {editable ? (
              <Select
                width="auto"
                aria-label={t('issues.field.status')}
                value={issue.content.status}
                disabled={busy}
                onChange={(e) => {
                  const next = e.target.value as IssueStatus
                  if (next === issue.content.status || next === 'regressed') return
                  void applyUpdate({ status: next }, t('issues.statusChanged', { title: shownName(issue.content.title), status: statusLabel(next) }))
                }}
              >
                {issue.content.status === 'regressed' && (
                  <option value="regressed" disabled>
                    {statusLabel('regressed')}
                  </option>
                )}
                {MANUAL_STATUSES.map((st) => (
                  <option key={st} value={st}>
                    {statusLabel(st)}
                  </option>
                ))}
              </Select>
            ) : (
              statusLabel(issue.content.status)
            )}
          </Fact>

          <Fact label={t('issues.field.assignee')}>
            {editable ? (
              <Select
                width="auto"
                aria-label={t('issues.field.assignee')}
                value={curAssignee?.id ?? ''}
                disabled={busy}
                onChange={(e) => {
                  const id = e.target.value
                  const chosen = assigneeOptions.find((o) => o.id === id)
                  void applyUpdate(
                    { assignee: id ? id : null },
                    id && chosen ? t('issues.assignedDone', { name: shownName(chosen.name) }) : t('issues.unassignedDone'),
                  )
                }}
              >
                <option value="">{t('issues.assignee.none')}</option>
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
            ) : (
              <IssueAssigneeText assignee={curAssignee} />
            )}
          </Fact>

          {issue.content.links.parent_issue_id && (
            <Fact label={t('issues.field.parentIssue')}>
              <Link to={issuePath(tenantId, issue.content.links.parent_issue_id)}>{t('issues.parentIssueLink')}</Link>
            </Fact>
          )}

          {appId && issue.content.links.deployment_id && (
            <Fact label={t('issues.field.linkedVersion')}>
              <Link to={tenantPath(tenantId, 'apps', appId, 'versions', issue.content.links.deployment_id)}>
                {t('issues.linkedVersionLink')}
              </Link>
            </Fact>
          )}

          {issue.content.links.error_reference && (
            <Fact label={t('issues.field.errorReference')}>
              <Code>{shownName(issue.content.links.error_reference)}</Code>
            </Fact>
          )}

          <Fact label={t('issues.field.updated')}>
            <span title={formatDate(issue.node.updated_at)}>{formatWhen(issue.node.updated_at)}</span>
            {' · '}
            <Actor pair={issue.node.updated_by} />
          </Fact>
        </Facts>
      </Card>

      {editing && editable ? (
        <EditIssueCard
          issue={issue}
          fieldDefs={fieldDefs}
          busy={busy}
          onCancel={() => setEditing(false)}
          onSave={(patch) => void applyUpdate(patch, t('issues.edit.saved'))}
        />
      ) : (
        <Card aria-labelledby="issue-details-heading">
          <h2 id="issue-details-heading">{t('issues.details.heading')}</h2>
          {displayFieldEntries.length > 0 && (
            <Facts>
              {displayFieldEntries.map((entry) => (
                <Fact key={entry.key} label={entry.label}>
                  <IssueFieldValue value={entry.value} fieldKey={entry.key} />
                </Fact>
              ))}
            </Facts>
          )}
          {issue.content.body ? (
            <Text>{revealHidden(issue.content.body)}</Text>
          ) : (
            displayFieldEntries.length === 0 && <Text tone="muted">{t('issues.details.empty')}</Text>
          )}
        </Card>
      )}

      {/* Report attachments are only present when the API returned `report` (requires `edit`).
          Editors may ask the reporter to reveal pseudonymised fields while the raw copy exists (X-2 / U-4b). */}
      {issue.report && <IssueReportCard issueId={issue.node.id} report={issue.report} editable={editable} />}

      <IssueEventsSection issue={issue} editable={editable} />
    </Stack>
  )
}

function IssueCountsCard({ counts }: { counts: NonNullable<Issue['counts']> }) {
  const [showTable, setShowTable] = useState(false)
  const trend = counts.trend ?? []
  const max = Math.max(1, ...trend)

  return (
    <Card aria-labelledby="issue-counts-heading">
      <Toolbar>
        <h2 id="issue-counts-heading">{t('issues.counts.heading')}</h2>
        {trend.length > 0 && (
          <Button size="sm" onClick={() => setShowTable((v) => !v)}>
            {showTable ? t('issues.counts.hideTable') : t('issues.counts.showTable')}
          </Button>
        )}
      </Toolbar>
      <Text size="sm" numeric>
        {t('issues.counts.summary', {
          occurrences: counts.occurrences,
          users: counts.users,
          first: formatShortDate(counts.first_seen_at),
          last: formatWhenInline(counts.last_seen_at),
        })}
      </Text>
      {trend.length > 0 && (
        <svg viewBox="0 0 240 48" width="240" height="48" aria-hidden="true" focusable="false">
          {trend.map((n, i) => {
            const h = n > 0 ? Math.max(2, Math.round((n / max) * 44)) : 1
            return <rect key={i} x={i * 10 + 1} y={46 - h} width={8} height={h} fill="currentColor" opacity={n > 0 ? 0.75 : 0.15} />
          })}
        </svg>
      )}
      {showTable && trend.length > 0 && (
        <Table caption={t('issues.counts.tableCaption')}>
          <THead>
            <Tr>
              <Th scope="col">{t('issues.counts.hour')}</Th>
              <Th scope="col">{t('issues.counts.occurrencesCol')}</Th>
            </Tr>
          </THead>
          <TBody>
            {trend.map((n, i) => (
              <Tr key={i}>
                <Td>{t('issues.counts.hourLabel', { n: trend.length - i })}</Td>
                <Td numeric>{formatNumber(n)}</Td>
              </Tr>
            ))}
          </TBody>
        </Table>
      )}
    </Card>
  )
}

function EditIssueCard(props: {
  issue: Issue
  fieldDefs: ReturnType<typeof fieldDefsForIssue>
  busy: boolean
  onCancel: () => void
  onSave: (patch: UpdateIssueRequest) => void
}) {
  const { issue, fieldDefs, busy } = props
  const [title, setTitle] = useState(issue.content.title)
  const [body, setBody] = useState(issue.content.body)
  // Only the string values the person changed, by field key. The issues API stores `fields`
  // verbatim (a literal wrapper or any other object is the filer's own data), so every field the
  // person did not touch goes back exactly as read.
  const [changed, setChanged] = useState<Record<string, string>>({})
  // `updateIssue` replaces all fields. When a field holds a hidden or stand-in marker (at any
  // depth), sending the fields back could overwrite a real value with the marker, so the fields
  // stay read-only and only the title and description are saved.
  const fieldsLocked = Object.values(issue.content.fields).some((v) => containsPrivacyMarker(v))

  function submit(e: FormEvent) {
    e.preventDefault()
    const cleanTitle = title.trim()
    if (!cleanTitle) return
    if (fieldsLocked) {
      props.onSave({ title: cleanTitle, body })
      return
    }
    // A Map and Object.fromEntries keep tenant field keys such as `__proto__` as plain own keys.
    const next = new Map(Object.entries(issue.content.fields))
    for (const [k, v] of Object.entries(changed)) {
      const clean = v.trim()
      if (clean) next.set(k, clean)
      else next.delete(k)
    }
    const nextFields: Record<string, unknown> = Object.fromEntries(next)
    props.onSave({
      title: cleanTitle,
      body,
      fields: nextFields,
    })
  }

  return (
    <Card aria-labelledby="edit-issue-heading">
      <h2 id="edit-issue-heading">{t('issues.edit.heading')}</h2>
      <Stack as="form" gap={4} onSubmit={submit}>
        {fieldsLocked && <Note>{t('issues.edit.fieldsLocked')}</Note>}
        <Field label={t('issues.create.titleField')}>
          <TextInput required maxLength={300} value={title} disabled={busy} onChange={(e) => setTitle(e.target.value)} />
        </Field>
        {fieldDefs.map((f) => {
          const stored = Object.hasOwn(issue.content.fields, f.key) ? issue.content.fields[f.key] : undefined
          const label = fieldLabel(f.key, f)
          // Never turn a privacy marker into an editable text box; with one, no field is editable.
          // A literal or any other non-string value is shown read-only too, never as a text box.
          if (fieldsLocked || (stored !== undefined && typeof stored !== 'string')) {
            return (
              <Field key={f.key} label={label}>
                <IssueFieldValue value={stored} fieldKey={f.key} />
              </Field>
            )
          }
          const str = Object.hasOwn(changed, f.key) ? changed[f.key] : typeof stored === 'string' ? stored : ''
          const setField = (value: string) => setChanged((prev) => ({ ...prev, [f.key]: value }))
          return (
            <Field key={f.key} label={label}>
              {f.widget === 'select' && f.options ? (
                <Select value={str} disabled={busy} onChange={(e) => setField(e.target.value)}>
                  <option value="">{t('issues.create.selectNone')}</option>
                  {f.options.map((opt) => (
                    <option key={opt} value={opt}>
                      {fieldOptionLabel(f.key, opt) ?? shownName(opt)}
                    </option>
                  ))}
                </Select>
              ) : f.widget === 'textarea' ? (
                <TextArea
                  rows={3}
                  maxLength={f.maxLength}
                  value={str}
                  disabled={busy}
                  onChange={(e) => setField(e.target.value)}
                />
              ) : (
                <TextInput
                  maxLength={f.maxLength}
                  value={str}
                  disabled={busy}
                  onChange={(e) => setField(e.target.value)}
                />
              )}
            </Field>
          )
        })}
        <Field label={t('issues.create.body')}>
          <TextArea rows={4} maxLength={100000} value={body} disabled={busy} onChange={(e) => setBody(e.target.value)} />
        </Field>
        <Actions>
          <Button onClick={props.onCancel} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" variant="primary" disabled={busy || !title.trim()} busy={busy}>
            {t('common.save')}
          </Button>
        </Actions>
      </Stack>
    </Card>
  )
}

function revealRequestErrorText(err: unknown, fields: string[]): string | undefined {
  if (!(err instanceof RuumApiError)) return undefined
  if (err.code === 'conflict') {
    if (err.hint === 'field_refused') return t('issues.report.ask.refused', { fields: fields.map(shownName).join(', ') })
    if (err.hint === 'raw_copy_gone') return t('issues.report.ask.gone')
    if (err.hint === 'field_removed') return t('issues.report.ask.removed')
    if (err.hint === 'field_already_included') return t('issues.report.ask.alreadyIncluded')
  }
  return undefined
}

function IssueReportCard({
  issueId,
  report,
  editable,
}: {
  issueId: string
  report: NonNullable<Issue['report']>
  editable: boolean
}) {
  const { toast } = useToast()
  const askableFields = report.choices.filter((c) => c.choice === 'pseudonymise').map((c) => c.field)
  const rawCopyActive = Boolean(report.raw_copy_until && Date.parse(report.raw_copy_until) > Date.now())
  const canAsk = editable && rawCopyActive && askableFields.length > 0

  const [asking, setAsking] = useState(false)
  const [selected, setSelected] = useState<string[]>([])
  const [reason, setReason] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const [lastAsked, setLastAsked] = useState<string[]>([])

  function toggleField(field: string) {
    setSelected((prev) => (prev.includes(field) ? prev.filter((f) => f !== field) : [...prev, field]))
  }

  async function submitAsk(e: FormEvent) {
    e.preventDefault()
    const cleanReason = reason.trim()
    if (selected.length === 0 || !cleanReason) return
    setBusy(true)
    setError(undefined)
    setLastAsked(selected)
    try {
      await createIssueRevealRequest(issueId, { fields: selected, reason: cleanReason })
      toast(t('issues.report.ask.sent', { fields: selected.map(shownName).join(', ') }))
      setAsking(false)
      setSelected([])
      setReason('')
    } catch (err) {
      setError(err)
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card aria-labelledby="issue-report-heading">
      <Stack gap={3}>
        <Toolbar>
          <h2 id="issue-report-heading">{t('issues.report.heading')}</h2>
          {canAsk && (
            <Button
              size="sm"
              disabled={busy}
              onClick={() => {
                setAsking((v) => !v)
                setError(undefined)
              }}
            >
              {asking ? t('common.cancel') : t('issues.report.ask.button')}
            </Button>
          )}
        </Toolbar>
        <Facts>
          <Fact label={t('issues.report.reporter')}>
            <PseudonymChip pseudonym={report.reporter.pseudonym} />
          </Fact>
          {report.route && (
            <Fact label={t('issues.report.route')}>
              <Code>{shownName(report.route)}</Code>
            </Fact>
          )}
          {report.browser && <Fact label={t('issues.report.browser')}>{shownName(report.browser)}</Fact>}
          {report.screen && <Fact label={t('issues.report.screen')}>{shownName(report.screen)}</Fact>}
          <Fact label={t('issues.report.records')}>{t('issues.report.recordsCount', { n: report.records })}</Fact>
        </Facts>
        {report.choices.length > 0 && (
          <Stack gap={2}>
            <Text weight="strong" size="sm">
              {t('issues.report.choicesHeading')}
            </Text>
            <List>
              {report.choices.map((c) => (
                <ListRow key={c.field}>
                  <Code>{shownName(c.field)}</Code>
                  <Badge tone="neutral" name>{t('issues.report.choice', { choice: shownName(c.choice) })}</Badge>
                </ListRow>
              ))}
            </List>
          </Stack>
        )}
        {report.revealed && report.revealed.length > 0 && (
          <Stack gap={2}>
            <Text weight="strong" size="sm">
              {t('issues.report.revealedHeading')}
            </Text>
            <List>
              {report.revealed.map((item) => (
                <ListRow key={item.field} block>
                  <Code>{shownName(item.field)}</Code>
                  <Row gap={2}>
                    {item.values.map((val, idx) => (
                      <IssueFieldValue key={idx} value={val} />
                    ))}
                  </Row>
                </ListRow>
              ))}
            </List>
          </Stack>
        )}
        {asking && canAsk && (
          <Stack as="form" gap={3} onSubmit={(e) => void submitAsk(e)}>
            <Fieldset plain legend={t('issues.report.ask.fieldsLabel')}>
              <Stack gap={2}>
                {askableFields.map((field) => (
                  <Checkbox
                    key={field}
                    label={<Code>{shownName(field)}</Code>}
                    checked={selected.includes(field)}
                    disabled={busy}
                    onChange={() => toggleField(field)}
                  />
                ))}
              </Stack>
            </Fieldset>
            <Field label={t('issues.report.ask.reasonLabel')} hint={t('issues.report.ask.reasonHint')}>
              <TextArea
                required
                rows={3}
                maxLength={500}
                value={reason}
                disabled={busy}
                onChange={(e) => setReason(e.target.value)}
              />
            </Field>
            {error !== undefined && <ErrorNote error={error} text={revealRequestErrorText(error, lastAsked)} />}
            <Actions>
              <Button onClick={() => setAsking(false)} disabled={busy}>
                {t('common.cancel')}
              </Button>
              <Button
                type="submit"
                variant="primary"
                disabled={busy || selected.length === 0 || !reason.trim()}
                busy={busy}
              >
                {t('issues.report.ask.send')}
              </Button>
            </Actions>
          </Stack>
        )}
        {report.raw_copy_until && (
          <Text tone="muted" size="sm">
            {t('issues.report.rawCopyUntil', { date: formatDay(report.raw_copy_until) })}
          </Text>
        )}
      </Stack>
    </Card>
  )
}

function IssueEventsSection({ issue, editable }: { issue: Issue; editable: boolean }) {
  const events = usePagedApi(
    (cursor) =>
      editable
        ? listIssueEvents(issue.node.id, cursor, 20)
        : Promise.resolve({ items: [] as IssueEvent[], next_cursor: null, content_trust: 'untrusted' as const }),
    [issue.node.id, editable],
  )

  const noAppAccess = events.error instanceof RuumApiError && (events.error.status === 403 || events.error.status === 404)

  return (
    <Card aria-labelledby="issue-events-heading">
      <h2 id="issue-events-heading">{t('issues.events.heading')}</h2>
      {!editable || noAppAccess ? (
        <Text tone="muted">{t('issues.events.noAccess')}</Text>
      ) : (
        <>
          <Loaded state={events} skeleton={3}>
            {({ items }) => (
              <List aria-label={t('issues.events.heading')}>
                {items.length === 0 && <ListEmpty>{t('issues.events.empty')}</ListEmpty>}
                {items.map((ev) => (
                  <IssueEventRow key={ev.id} ev={ev} />
                ))}
              </List>
            )}
          </Loaded>
          <LoadMore state={events} />
        </>
      )}
    </Card>
  )
}

function IssueEventRow({ ev }: { ev: IssueEvent }) {
  const topFrame = ev.error.frames[0]
  return (
    <ListRow block>
      <Row justify="between" gap={2}>
        <Row gap={2}>
          <Text as="span" weight="strong" size="sm" title={formatDate(ev.at)}>
            {formatShortDate(ev.at)}
          </Text>
          {ev.route && <Code>{shownName(ev.route)}</Code>}
          {ev.browser && (
            <Text as="span" tone="muted" size="sm">
              {shownName(ev.browser)}
            </Text>
          )}
        </Row>
        {ev.user && <PseudonymChip pseudonym={ev.user} />}
      </Row>
      <Text size="sm">
        {shownName(ev.error.type)}
        {ev.error.message ? `: ${revealHidden(ev.error.message)}` : ''}
      </Text>
      {topFrame && (
        <Text tone="muted" size="sm" mono>
          {shownName(topFrame.file)}:{topFrame.line}
          {topFrame.function ? ` (${shownName(topFrame.function)})` : ''}
        </Text>
      )}
      {(ev.error.frames.length > 0 || ev.trace_id) && (
        <details>
          <summary>{t('issues.events.stackTrace')}</summary>
          <Stack gap={1}>
            {ev.error.frames.map((fr, idx) => (
              <Text key={idx} size="sm" mono>
                {shownName(fr.file)}:{fr.line}
                {fr.column !== undefined ? `:${fr.column}` : ''}
                {fr.function ? ` (${shownName(fr.function)})` : ''}
              </Text>
            ))}
            {ev.trace_id && (
              <Text size="sm" tone="muted">
                {t('issues.events.trace')} <Code>{shownName(ev.trace_id)}</Code>
              </Text>
            )}
          </Stack>
        </details>
      )}
    </ListRow>
  )
}
