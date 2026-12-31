import { describe, expect, it } from 'vitest'
import { mixesAlphabets } from './spacePeople'

describe('names that mix alphabets in a word', () => {
  it.each(['Grace \u041dopper', '\u0410da', '\u041dadja Petrova', 'Gr\u03b1ce', '\u0410\u03bd\u03bd\u0430', 'Jean-\u0420ierre', 'A\u3163ice', '\u3163an', 'Pau\uffdc', 'Wi\u30ceson', 'A\u4e00da'])('finds %s', (name) => {
    expect(mixesAlphabets(name)).toBe(true)
  })

  it.each([
    'Grace Hopper',
    'J\u00fcri \u00d5un\u00fc',
    'Zo\u0065\u0308 O\u2019Neil',
    '\u041d\u0430\u0434\u044f Petrova',
    'Petrova-\u041d\u0430\u0434\u044f',
    '\u0391\u03bd\u03bd\u03b1',
    '\u5c71\u7530T\u30b7\u30e3\u30c4',
    '\u30a2\u30a4\u30c9\u30ebDJ',
    '\ud64d\uae38\ub3d9A',
    '\u1112\u1169\u11bcA',
    '\uae40 Hopper',
    'Ka\u02bbiulani',
    '\uff27race',
    '\u0646\u0648\u0631 Hopper',
    'Ada 2',
    '',
  ])('does not find %s', (name) => {
    expect(mixesAlphabets(name)).toBe(false)
  })

  it('looks at each letter of a long name once', () => {
    const start = performance.now()
    expect(mixesAlphabets('A' + '\u4e00'.repeat(100_000))).toBe(false)
    expect(mixesAlphabets('a'.repeat(100_000))).toBe(false)
    // One pass takes some tens of milliseconds; a search from each letter took minutes.
    expect(performance.now() - start).toBeLessThan(5_000)
  })
})
