// The plan of one space in the Ruum admin console (card PLAN-ADMIN, contracts/admin/openapi.yaml
// `setTenantPlan`). The admin picks the plan and gives a reason for the space's activity log. A
// smaller plan is refused while the space holds more than it allows (`plan_over_limits`: the
// dialog lists what is over, and there is no way past it); its other lower limits are listed
// first (`plan_lower_limits`), and "Change anyway" sends the change again with the confirmation
// value of that list. The value names exactly the list shown: when the plan or the list changed
// in between, the server answers with the new list, which the dialog shows instead. Each lower
// limit says when it acts (card PLAN-2, T-317); lower version limits keep the old history for
// `details.versions_kept_days` days (T-316), so the dialog names that date.

import { useState, type FormEvent } from 'react'
import { RuumApiError, unwrap } from '../../api/client'
import { adminClient, type AdminSchemas, type AdminTenant } from '../../api/admin'
import { loginUrl } from '../../app/auth'
import { formatBytes, formatDay, formatNumber } from '../../components/format'
import { Actions, Button, ButtonAnchor, Dialog, ErrorNote, Field, Note, ProseList, Select, Stack, Text, TextInput, useToast, shownName } from '../../ui'
import { t } from '../../i18n'

type Plan = AdminTenant['plan']
type LowerLimit = AdminSchemas['PlanLimitChange']
type OverLimit = AdminSchemas['PlanOverLimit']

/** The longest reason, as in the contract (`PlanChange.reason`). */
const REASON_MAX = 500
const PLANS: Plan[] = ['free', 'personal', 'team']

/** The name of a limit in plain words; an unknown name (a newer server) as it is. */
function limitName(limit: string): string {
  return t('platform.plan.limit', { limit: shownName(limit.replace(/\./g, '_')) })
}

/** A value of a limit in the unit its name says: bytes, days, megabytes, on or off, a count. */
function limitValue(limit: string, v: number | boolean | null | undefined): string {
  if (v === null || v === undefined) return t('platform.plan.noLimit')
  if (typeof v === 'boolean') return v ? t('platform.on') : t('platform.off')
  if (limit.endsWith('_bytes')) return formatBytes(v)
  if (limit.endsWith('_mb')) return formatBytes(v * 1024 * 1024)
  if (limit.endsWith('_days')) return t('limits.days', { n: v })
  return formatNumber(v)
}

function lowerOf(e: unknown): { items: LowerLimit[]; confirmation: string; keptDays?: number } | null {
  if (!(e instanceof RuumApiError) || e.hint !== 'plan_lower_limits') return null
  const lower = e.details?.lower
  const confirmation = e.details?.confirmation
  const kept = e.details?.versions_kept_days
  return {
    items: Array.isArray(lower) ? (lower as LowerLimit[]) : [],
    confirmation: typeof confirmation === 'string' ? confirmation : '',
    // Only the server's own number: a server without the grace (an older release) deletes
    // older versions at the next save, and the dialog must say so (Kimi review of PLAN-2, 3).
    // A sane range only (the server sends 30), so the date is always valid (review of PLAN-2).
    ...(typeof kept === 'number' && Number.isFinite(kept) && kept >= 0 && kept <= 3650 ? { keptDays: kept } : {}),
  }
}

/** When a lower limit acts, in plain words; `keptDays` (from the server) dates the version history. */
function limitWhen(limit: string, keptDays: number | undefined): string {
  const versions = limit === 'version_days' || limit === 'version_count'
  if (versions && keptDays === undefined) return t('platform.plan.lower.versionsNow')
  const date = new Date(Date.now() + (keptDays ?? 0) * 24 * 60 * 60 * 1000)
  return t('platform.plan.lower.when', { limit: limit.replace(/\./g, '_'), date: formatDay(date) })
}

function overOf(e: unknown): OverLimit[] | null {
  if (!(e instanceof RuumApiError) || e.hint !== 'plan_over_limits') return null
  const over = e.details?.over
  return Array.isArray(over) ? (over as OverLimit[]) : []
}

export function PlanDialog({ space, onClose, onSaved }: { space: AdminTenant; onClose: () => void; onSaved: () => void }) {
  const { toast } = useToast()
  const [plan, setPlan] = useState<Plan>(space.plan)
  const [reason, setReason] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  // The lower limits the server listed for this plan: shown, and "Change anyway" confirms them.
  const [lower, setLower] = useState<{ plan: Plan; items: LowerLimit[]; confirmation: string; keptDays?: number } | null>(null)
  const over = overOf(error)
  const confirming = lower !== null && lower.plan === plan
  const planName = (p: Plan) => t('limits.plan.name', { plan: shownName(p) })

  async function save(e: FormEvent) {
    e.preventDefault()
    setBusy(true)
    setError(undefined)
    try {
      await unwrap(
        adminClient.PUT('/v1/platform/tenants/{tenant_id}/plan', {
          params: { path: { tenant_id: space.id } },
          body: { plan, reason: reason.trim(), ...(confirming ? { confirmation: lower.confirmation } : {}) },
        }),
      )
      toast(t('platform.plan.saved', { space: shownName(space.name), plan: planName(plan) }))
      onSaved()
    } catch (err) {
      const refused = lowerOf(err)
      if (refused) setLower({ plan, ...refused })
      else {
        // Any other answer: the list shown may no longer hold, so it is not confirmed later.
        setLower(null)
        setError(err)
      }
      setBusy(false)
    }
  }

  return (
    <Dialog title={t('platform.plan.title', { space: shownName(space.name) })} open onClose={() => !busy && onClose()}>
      <Stack as="form" gap={4} onSubmit={save}>
        <Text tone="muted" size="sm">
          {t('platform.plan.intro', { plan: planName(space.plan) })}
        </Text>
        <Field label={t('platform.col.plan')}>
          <Select
            value={plan}
            disabled={busy}
            onChange={(e) => {
              setPlan(e.target.value as Plan)
              setError(undefined)
            }}
          >
            {PLANS.map((p) => (
              <option key={p} value={p}>
                {planName(p)}
              </option>
            ))}
          </Select>
        </Field>
        <Field label={t('platform.dialog.reason')} hint={t('platform.plan.reason.hint')}>
          <TextInput required maxLength={REASON_MAX} value={reason} onChange={(e) => setReason(e.target.value)} />
        </Field>
        {confirming && (
          <Note role="alert" tone="warning">
            <Stack gap={2}>
              <span>{t('platform.plan.lower', { plan: planName(plan) })}</span>
              <ProseList size="sm">
                {lower.items.map((l) => (
                  <li key={l.limit}>
                    <span>
                      {t('platform.plan.lower.item', {
                        limit: limitName(l.limit),
                        from: limitValue(l.limit, l.from),
                        to: limitValue(l.limit, l.to),
                      })}
                    </span>{' '}
                    <span>{limitWhen(l.limit, lower.keptDays)}</span>
                  </li>
                ))}
              </ProseList>
            </Stack>
          </Note>
        )}
        {over ? (
          <Note role="alert" tone="danger">
            <Stack gap={2}>
              <span>{t('platform.plan.over', { space: shownName(space.name), plan: planName(plan) })}</span>
              <ProseList size="sm">
                {over.map((o) => (
                  <li key={o.limit}>
                    {t('platform.plan.over.item', {
                      limit: limitName(o.limit),
                      used: limitValue(o.limit, o.used),
                      max: limitValue(o.limit, o.max),
                    })}
                  </li>
                ))}
              </ProseList>
            </Stack>
          </Note>
        ) : error instanceof RuumApiError && error.hint === 'platform_admin_sign_in_again' ? (
          // A change needs a sign-in from the last hour (Kimi review of ADMIN-1, finding 2).
          <Note role="alert" tone="warning" action={<ButtonAnchor href={loginUrl('/platform')}>{t('platform.signInAgain.button')}</ButtonAnchor>}>
            {t('platform.signInAgain')}
          </Note>
        ) : error instanceof RuumApiError && error.hint === 'plan_changed' ? (
          <Note role="alert" tone="warning">
            {t('platform.plan.changed')}
          </Note>
        ) : error instanceof RuumApiError && error.hint === 'plan_downgrades_paused' ? (
          <Note role="alert" tone="warning">
            {t('platform.plan.downgradesPaused')}
          </Note>
        ) : (
          <ErrorNote error={error} />
        )}
        <Actions>
          <Button onClick={onClose} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" variant="primary" busy={busy} disabled={busy || plan === space.plan || !reason.trim() || over !== null}>
            {confirming ? t('platform.plan.confirm') : t('common.save')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}
