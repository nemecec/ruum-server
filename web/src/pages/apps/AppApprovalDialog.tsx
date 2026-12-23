// Agent publish approvals inbox and review dialog (cards W-3b, P-126, U-4c;
// docs/ux/apps/screens.md A3, A6). Supports opening directly via the server's `review_url`
// (`/t/:tenantId/apps/:appId/approvals/:approvalId`), inspecting bindings/roles/migrations/
// missing secrets and `force` rollbacks across migrations (T-207), confirming planned column
// and telemetry field privacy classes, and approving or denying once.

import { useRef, useState } from 'react'
import { RuumApiError } from '../../api/client'
import { useApi } from '../../api/useApi'
import { Actor } from '../../app/names'
import { useSession } from '../../app/useSession'
import { useTenant } from '../../app/tenant'
import { formatDate, formatTime, formatWhen } from '../../components/format'
import { t, tr } from '../../i18n'
import {
  Actions,
  Badge,
  Button,
  ButtonAnchor,
  Card,
  Code,
  Dialog,
  ErrorNote,
  Field,
  Grow,
  List,
  ListRow,
  Loaded,
  Note,
  Row,
  Stack,
  Text,
  TextArea,
  useToast,
  type BadgeTone,
} from '../../ui'
import { timeLeft, useNow } from '../../components/countdown'
import type { DataClass } from '../databases/api'
import { ClassChoice, ColumnChoice } from '../databases/ClassChoice'
import { shownName } from '../databases/helpers'
import {
  decideAppApproval,
  getAppApproval,
  getDeployment,
  listTelemetryFields,
  type App,
  type AppApproval,
  type DecideAppApprovalRequest,
  type TelemetryField,
} from './api'
import { AppErrorNote } from './AppError'
import { approvalPowerChanges, egressAndJobChanges } from './changes'
import { changeText } from './ChangeSummary'
import { SourceFolder } from './DeploymentPage'

const statusTone: Record<AppApproval['status'], BadgeTone> = {
  pending: 'warning',
  approved: 'success',
  denied: 'danger',
  expired: 'neutral',
  used: 'neutral',
}

/** "Waiting for you" inbox card on the App Overview tab (when pending agent publishes exist). */
export function AppApprovalsInbox({
  app,
  approvals,
  onReview,
}: {
  app: App
  approvals: AppApproval[]
  onReview: (approvalId: string) => void
}) {
  const now = useNow()
  if (approvals.length === 0) return null
  return (
    <Card aria-labelledby="app-waiting-title">
      <Stack gap={3}>
        <h2 id="app-waiting-title">{t('apps.approvals.waiting')}</h2>
        <List aria-label={t('apps.approvals.waiting')}>
          {approvals.map((a) => (
            <ListRow key={a.id}>
              <Grow>
                <Text as="span" weight="strong">
                  <Actor pair={a.requested_by} />
                </Text>{' '}
                <Text as="span">{a.changes.force ? t('apps.approvals.asksRollback', { app: app.node.name }) : t('apps.approvals.asksPublish', { app: app.node.name })}</Text>
                <Text as="span" tone="muted" size="sm" block>
                  <span title={formatDate(a.created_at)}>{t('apps.approvals.askedWhen', { when: formatWhen(a.created_at) })}</span>
                  {' · '}
                  {t('apps.approvals.endsIn', { left: timeLeft(a.expires_at, now) })}
                </Text>
              </Grow>
              <Button size="sm" variant="primary" onClick={() => onReview(a.id)}>
                {t('apps.approvals.review')}
              </Button>
            </ListRow>
          ))}
        </List>
      </Stack>
    </Card>
  )
}

/**
 * Review dialog for one agent publish request, opened from the inbox or directly from the
 * `review_url` (`/t/:tenantId/apps/:appId/approvals/:approvalId`). Never decides on open or close.
 */
export function AppApprovalDialog({
  app,
  approvalId,
  onClose,
  onDecided,
}: {
  app: App
  approvalId: string
  onClose: () => void
  onDecided: () => void
}) {
  const approval = useApi(() => getAppApproval(app.node.id, approvalId), [app.node.id, approvalId])
  const [decided, setDecided] = useState<AppApproval | null>(null)
  const [busy, setBusy] = useState(false)
  const a = decided ?? approval.data
  const missing = approval.error instanceof RuumApiError && (approval.error.status === 404 || approval.error.status === 403)
  const agentLabel = a?.requested_by.actor.display_name ?? t('actor.anAgent')
  const title = a ? t('apps.approvals.dialogTitle', { agent: agentLabel }) : t('apps.approvals.loadingTitle')

  return (
    <Dialog title={title} open size="md" onClose={() => !busy && onClose()}>
      {missing ? (
        <Stack gap={4}>
          <Note>{t('apps.approvals.notFound')}</Note>
          <Actions>
            <Button onClick={onClose}>{t('ui.close')}</Button>
          </Actions>
        </Stack>
      ) : (
        <Loaded state={approval} skeleton={4}>
          {() =>
            a && (
              <ApprovalBody
                key={a.id}
                app={app}
                a={a}
                busy={busy}
                setBusy={setBusy}
                onDecided={(res) => {
                  setDecided(res)
                  onDecided()
                }}
                onReload={() => {
                  setDecided(null)
                  approval.reload()
                }}
                onClose={onClose}
              />
            )
          }
        </Loaded>
      )}
    </Dialog>
  )
}

type PlannedCol = AppApproval['changes']['planned_columns'][number]
const colKey = (c: PlannedCol) => JSON.stringify([c.database_id, c.schema, c.table, c.column])
const tfKey = (f: TelemetryField) => JSON.stringify([f.kind, f.field])

function ApprovalBody({
  app,
  a,
  busy,
  setBusy,
  onDecided,
  onReload,
  onClose,
}: {
  app: App
  a: AppApproval
  busy: boolean
  setBusy: (b: boolean) => void
  onDecided: (res: AppApproval) => void
  onReload: () => void
  onClose: () => void
}) {
  const { me } = useSession()
  const { tenant } = useTenant()
  const { toast } = useToast()
  const now = useNow()
  const [comment, setComment] = useState('')
  const [colClasses, setColClasses] = useState<Record<string, DataClass>>({})
  const [tfClasses, setTfClasses] = useState<Record<string, DataClass>>({})
  const [error, setError] = useState<unknown>()
  const [clicked, setClicked] = useState<'approve' | 'deny' | null>(null)
  const sending = useRef(false)

  const pending = a.status === 'pending'
  const isOwner = a.requested_by.on_behalf_of === me.user.id
  const canManage = Boolean(app.my_permissions?.configure)
  const canPublish = Boolean(app.my_permissions?.publish)
  const canDecide = (isOwner || canManage) && canPublish
  const agentName = a.requested_by.actor.display_name ?? t('actor.anAgent')
  const ownerName = a.requested_by.on_behalf_of_display_name ?? t('actor.someone')

  // Load unconfirmed telemetry fields only when the approval names any and the person may confirm them.
  const needsTf = pending && canDecide && canManage && a.changes.unconfirmed_telemetry_fields > 0
  const unconfirmedTf = useApi(
    () => (needsTf ? listTelemetryFields(app.node.id, { unconfirmed: true, limit: 100 }) : Promise.resolve({ items: [] as TelemetryField[], next_cursor: null })),
    [app.node.id, needsTf],
  )
  const tfItems = unconfirmedTf.data?.items ?? []

  // `null`: the request does not say, so the dialog says that instead of "nothing changes".
  const powers = approvalPowerChanges(a.changes)
  const previewUrl = app.previews.find((p) => p.id === a.deployment_id)?.url
  // The request does not name the internet addresses and the scheduled jobs, so they come from the
  // app.yaml of its deployment (it never changes). A decided request has no live version to compare
  // with any more.
  const known = [...app.previews, app.live_deployment].find((d) => d?.id === a.deployment_id)
  const readDeployment = pending && !known
  const deployment = useApi(
    () => (readDeployment ? getDeployment(app.node.id, a.deployment_id) : Promise.resolve(null)),
    [app.node.id, a.deployment_id, readDeployment],
  )
  const asked = known ?? deployment.data
  const reach = !pending ? [] : asked ? egressAndJobChanges(asked, app.live_deployment) : null
  const hasChanges =
    powers === null ||
    reach === null ||
    reach.length > 0 ||
    powers.length > 0 ||
    Boolean(a.changes.source) ||
    a.changes.bindings_added.length > 0 ||
    a.changes.bindings_removed.length > 0 ||
    a.changes.roles_added.length > 0 ||
    a.changes.roles_removed.length > 0 ||
    a.changes.migrations.length > 0

  async function decide(decision: 'approve' | 'deny') {
    if (sending.current) return
    sending.current = true
    setBusy(true)
    setClicked(decision)
    setError(undefined)
    try {
      const body: DecideAppApprovalRequest = { decision }
      const trimmed = comment.trim()
      if (trimmed) body.comment = trimmed
      if (decision === 'approve') {
        if (a.changes.planned_columns.length > 0) {
          body.classes = a.changes.planned_columns.map((c) => ({
            database_id: c.database_id,
            schema: c.schema,
            table: c.table,
            column: c.column,
            class: colClasses[colKey(c)] ?? c.suggested_class ?? 'personal',
          }))
        }
        if (tfItems.length > 0) {
          body.telemetry_fields = tfItems.map((f) => ({
            field: f.field,
            kind: f.kind,
            class: tfClasses[tfKey(f)] ?? f.suggested_class ?? f.class ?? 'personal',
          }))
        }
      }
      const res = await decideAppApproval(app.node.id, a.id, body)
      onDecided(res)
      toast(decision === 'approve' ? t('apps.approvals.approvedToast', { agent: agentName }) : t('apps.approvals.deniedToast', { agent: agentName }))
    } catch (err) {
      if (err instanceof RuumApiError && err.status === 409 && err.hint !== 'approval_stale') {
        onReload()
      }
      setError(err)
    } finally {
      sending.current = false
      setBusy(false)
      setClicked(null)
    }
  }

  return (
    <Stack gap={4}>
      <Row gap={2}>
        <Badge tone={statusTone[a.status]}>{t('apps.approvals.status', { status: a.status })}</Badge>
        <Text as="span" tone="muted" size="sm">
          <Actor pair={a.requested_by} />
          {' · '}
          <span title={formatDate(a.created_at)}>{t('apps.approvals.askedWhen', { when: formatWhen(a.created_at) })}</span>
          {pending && (
            <>
              {' · '}
              {t('apps.approvals.endsIn', { left: timeLeft(a.expires_at, now) })}
            </>
          )}
        </Text>
      </Row>

      {!pending && (
        <Note tone={a.status === 'approved' || a.status === 'used' ? 'success' : 'info'}>
          {a.decided_at
            ? t('apps.approvals.decidedAt', { status: a.status, time: formatTime(a.decided_at) })
            : t('apps.approvals.notPending', { status: a.status })}
        </Note>
      )}

      {a.changes.force && (
        <Note tone="warning">
          <Stack gap={2}>
            <Text weight="strong">{t('apps.approvals.forceTitle')}</Text>
            <Text size="sm">{t('apps.approvals.forceBody')}</Text>
            {a.changes.force_across && a.changes.force_across.length > 0 && (
              <List aria-label={t('apps.approvals.forceList')}>
                {a.changes.force_across.map((m, idx) => (
                  <ListRow key={`${m.deployment_id}-${m.database_id}-${m.name}-${idx}`}>
                    <Code>{m.name}</Code>
                  </ListRow>
                ))}
              </List>
            )}
          </Stack>
        </Note>
      )}

      {a.changes.secrets_missing.length > 0 && (
        <Note tone="danger">
          {t('apps.approvals.secretsMissing', { names: a.changes.secrets_missing.join(', ') })}
        </Note>
      )}

      <Stack gap={2}>
        <h3>{t('apps.changes.title')}</h3>
        {powers === null && <Note tone="warning">{t('apps.approvals.changesUnknown')}</Note>}
        {a.changes.source && (
          <Note tone="warning">
            {tr('apps.publish.otherFolder', {
              folder: <SourceFolder tenantId={tenant.id} folderId={a.changes.source.to} />,
              live: <SourceFolder tenantId={tenant.id} folderId={a.changes.source.from} />,
            })}
          </Note>
        )}
        {!hasChanges ? (
          <Text>{t('apps.changes.nothing')}</Text>
        ) : (
          <List aria-label={t('apps.changes.title')}>
            {a.changes.bindings_added.map((b) => (
              <ListRow key={`add-${b.name}`}>
                <Text as="span">
                  {b.kind === 'api'
                    ? t('apps.changes.api.new', { api: b.api ?? '', target: b.target_name ?? b.name, scopes: b.scopes.join(', ') })
                    : t('apps.changes.access.new', {
                        target: b.target_name ?? b.name,
                        access: t(b.role === 'edit' ? 'apps.changes.access.edit' : 'apps.changes.access.read'),
                      })}
                </Text>
              </ListRow>
            ))}
            {a.changes.bindings_removed.map((name) => (
              <ListRow key={`rem-${name}`}>
                <Text as="span" tone="warning">
                  {t('apps.changes.access.removed', { target: name })}
                </Text>
              </ListRow>
            ))}
            {a.changes.roles_added.map((role) => (
              <ListRow key={`radd-${role}`}>
                <Text as="span">{t('apps.changes.role.new', { role })}</Text>
              </ListRow>
            ))}
            {[...(powers ?? []), ...(reach ?? [])].map((c, i) => (
              <ListRow key={`power-${i}`}>
                <Text as="span" tone={c.warn ? 'warning' : 'default'}>
                  {changeText(c)}
                </Text>
              </ListRow>
            ))}
            {a.changes.roles_removed.map((role) => (
              <ListRow key={`rrem-${role}`}>
                <Text as="span" tone="warning">
                  {t('apps.changes.role.removed', { role })}
                </Text>
              </ListRow>
            ))}
            {a.changes.migrations.map((m, idx) => (
              <ListRow key={`mig-${m.binding}-${m.name}-${idx}`}>
                <Text as="span" tone="warning">
                  {t('apps.changes.tables', { binding: m.binding, names: m.name })}
                </Text>
              </ListRow>
            ))}
          </List>
        )}
      </Stack>

      {pending && canDecide && a.changes.planned_columns.length > 0 && (
        <Stack gap={2}>
          <h3>{t('apps.approvals.columnsTitle')}</h3>
          <Text tone="muted" size="sm">
            {t('apps.approvals.classesHelp')}
          </Text>
          {a.changes.planned_columns.map((c) => {
            const key = colKey(c)
            return (
              <ColumnChoice
                key={key}
                c={c}
                scope={c.database_id}
                agent={shownName(agentName)}
                value={colClasses[key] ?? c.suggested_class ?? 'personal'}
                disabled={busy}
                onChange={(cls) => setColClasses((prev) => ({ ...prev, [key]: cls }))}
              />
            )
          })}
        </Stack>
      )}

      {pending && canDecide && tfItems.length > 0 && (
        <Stack gap={2}>
          <h3>{t('apps.approvals.telemetryTitle')}</h3>
          {tfItems.map((f) => {
            const key = tfKey(f)
            const field = shownName(f.field)
            return (
              <ClassChoice
                key={key}
                legend={field}
                name={`tf-${key}`}
                subject={field}
                agent={shownName(agentName)}
                suggested={f.suggested_class}
                reason={f.suggestion_reason}
                value={tfClasses[key] ?? f.suggested_class ?? f.class ?? 'personal'}
                disabled={busy}
                onChange={(cls) => setTfClasses((prev) => ({ ...prev, [key]: cls }))}
              />
            )
          })}
        </Stack>
      )}

      {pending && !canDecide && (
        <Note>{t('apps.approvals.cannotDecide', { person: ownerName, app: app.node.name })}</Note>
      )}

      {pending && canDecide && (
        <Field label={t('apps.approvals.commentLabel', { agent: agentName })}>
          <TextArea
            maxLength={500}
            rows={2}
            value={comment}
            disabled={busy}
            onChange={(e) => setComment(e.target.value)}
          />
        </Field>
      )}

      <AppErrorNote error={error} space={tenant.name} />
      {Boolean(unconfirmedTf.error) && <ErrorNote error={unconfirmedTf.error} />}
      {readDeployment && Boolean(deployment.error) && <ErrorNote error={deployment.error} onRetry={deployment.reload} />}

      <Actions>
        {previewUrl && (
          <ButtonAnchor href={previewUrl} target="_blank" rel="noopener noreferrer">
            {t('apps.preview.open')}
          </ButtonAnchor>
        )}
        {pending && canDecide ? (
          <>
            <Button onClick={onClose} disabled={busy}>
              {t('common.cancel')}
            </Button>
            <Button
              disabled={busy}
              busy={busy && clicked === 'deny'}
              onClick={() => void decide('deny')}
            >
              {t('apps.approvals.deny')}
            </Button>
            <Button
              variant="primary"
              disabled={busy || reach === null}
              busy={busy && clicked === 'approve'}
              onClick={() => void decide('approve')}
            >
              {t('apps.approvals.approve')}
            </Button>
          </>
        ) : (
          <Button onClick={onClose}>{t('ui.close')}</Button>
        )}
      </Actions>
    </Stack>
  )
}
