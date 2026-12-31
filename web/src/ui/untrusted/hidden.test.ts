import { describe, expect, it } from 'vitest'
import { hasHidden, revealHidden, shownName } from './hidden'

const same = (name: string) => {
  expect(shownName(name)).toBe(name)
  expect(hasHidden(name, true)).toBe(false)
}

describe('names as they are shown', () => {
  it('keeps names of right-to-left scripts as they are', () => {
    same('\u05E9\u05DC\u05D5\u05DD \u05E2\u05D5\u05DC\u05DD')
    same('\u0645\u0631\u062D\u0628\u0627.pdf')
  })

  it('keeps U+200C where it changes the shape of a Persian word, and marks it elsewhere', () => {
    same('\u0645\u06CC\u200C\u062E\u0648\u0627\u0647\u0645')
    // After a letter that never joins to the next one it changes nothing.
    expect(shownName('\u0627\u200C\u0628')).toBe('\u0627⟨U+200C⟩\u0628')
    expect(shownName('a\u200Cb')).toBe('a⟨U+200C⟩b')
    expect(shownName('\u0645\u200C')).toBe('\u0645⟨U+200C⟩')
    expect(shownName('\u0645\u200C\u200C\u062E')).toBe('\u0645⟨U+200C⟩⟨U+200C⟩\u062E')
  })

  it('keeps whole emoji, and marks the same characters outside of one', () => {
    same('Family \u{1F468}\u200D\u{1F469}\u200D\u{1F467}')
    same('Love \u2764\uFE0F')
    same('\u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}')
    expect(shownName('a\u200Db')).toBe('a⟨U+200D⟩b')
    expect(shownName('a\uFE0F')).toBe('a⟨U+FE0F⟩')
    expect(shownName('\u{1F468}\u200D')).toBe('\u{1F468}⟨U+200D⟩')
    expect(shownName('\u{1F468}\u{E0067}')).toBe('\u{1F468}⟨U+E0067⟩')
  })

  it('marks direction and hidden characters, loose spaces and a written marker', () => {
    expect(shownName('report\u202Efdp.exe')).toBe('report⟨U+202E⟩fdp.exe')
    expect(shownName('a\u2067b\u2069\u200F')).toBe('a⟨U+2067⟩b⟨U+2069⟩⟨U+200F⟩')
    expect(shownName('\u0645\u200F\u062E')).toBe('\u0645⟨U+200F⟩\u062E')
    expect(shownName('a  b ')).toBe('a⟨U+0020⟩ b⟨U+0020⟩')
    expect(shownName('⟨U+200B⟩')).toBe('⟨U+27E8⟩U+200B⟩')
    expect(revealHidden('a  b\n')).toBe('a  b\n')
    for (const s of ['report\u202Efdp', 'a\u200Db', 'a  b']) expect(hasHidden(s, true)).toBe(true)
  })
})
