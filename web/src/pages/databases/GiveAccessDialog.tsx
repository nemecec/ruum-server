import { useRef, useState, type FormEvent } from 'react'
import { useNames } from '../../app/useNames'
import { formatTime } from '../../components/format'
import { t } from '../../i18n'
import { Actions, Button, Dialog, ErrorNote, Field, Fieldset, Indent, Note, Radio, Select, Skeleton, Stack, Text, TextArea, useToast } from '../../ui'
import { createGrant, type Agent, type Database, type GrantKind } from './api'
import { DEFAULT_MINUTES, DURATIONS, durationText, maxMinutes, REASON_MAX, useNow, type GivePrefill } from './helpers'

/** An agent whose access is below Can edit cannot change data (`write_live` needs `edit` in its scope). */
const canWrite = (a: Agent | undefined) => !!a && (a.scope.max_role === 'edit' || a.scope.max_role === 'manage')

/**
 * The give-access prompt (design-system 4.23, journeys J11): an agent of the person's own, the kind
 * of access and the time. A link (`?give=...`) only fills the fields; nothing is given until the
 * person clicks the button.
 */
export function GiveAccessDialog(props: {
  tenantId: string
  db: Database
  meId: string
  /** The agents the person may list (an admin sees all; only their own can get access). */
  agents: Agent[]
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
  const own = props.agents.filter((a) => a.owner_id === props.meId && !a.disabled_at)
  const linked = prefill?.agentId ? props.agents.find((a) => a.id === prefill.agentId) : undefined
  const otherOwner = linked && linked.owner_id !== props.meId ? linked : undefined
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
  const agentLabel = agent?.name ?? ''
  const viewerOnly = !db.my_permissions?.query_write
  const agentViewOnly = agent ? !canWrite(agent) : false
  const writeBlocked = viewerOnly || agentViewOnly
  const effectiveMinutes = Math.min(minutes, maxMinutes(kind))
  const until = new Date(now + effectiveMinutes * 60000)
  const disabled = busy || !agent || (kind === 'write_live' && writeBlocked)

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
      toast(t('database.give.toast', { kind, agent: agent.name, name, time: formatTime(res.grant.expires_at) }))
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
      {otherOwner ? (
        <Stack>
          <Note>{t('database.give.otherOwner', { name: names.person(otherOwner.owner_id)?.name ?? '', hasName: names.person(otherOwner.owner_id) ? 'yes' : 'no' })}</Note>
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
          {prefill?.fromLink && fromLink && (
            <Note>{t('database.review.grantAsks', { agent: fromLink.name, kind: prefill.kind, duration: durationText(prefill.minutes) })}</Note>
          )}
          <Field label={t('database.give.agent')}>
            <Select value={chosenId} disabled={busy} onChange={(e) => setAgentId(e.target.value)}>
              {own.map((a) => (
                <option key={a.id} value={a.id}>
                  {a.name}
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
                    ? t('database.give.agentView', { agent: agentLabel })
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
              {DURATIONS.map((m) => (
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
                ? t('database.give.summary.write', { agent: agent.name, name, time: formatTime(until), now: formatTime(new Date(now)) })
                : t('database.give.summary.personal', { agent: agent.name, name, time: formatTime(until) })}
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
