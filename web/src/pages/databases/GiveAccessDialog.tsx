import { useRef, useState, type FormEvent } from 'react'
import { useNames } from '../../app/useNames'
import { formatTime } from '../../components/format'
import { t } from '../../i18n'
import { Actions, Button, Dialog, ErrorNote, Field, Fieldset, Indent, Note, Radio, Select, Skeleton, Stack, Text, TextArea, useToast } from '../../ui'
import { createGrant, type Database, type GrantKind } from './api'
import { agentBlock, DEFAULT_MINUTES, durationChoices, durationText, maxMinutes, REASON_MAX, shownName, useNow, type AgentContext, type GivePrefill } from './helpers'

/**
 * The give-access prompt (design-system 4.23, journeys J11): an agent of the person's own, the kind
 * of access and the time. A link (`?give=...`) only fills the fields; nothing is given until the
 * person clicks the button.
 */
export function GiveAccessDialog(props: {
  tenantId: string
  db: Database
  meId: string
  /** The agents the person may list (an admin sees all; only their own can get access) and the folders. */
  ctx: AgentContext
  agentsLoading: boolean
  prefill: GivePrefill | null
  onClose: () => void
  onGiven: () => void
}) {
  const { db, prefill } = props
  const name = db.node.name
  const { toast } = useToast()
  const names = useNames()
  const now = useNow()
  const { agents, ancestors } = props.ctx
  // The person's own agents that can get at least one kind of access to this database now.
  const own = agents.filter((a) => a.owner_id === props.meId && !agentBlock(a, 'read_personal', ancestors, now))
  const linked = prefill?.agentId ? agents.find((a) => a.id === prefill.agentId) : undefined
  const otherOwner = linked && linked.owner_id !== props.meId ? linked : undefined
  // The link names an own agent that cannot get access now: say why, never pick another agent.
  const linkedBlock = linked && !otherOwner ? agentBlock(linked, 'read_personal', ancestors, now) : null
  // The link names an agent that is not in the list: never pick another one in its place.
  const linkedUnknown = !!prefill?.agentGiven && !linked && props.ctx.agentsLoaded
  const [agentId, setAgentId] = useState<string | null>(null)
  const [kind, setKind] = useState<GrantKind>(prefill?.kind ?? 'write_live')
  const [minutes, setMinutes] = useState(prefill?.minutes ?? DEFAULT_MINUTES)
  const [reason, setReason] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const sending = useRef(false)

  // The link's agent when it is one of the person's own enabled agents, else the first of them.
  const fromLink = own.find((a) => a.id === prefill?.agentId)
  const chosenId = agentId ?? fromLink?.id ?? own[0]?.id ?? ''
  const agent = own.find((a) => a.id === chosenId)
  // Agent names show with hidden characters marked: two agents never look the same (review U-2a).
  const agentLabel = agent ? shownName(agent.name) : ''
  // `my_permissions` is optional in the contract: without `query_read` and `read_personal` (for a
  // person both follow from Can view) the person may give nothing, without `query_write` no write
  // access (fail closed; the server checks it again).
  const noRead = db.my_permissions?.query_read !== true || db.my_permissions.read_personal !== true
  const viewerOnly = db.my_permissions?.query_write !== true
  const agentViewOnly = agent ? agentBlock(agent, 'write_live', ancestors, now) !== null : false
  const writeBlocked = viewerOnly || agentViewOnly
  const effectiveMinutes = Math.min(minutes, maxMinutes(kind))
  const until = new Date(now + effectiveMinutes * 60000)
  const disabled = busy || !agent || noRead || (kind === 'write_live' && writeBlocked)

  async function submit(e: FormEvent) {
    e.preventDefault()
    if (disabled || sending.current || !agent) return
    sending.current = true
    setBusy(true)
    setError(undefined)
    try {
      const text = reason.trim()
      const res = await createGrant(props.tenantId, db.node.id, {
        kind,
        agent_id: agent.id,
        duration_minutes: effectiveMinutes,
        ...(text ? { reason: text } : {}),
      })
      toast(t('database.give.toast', { kind, agent: shownName(agent.name), name, time: formatTime(res.grant.expires_at) }))
      props.onGiven()
      props.onClose()
    } catch (err) {
      setError(err)
      setBusy(false)
    } finally {
      sending.current = false
    }
  }

  return (
    <Dialog title={t('database.give.title', { name })} open onClose={() => !busy && props.onClose()}>
      {noRead ? (
        <Stack>
          <Note>{t('database.give.noRead', { name })}</Note>
          <Actions>
            <Button onClick={props.onClose}>{t('ui.close')}</Button>
          </Actions>
        </Stack>
      ) : otherOwner ? (
        <Stack>
          <Note>{t('database.give.otherOwner', { name: names.person(otherOwner.owner_id)?.name ?? '', hasName: names.person(otherOwner.owner_id) ? 'yes' : 'no' })}</Note>
          <Actions>
            <Button onClick={props.onClose}>{t('ui.close')}</Button>
          </Actions>
        </Stack>
      ) : linkedUnknown || props.ctx.agentsError || props.ctx.ancestorsError ? (
        <Stack>
          <ErrorNote error={props.ctx.agentsError ?? props.ctx.ancestorsError} />
          {linkedUnknown && !props.ctx.agentsError && !props.ctx.ancestorsError && <Note>{t('database.give.unknownAgent')}</Note>}
          <Actions>
            <Button onClick={props.onClose}>{t('ui.close')}</Button>
          </Actions>
        </Stack>
      ) : linked && linkedBlock ? (
        <Stack>
          <Note>
            {linkedBlock === 'checking'
              ? t('database.review.checkingAgent', { agent: shownName(linked.name) })
              : t('database.review.cannot.agent', { why: linkedBlock, agent: shownName(linked.name), db: name })}
          </Note>
          <Actions>
            <Button onClick={props.onClose}>{t('ui.close')}</Button>
          </Actions>
        </Stack>
      ) : props.agentsLoading ? (
        <Skeleton lines={3} />
      ) : own.length === 0 ? (
        <Stack>
          <Note>{t('database.noAgent', { name })}</Note>
          <Actions>
            <Button onClick={props.onClose}>{t('ui.close')}</Button>
          </Actions>
        </Stack>
      ) : (
        <Stack as="form" gap={4} onSubmit={submit}>
          {prefill?.fromLink && prefill.minutesFromLink && fromLink && (
            <Note>{t('database.review.grantAsks', { agent: shownName(fromLink.name), kind: prefill.kind, duration: durationText(prefill.minutes) })}</Note>
          )}
          <Field label={t('database.give.agent')}>
            <Select value={chosenId} disabled={busy} onChange={(e) => setAgentId(e.target.value)}>
              {own.map((a) => (
                <option key={a.id} value={a.id}>
                  {shownName(a.name)}
                </option>
              ))}
            </Select>
          </Field>
          <Fieldset legend={t('database.give.access')}>
            <Radio
              name="give-kind"
              label={t('database.grant.kind', { kind: 'write_live' })}
              checked={kind === 'write_live'}
              disabled={busy || writeBlocked}
              aria-describedby="give-write-help"
              onChange={() => setKind('write_live')}
            />
            <Indent>
              <Text size="sm" tone="muted" id="give-write-help">
                {viewerOnly
                  ? t('database.give.viewerNoWrite', { name })
                  : agentViewOnly
                    ? t('database.review.cannot.agent', { why: agentBlock(agent!, 'write_live', ancestors, now) ?? 'view', agent: agentLabel, db: name })
                    : t('database.give.write.help', { name })}
              </Text>
            </Indent>
            <Radio
              name="give-kind"
              label={t('database.grant.kind', { kind: 'read_personal' })}
              checked={kind === 'read_personal'}
              disabled={busy}
              aria-describedby="give-personal-help"
              onChange={() => setKind('read_personal')}
            />
            <Indent>
              <Text size="sm" tone="muted" id="give-personal-help">
                {t('database.give.personal.help')}
              </Text>
            </Indent>
          </Fieldset>
          <Field
            label={t('database.give.for')}
            hint={kind === 'read_personal' ? t('database.give.capPersonal') : undefined}
            hintId="give-for-hint"
          >
            <Select
              value={String(effectiveMinutes)}
              disabled={busy}
              aria-describedby={kind === 'read_personal' ? 'give-for-hint' : undefined}
              onChange={(e) => setMinutes(Number(e.target.value))}
            >
              {durationChoices(prefill?.minutesFromLink ? prefill.minutes : null).map((m) => (
                <option key={m} value={m} disabled={m > maxMinutes(kind)}>
                  {durationText(m)}
                </option>
              ))}
            </Select>
          </Field>
          <Field
            label={t('database.give.reason')}
            hint={t('database.review.commentCount', { n: reason.length, max: REASON_MAX })}
            hintId="give-reason-count"
          >
            <TextArea
              rows={2}
              maxLength={REASON_MAX}
              value={reason}
              disabled={busy}
              aria-describedby="give-reason-count"
              onChange={(e) => setReason(e.target.value)}
            />
          </Field>
          {agent && !(kind === 'write_live' && writeBlocked) && (
            <Text>
              {kind === 'write_live'
                ? t('database.give.summary.write', { agent: agentLabel, name, time: formatTime(until), now: formatTime(new Date(now)) })
                : t('database.give.summary.personal', { agent: agentLabel, name, time: formatTime(until) })}
            </Text>
          )}
          <ErrorNote error={error} />
          <Actions>
            <Button disabled={busy} onClick={props.onClose}>
              {t('ui.cancel')}
            </Button>
            <Button variant="primary" type="submit" disabled={disabled} busy={busy}>
              {t('database.give.button', { duration: durationText(effectiveMinutes) })}
            </Button>
          </Actions>
        </Stack>
      )}
    </Dialog>
  )
}
