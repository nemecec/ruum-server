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
import { formatDate, formatTime, formatWhenInline } from '../../components/format'
import { t } from '../../i18n'
import {
  Actions,
  Badge,
  Button,
  ButtonAnchor,
  Card,
  Dialog,
  ErrorNote,
  Field,
  Grow,
  hasHidden,
  List,
  ListRow,
  Loaded,
  Note,
  Row,
  shownName,
  Stack,
  Text,
  TextArea,
  UntrustedNote,
  useToast,
  type BadgeTone,
} from '../../ui'
import { timeLeft, useNow } from '../../components/countdown'
import type { DataClass } from '../databases/api'
import { ColumnChoice } from '../databases/ClassChoice'
import { startClass } from '../databases/classes'
import {
  decideAppApproval,
  getAppApproval,
  listTelemetryFields,
  type App,
  type AppApproval,
  type DecideAppApprovalRequest,
  type TelemetryField,
} from './api'
import { AppErrorNote } from './AppError'
import { REVIEW_RULES, serverChangeTexts } from './changes'
import { ChangeSummary } from './ChangeSummary'
import { firstChoice, TelemetryFieldChoice, type FieldChoice } from './TelemetryFieldChoice'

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
                <Text as="span">
                  {a.changes.force
                    ? t('apps.approvals.asksRollback', { app: shownName(app.node.name) })
                    : t('apps.approvals.asksPublish', { app: shownName(app.node.name) })}
                </Text>
                <Text as="span" tone="muted" size="sm" block>
                  <span title={formatDate(a.created_at)}>{t('apps.approvals.askedWhen', { when: formatWhenInline(a.created_at) })}</span>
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
  const rawAgentLabel = a?.requested_by.actor.display_name
  const agentLabel = rawAgentLabel ? shownName(rawAgentLabel) : t('actor.anAgent')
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
  const [tfClasses, setTfClasses] = useState<Record<string, FieldChoice>>({})
  const [error, setError] = useState<unknown>()
  const [clicked, setClicked] = useState<'approve' | 'deny' | null>(null)
  const sending = useRef(false)

  const pending = a.status === 'pending'
  const isOwner = a.requested_by.on_behalf_of === me.user.id
  const canManage = Boolean(app.my_permissions?.configure)
  const canPublish = Boolean(app.my_permissions?.publish)
  const canDecide = (isOwner || canManage) && canPublish
  const rawAgentName = a.requested_by.actor.display_name
  const agentName = rawAgentName ? shownName(rawAgentName) : t('actor.anAgent')
  const rawOwnerName = a.requested_by.on_behalf_of_display_name
  const ownerName = rawOwnerName ? shownName(rawOwnerName) : t('actor.someone')
  const appName = shownName(app.node.name)

  // The unconfirmed telemetry fields of now, for a person who may confirm them. The count in the
  // request is from when the agent asked: fields come in and get confirmed since, so it decides nothing.
  const needsTf = pending && canDecide && canManage
  const unconfirmedTf = useApi(
    () => (needsTf ? listTelemetryFields(app.node.id, { unconfirmed: true, limit: 100 }) : Promise.resolve({ items: [] as TelemetryField[], next_cursor: null })),
    [app.node.id, needsTf],
  )
  const tfItems = unconfirmedTf.data?.items ?? []
  const hasMoreTf = Boolean(unconfirmedTf.data?.next_cursor)
  const tfChoice = (f: TelemetryField): FieldChoice => {
    const chosen = tfClasses[tfKey(f)]
    return chosen === undefined ? firstChoice(f) : chosen
  }

  // Hidden characters in any untrusted name shown in this dialog (WEB-7, S-106).
  const hidden = [
    rawAgentName,
    rawOwnerName,
    app.node.name,
    ...serverChangeTexts(a.changes),
    ...tfItems.flatMap((f) => [f.field, f.suggestion_reason]),
  ].some((x) => hasHidden(x, true))

  const previewUrl = app.previews.find((p) => p.id === a.deployment_id)?.url
  const pa = a.changes.public_access
  const agentAskedPublic = Boolean(pa?.first_publish && !pa?.app_is_public && pa?.manifest_asks_public && pa?.blocked_reason === 'by_agent')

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
        body.review_rules = REVIEW_RULES
        if (a.changes.planned_columns.length > 0) {
          body.classes = a.changes.planned_columns.map((c) => ({
            database_id: c.database_id,
            schema: c.schema,
            table: c.table,
            column: c.column,
            class: colClasses[colKey(c)] ?? startClass(c),
          }))
        }
        const fields = tfItems.flatMap((f) => {
          const cls = tfChoice(f)
          return cls === null ? [] : [{ field: f.field, kind: f.kind, class: cls }]
        })
        if (fields.length > 0) body.telemetry_fields = fields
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
        <Badge tone={statusTone[a.status]}>{t('apps.approvals.status', { status: shownName(a.status) })}</Badge>
        <Text as="span" tone="muted" size="sm">
          <Actor pair={a.requested_by} />
          {' · '}
          <span title={formatDate(a.created_at)}>{t('apps.approvals.askedWhen', { when: formatWhenInline(a.created_at) })}</span>
          {pending && (
            <>
              {' · '}
              {t('apps.approvals.endsIn', { left: timeLeft(a.expires_at, now) })}
            </>
          )}
        </Text>
      </Row>

      {hidden && <Note tone="warning">{t('apps.changes.hiddenChars')}</Note>}

      {!pending && (
        <Note tone={a.status === 'approved' || a.status === 'used' ? 'success' : 'info'}>
          {a.decided_at
            ? t('apps.approvals.decidedAt', { status: a.status, time: formatTime(a.decided_at) })
            : t('apps.approvals.notPending', { status: a.status })}
        </Note>
      )}

      <ChangeSummary
        changes={a.changes}
        tenantId={tenant.id}
        unknownNote={t('apps.approvals.changesUnknown', { agent: agentName, pending: pending ? 'yes' : 'no' })}
      />

      {agentAskedPublic && (
        <Note tone="warning">
          <Stack gap={2}>
            <Text>{t('apps.publish.publicNotYet', { app: appName })}</Text>
            <Text>{t('apps.publish.publicAgentPreview')}</Text>
          </Stack>
        </Note>
      )}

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
                value={colClasses[key] ?? startClass(c)}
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
          {tfItems.some((f) => f.suggested_class) && <UntrustedNote>{t('apps.fields.untrustedMark')}</UntrustedNote>}
          {tfItems.map((f) => {
            const key = tfKey(f)
            return (
              <TelemetryFieldChoice
                key={key}
                f={f}
                name={`tf-${key}`}
                value={tfChoice(f)}
                disabled={busy}
                onChange={(cls) => setTfClasses((prev) => ({ ...prev, [key]: cls }))}
              />
            )
          })}
          {hasMoreTf && (
            <Note>{t('apps.approvals.telemetryMoreUnknown')}</Note>
          )}
        </Stack>
      )}

      {/* The number of fields is not bound to the approval: more can come in at any time. */}
      {pending && canDecide && canManage && (
        <Text tone="muted" size="sm">
          {t('apps.approvals.telemetryLater')}
        </Text>
      )}

      {pending && canDecide && !canManage && (
        <Note>{t('apps.approvals.telemetryNeedsManage')}</Note>
      )}

      {pending && !canDecide && (
        <Note>{t('apps.approvals.cannotDecide', { person: ownerName, app: appName })}</Note>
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
              disabled={busy}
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
