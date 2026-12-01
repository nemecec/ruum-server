import { useRef, useState } from 'react'
import { RuumApiError } from '../../api/client'
import { useApi } from '../../api/useApi'
import { useSession } from '../../app/useSession'
import { formatTime, formatWhenInline } from '../../components/format'
import { t } from '../../i18n'
import {
  Actions,
  Button,
  Chip,
  Dialog,
  ErrorNote,
  Field,
  Fieldset,
  Loaded,
  Note,
  Radio,
  Row,
  Stack,
  Text,
  TextArea,
  useToast,
} from '../../ui'
import { decideApproval, getApproval, type Approval, type DataClass, type Database } from './api'
import { agentName, canDecide, durationText, hasHidden, REASON_MAX, revealHidden, shownName, sqlName, timeLeft, useNow, type AgentContext } from './helpers'
import { RequestAgent, RequestSentence } from './RequestCard'

const CLASSES: DataClass[] = ['normal', 'personal', 'secret']

type Column = Approval['planned_columns'][number]
/** An unambiguous key of a column: names may hold dots and quotes, so the parts are never joined with a dot. */
const columnKey = (c: Column) => JSON.stringify([c.schema, c.table, c.column])

/**
 * The request dialog (S5, design-system 4.24): what an agent asks, exactly as the server sent it.
 * The statement, names and reasons are the agent's text: they render as text only, never as HTML
 * or markdown. Parameters show as markers, never as values. Nothing is decided on open, on close
 * or on Escape: only "Approve" and "Deny" send a decision, once.
 */
export function RequestDialog(props: {
  tenantId: string
  db: Database
  approvalId: string
  meId: string
  ctx: AgentContext
  onClose: () => void
  onDecided: () => void
}) {
  const { tenantId, db, approvalId } = props
  const approval = useApi(() => getApproval(tenantId, db.node.id, approvalId), [tenantId, db.node.id, approvalId])
  const [decided, setDecided] = useState<Approval | null>(null)
  const [busy, setBusy] = useState(false)
  const a = decided ?? approval.data
  const missing = approval.error instanceof RuumApiError && (approval.error.status === 404 || approval.error.status === 403)
  const title = a ? t(a.subject === 'grant' ? 'database.review.titleGrant' : 'database.review.title', { agent: agentName(a) }) : t('database.review.loadingTitle')

  return (
    <Dialog title={title} open size="md" onClose={() => !busy && props.onClose()}>
      {missing ? (
        <Stack>
          <Note>{t('database.review.notFound')}</Note>
          <Actions>
            <Button onClick={props.onClose}>{t('ui.close')}</Button>
          </Actions>
        </Stack>
      ) : (
        <Loaded state={approval} skeleton={4}>
          {() =>
            a && (
              <RequestBody
                key={a.id}
                a={a}
                db={db}
                tenantId={tenantId}
                meId={props.meId}
                ctx={props.ctx}
                busy={busy}
                setBusy={setBusy}
                onDecided={(res) => {
                  setDecided(res)
                  props.onDecided()
                }}
                onConflict={() => {
                  setDecided(null)
                  approval.reload()
                }}
                onClose={props.onClose}
              />
            )
          }
        </Loaded>
      )}
    </Dialog>
  )
}

function RequestBody(props: {
  a: Approval
  db: Database
  tenantId: string
  meId: string
  ctx: AgentContext
  busy: boolean
  setBusy: (b: boolean) => void
  onDecided: (a: Approval) => void
  onConflict: () => void
  onClose: () => void
}) {
  const { a, db } = props
  const { me } = useSession()
  const { toast } = useToast()
  const now = useNow()
  const [chosen, setChosen] = useState<Record<string, DataClass>>({})
  const [comment, setComment] = useState('')
  const [error, setError] = useState<unknown>()
  const [clicked, setClicked] = useState<'approve' | 'deny' | null>(null)
  // A second click while the first call runs sends nothing (the state update comes a render later).
  const sending = useRef(false)
  const agent = agentName(a)
  const pending = a.status === 'pending'
  const decide = canDecide(a, db, props.meId, props.ctx)
  const columns = a.subject === 'migration' ? a.planned_columns : []
  // U2A-D1: a column without a suggestion starts as Personal, never lower than the server's default.
  const classOf = (c: Column): DataClass => chosen[columnKey(c)] ?? c.suggested_class ?? 'personal'
  const readOnly = !pending || !decide.ok
  // The agent's text holds characters that are not seen: they show as markers, and a note says so.
  const hidden =
    [a.statement, a.grant_request?.reason].some((x) => hasHidden(x)) ||
    [a.requested_by.actor.display_name, a.migration_name, ...columns.flatMap((c) => [c.schema, c.table, c.column, c.type])].some((x) =>
      hasHidden(x, true),
    )

  async function send(decision: 'approve' | 'deny') {
    if (sending.current) return
    sending.current = true
    props.setBusy(true)
    setClicked(decision)
    setError(undefined)
    try {
      const text = comment.trim()
      const res = await decideApproval(props.tenantId, db.node.id, a.id, {
        decision,
        ...(text ? { comment: text } : {}),
        // U2A-D2: every planned column, also the unchanged ones, so what the person saw is stored.
        ...(decision === 'approve' && columns.length
          ? { classes: columns.map((c) => ({ schema: c.schema, table: c.table, column: c.column, class: classOf(c) })) }
          : {}),
      })
      toast(
        decision === 'deny'
          ? t('database.review.denied', { agent })
          : t(a.subject === 'grant' ? 'database.review.approvedGrant' : 'database.review.approved', { agent }),
      )
      props.onDecided(res)
    } catch (e) {
      setError(e)
      // The request ended or someone else decided it while the dialog was open: show it as it is now.
      if (e instanceof RuumApiError && e.status === 409) props.onConflict()
    } finally {
      sending.current = false
      props.setBusy(false)
      setClicked(null)
    }
  }

  return (
    <Stack gap={4}>
      <Text tone="muted" size="sm">
        <RequestAgent a={a} /> · {t('database.review.asked', { time: formatWhenInline(a.created_at) })}
        {pending && ` · ${t('database.review.ends', { left: timeLeft(a.expires_at, now) })}`}
      </Text>
      <Text>
        <RequestSentence a={a} dbName={db.node.name} />
      </Text>
      {a.estimated_rows != null && <Text weight="strong">{t('database.request.rows', { n: a.estimated_rows })}</Text>}
      {hidden && <Note tone="warning">{t('database.review.hiddenChars')}</Note>}

      {a.subject === 'statement' && (
        <>
          <Statement label={t('database.review.statementLabel', { agent })} sql={a.statement ?? ''} />
          <Params a={a} />
          <Text size="sm">{t('database.review.statementEffect', { agent })}</Text>
        </>
      )}

      {a.subject === 'migration' && (
        <>
          <Text>{t('database.review.migrationBody', { n: columns.length })}</Text>
          <details>
            <summary>{t('database.review.migrationShow')}</summary>
            <Statement label={t('database.review.migrationLabel', { name: shownName(a.migration_name ?? ''), agent })} sql={a.statement ?? ''} />
          </details>
          <Note>{t('database.review.migrationEffect')}</Note>
          {columns.length > 0 && (
            <Stack gap={3}>
              <h3>{t('database.columns.heading')}</h3>
              <Text size="sm">{t('database.columns.intro')}</Text>
              {columns.map((c) => (
                <ColumnChoice
                  key={columnKey(c)}
                  c={c}
                  agent={agent}
                  value={classOf(c)}
                  disabled={readOnly || props.busy}
                  onChange={(v) => setChosen((s) => ({ ...s, [columnKey(c)]: v }))}
                />
              ))}
            </Stack>
          )}
        </>
      )}

      {a.subject === 'grant' && a.grant_request && (
        <>
          <Text>
            {t('database.review.grantAsks', {
              agent,
              kind: a.grant_request.kind,
              duration: durationText(a.grant_request.duration_minutes),
            })}
          </Text>
          {a.grant_request.reason && (
            <Stack gap={1}>
              <Text size="sm" tone="muted">
                {t('database.review.reason', { agent })}
              </Text>
              <Text as="blockquote" italic>
                {revealHidden(a.grant_request.reason)}
              </Text>
            </Stack>
          )}
          <Text size="sm">
            {t('database.review.grantEffect', {
              agent,
              kind: a.grant_request.kind,
              db: db.node.name,
              duration: durationText(a.grant_request.duration_minutes),
            })}
          </Text>
        </>
      )}

      {a.comment && (
        <Text size="sm">
          {t('database.review.commentShown')} <Text as="span" italic>{a.comment}</Text>
        </Text>
      )}
      {!pending && <DecidedNote a={a} me={me.user.display_name} meId={props.meId} />}
      {pending && decide.ok === false && <Note>{t(decide.key, decide.values)}</Note>}
      <ErrorNote error={error} />

      {pending && decide.ok ? (
        <>
          <Field
            label={t('database.review.comment', { agent })}
            hint={t('database.review.commentCount', { n: comment.length, max: REASON_MAX })}
            hintId="review-comment-count"
          >
            <TextArea
              rows={2}
              maxLength={REASON_MAX}
              value={comment}
              disabled={props.busy}
              aria-describedby="review-comment-count"
              onChange={(e) => setComment(e.target.value)}
            />
          </Field>
          <Actions>
            <Button disabled={props.busy} busy={clicked === 'deny'} onClick={() => send('deny')}>
              {t('database.review.deny')}
            </Button>
            <Button variant="primary" disabled={props.busy} busy={clicked === 'approve'} onClick={() => send('approve')}>
              {columns.length ? t('database.review.approveColumns', { n: columns.length }) : t('database.review.approve')}
            </Button>
          </Actions>
        </>
      ) : (
        <Actions>
          <Button onClick={props.onClose}>{t('ui.close')}</Button>
        </Actions>
      )}
    </Stack>
  )
}

/**
 * The agent's SQL in a read-only, scrolling text field, labelled as written by the agent. A text
 * field shows the text as it is: never HTML, never markdown. Hidden characters (direction
 * controls, zero-width characters) show as markers, so the SQL reads in the order it is stored.
 */
function Statement({ label, sql }: { label: string; sql: string }) {
  const shown = revealHidden(sql)
  return (
    <Field label={label}>
      <TextArea readOnly mono rows={Math.min(10, Math.max(2, shown.split('\n').length))} value={shown} />
    </Field>
  )
}

/** Each parameter as a marker chip, never a value (`params` holds markers or `null`). */
function Params({ a }: { a: Approval }) {
  if (a.params.length === 0) return null
  return (
    <Row gap={2}>
      <Text as="span" size="sm">
        {t('database.review.values')}
      </Text>
      {a.params.map((p, i) =>
        p ? (
          <Chip key={i} kind="hidden">
            {p.class === 'secret' ? t('database.review.hiddenSecret') : t('database.review.hiddenPersonal')}
          </Chip>
        ) : (
          <Chip key={i} kind="value">
            {t('database.review.null')}
          </Chip>
        ),
      )}
    </Row>
  )
}

/** "customers.email", or `"a.b".c` when a name needs quotes; the schema shows when it is not `public`. */
function columnLabel(c: Column): string {
  const parts = c.schema === 'public' ? [c.table, c.column] : [c.schema, c.table, c.column]
  return parts.map(sqlName).join('.')
}

/** One planned column: its class as a radio group, the suggestion and the warning when lowered. */
function ColumnChoice(props: { c: Column; agent: string; value: DataClass; disabled: boolean; onChange: (v: DataClass) => void }) {
  const { c, value } = props
  const name = `class-${columnKey(c)}`
  return (
    <Fieldset legend={columnLabel(c)}>
      <Text size="sm" tone="muted">
        {c.type ? `${shownName(c.type)} · ` : ''}
        {t('database.column.change', { change: c.change })}
      </Text>
      <Row gap={4}>
        {CLASSES.map((k) => (
          <Radio
            key={k}
            name={name}
            label={t('database.class', { cls: k })}
            checked={value === k}
            disabled={props.disabled}
            onChange={() => props.onChange(k)}
          />
        ))}
      </Row>
      <Text size="sm" tone="muted">
        {c.suggested_class
          ? t('database.column.suggested', { agent: props.agent, cls: c.suggested_class })
          : t('database.column.noSuggestion')}
      </Text>
      {value === 'normal' && <Note tone="warning">{t('database.column.warnNormal', { column: sqlName(c.column) })}</Note>}
      {value === 'personal' && c.suggested_class === 'secret' && (
        <Note tone="warning">{t('database.column.warnPersonal', { column: sqlName(c.column) })}</Note>
      )}
    </Fieldset>
  )
}

/** Who decided a request that waits no more, and when (S5 states). */
function DecidedNote({ a, me, meId }: { a: Approval; me: string; meId: string }) {
  const agent = agentName(a)
  if (a.status === 'expired') return <Note>{t('database.review.ended', { agent })}</Note>
  const name = a.decided_by === meId ? me : (a.decided_by_display_name ?? t('actor.someone'))
  const time = a.decided_at ? formatTime(a.decided_at) : ''
  return <Note tone={a.status === 'denied' ? 'warning' : 'success'}>{t('database.review.decided', { status: a.status, name, time, agent })}</Note>
}
