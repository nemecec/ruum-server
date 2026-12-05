// The access entries of the activity log name the item once in both branches of `hasItem`: with
// its name, and in their own words when the name is unknown (et used to read "andis failile või
// kaustale fail või kaust ligipääsu", review of 2026-12-05).
import { describe, expect, it } from 'vitest'
import en from '../../locales/en.json'
import et from '../../locales/et.json'
import { makeIntl } from '../../i18n/intl'

const keys = ['audit.grant.added', 'audit.grant.added.mayJoin', 'audit.grant.removed', 'audit.grant.updated'] as const
const values = { who: 'Grace', role: 'edit', old: 'view', new: 'edit', item: 'Plan.pdf' }
const say = (messages: Record<string, string>, locale: string, key: string, hasItem: string) =>
  makeIntl(locale, messages).formatMessage({ id: key }, { ...values, hasItem }) as string

describe('access entries of the activity log', () => {
  it.each(keys)('%s names a known item once (en and et)', (key) => {
    expect(say(en.messages, 'en', key, 'yes')).toContain('Plan.pdf')
    expect(say(et.messages, 'et', key, 'yes')).toMatch(/(faili|failile|faililt) või (kausta|kaustale|kaustalt) Plan\.pdf/)
  })

  it.each(keys)('%s says "a file or folder" once when the name is unknown (en and et)', (key) => {
    const e = say(en.messages, 'en', key, 'other')
    expect(e).toContain('a file or folder')
    expect(e).not.toContain('Plan.pdf')
    const t = say(et.messages, 'et', key, 'other')
    expect(t).not.toContain('Plan.pdf')
    expect(t.match(/ või /g)).toHaveLength(1)
    expect(t).not.toContain('fail või kaust')
  })

  it('reads naturally in both branches', () => {
    expect(say(en.messages, 'en', 'audit.grant.added', 'yes')).toBe('gave Grace edit access to Plan.pdf')
    expect(say(en.messages, 'en', 'audit.grant.added', 'other')).toBe('gave Grace edit access to a file or folder')
    expect(say(et.messages, 'et', 'audit.grant.added', 'yes')).toBe('andis failile või kaustale Plan.pdf ligipääsu: Grace (edit)')
    expect(say(et.messages, 'et', 'audit.grant.added', 'other')).toBe('andis failile või kaustale ligipääsu: Grace (edit)')
    expect(say(et.messages, 'et', 'audit.grant.removed', 'other')).toBe('eemaldas faililt või kaustalt ligipääsu: Grace (edit)')
  })
})
