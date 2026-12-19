// Card PLAN-2, T-316: a Ruum admin's move to a plan that keeps fewer versions names, in the
// activity log of the space, the day until which older versions stay. It is the notice that the
// space's people get before older versions are deleted (review of PLAN-2, required change 5).
import { describe, expect, it } from 'vitest'
import type { Schemas } from '../../api/client'
import en from '../../locales/en.json'
import et from '../../locales/et.json'
import { makeIntl } from '../../i18n/intl'
import { auditText } from './audit'

const entry = (data: Record<string, unknown>) =>
  ({
    id: '00000000-0000-7000-8000-000000000001',
    action: 'platform.plan_changed',
    target_type: 'tenant',
    target_id: '00000000-0000-7000-8000-000000000002',
    data: { before: 'team', after: 'personal', ...data },
  }) as unknown as Schemas['AuditEntry']

describe('plan changes in the activity log', () => {
  it('names the day until which older versions stay', () => {
    const text = auditText(entry({ versions_kept_until: '2027-01-18T10:00:00Z' }))
    expect(text).toBe('changed the plan: Personal; older versions stay until Jan 18, 2027')
  })

  it('names only the plan when no version limit got lower', () => {
    expect(auditText(entry({}))).toBe('changed the plan: Personal')
    expect(auditText(entry({ versions_kept_until: 'not a date' }))).toBe('changed the plan: Personal')
  })

  it('reads in Estonian', () => {
    const say = makeIntl('et', et.messages).formatMessage({ id: 'audit.plan.versionsKept' }, { plan: 'Personal', date: '18. jaan 2027' })
    expect(say).toBe('Personal; vanemad versioonid jäävad alles kuni 18. jaan 2027')
    expect(makeIntl('en', en.messages).formatMessage({ id: 'audit.plan.versionsKept' }, { plan: 'Personal', date: 'x' })).toContain('older versions stay until x')
  })
})
