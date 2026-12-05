// The access entries of the activity log name the item once, by its kind when it is known: with
// its name, and in their own words when the item is unknown (et used to read "andis failile või
// kaustale fail või kaust ligipääsu", review of 2026-12-05). Estonian inflects the role and the
// grantee ("andis kasutajale Grace failile Plan.pdf muutmise õiguse", the person's wording of
// 2026-12-05) from `roleCode` and `whoKind`; English uses the labels.
import { describe, expect, it } from 'vitest'
import en from '../../locales/en.json'
import et from '../../locales/et.json'
import { makeIntl } from '../../i18n/intl'

const keys = ['audit.grant.added', 'audit.grant.added.mayJoin', 'audit.grant.removed', 'audit.grant.updated'] as const
type Values = Record<string, string>
const base: Values = { who: 'Grace', whoKind: 'other', role: 'edit', roleCode: 'edit', old: 'view', new: 'edit', item: 'Plan.pdf', itemKind: 'file' }
const say = (lang: 'en' | 'et', key: string, values: Values = {}) =>
  makeIntl(lang, (lang === 'en' ? en : et).messages).formatMessage({ id: key }, { ...base, ...values }) as string

describe('access entries of the activity log', () => {
  it.each(keys)('%s names a known file or folder once, by its kind (en and et)', (key) => {
    expect(say('en', key)).toContain('Plan.pdf')
    expect(say('et', key)).toMatch(/(faili|failile|faililt) Plan\.pdf/)
    expect(say('et', key, { item: 'Projektid', itemKind: 'folder' })).toMatch(/(kausta|kaustale|kaustalt) Projektid/)
    expect(say('et', key)).not.toContain(' või ')
  })

  it.each(keys)('%s says "a file or folder" once when the item is unknown (en and et)', (key) => {
    const e = say('en', key, { itemKind: 'other' })
    expect(e).toContain('a file or folder')
    expect(e).not.toContain('Plan.pdf')
    const t = say('et', key, { itemKind: 'other' })
    expect(t).not.toContain('Plan.pdf')
    expect(t.match(/ või /g)).toHaveLength(1)
    expect(t).not.toContain('fail või kaust')
  })

  it('reads naturally in English, as before', () => {
    expect(say('en', 'audit.grant.added')).toBe('gave Grace edit access to Plan.pdf')
    expect(say('en', 'audit.grant.added', { itemKind: 'other' })).toBe('gave Grace edit access to a file or folder')
    expect(say('en', 'audit.grant.added.mayJoin', { who: 'ann@example.com', whoKind: 'email' })).toBe(
      'shared Plan.pdf with ann@example.com (edit; may join as a guest)',
    )
    expect(say('en', 'audit.grant.removed', { itemKind: 'other' })).toBe('removed the edit access of Grace to a file or folder')
    expect(say('en', 'audit.grant.updated', { item: 'Projektid', itemKind: 'folder' })).toBe('changed the access of Grace to Projektid from view to edit')
  })

  it('reads naturally in Estonian, with the kind of the item, the grantee and the role inflected', () => {
    const r = { role: 'muutmisõigus', old: 'vaatamisõigus', new: 'muutmisõigus' }
    const folder = { item: 'Projektid', itemKind: 'folder' }
    expect(say('et', 'audit.grant.added', r)).toBe('andis kasutajale Grace failile Plan.pdf muutmise õiguse')
    expect(say('et', 'audit.grant.added', { ...r, ...folder, roleCode: 'view' })).toBe('andis kasutajale Grace kaustale Projektid vaatamise õiguse')
    expect(say('et', 'audit.grant.added', { ...r, itemKind: 'other' })).toBe('andis kasutajale Grace failile või kaustale muutmise õiguse')
    expect(say('et', 'audit.grant.added.mayJoin', { ...r, who: 'ann@example.com', whoKind: 'email', roleCode: 'comment' })).toBe(
      'jagas aadressile ann@example.com faili Plan.pdf kommenteerimise õigusega; ta võib liituda külalisena',
    )
    expect(say('et', 'audit.grant.removed', { ...r, ...folder, roleCode: 'manage' })).toBe('võttis kasutajalt Grace kausta Projektid haldamise õiguse')
    expect(say('et', 'audit.grant.removed', { ...r, itemKind: 'other' })).toBe('võttis kasutajalt Grace faili või kausta muutmise õiguse')
    expect(say('et', 'audit.grant.updated', r)).toBe('muutis kasutaja Grace õigust failile Plan.pdf: vaatamisõigus → muutmisõigus')
    expect(say('et', 'audit.grant.updated', { ...r, ...folder })).toBe('muutis kasutaja Grace õigust kaustale Projektid: vaatamisõigus → muutmisõigus')
  })

  it('fits every kind of grantee in Estonian', () => {
    const r = { role: 'muutmisõigus' }
    expect(say('et', 'audit.grant.added', { ...r, who: 'keegi', whoKind: 'someone' })).toBe('andis kellelegi failile Plan.pdf muutmise õiguse')
    expect(say('et', 'audit.grant.added', { ...r, who: 'kõik ruumis Tiim', whoKind: 'everyone' })).toBe(
      'andis kõigile selle ruumi liikmetele failile Plan.pdf muutmise õiguse',
    )
    expect(say('et', 'audit.grant.removed', { ...r, who: 'ann@example.com', whoKind: 'email' })).toBe(
      'võttis aadressilt ann@example.com faili Plan.pdf muutmise õiguse',
    )
    expect(say('et', 'audit.grant.updated', { who: 'keegi', whoKind: 'someone', old: 'vaatamisõigus', new: 'muutmisõigus' })).toBe(
      'muutis kellegi õigust failile Plan.pdf: vaatamisõigus → muutmisõigus',
    )
  })

  it('keeps the role label for a role it does not know (et)', () => {
    expect(say('et', 'audit.grant.added', { role: 'teadmata õigus', roleCode: 'other' })).toBe(
      'andis kasutajale Grace failile Plan.pdf ligipääsu (teadmata õigus)',
    )
  })
})
