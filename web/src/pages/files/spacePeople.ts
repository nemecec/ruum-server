// The people of a space for the share dialog: reading them, comparing their names, and the marks
// that a name gets when it is shown (guest, letters of more than one alphabet).
import { useCallback, useEffect, useRef, useState } from 'react'
import { client, unwrap, type Schemas } from '../../api/client'
import { t } from '../../i18n'
import { hasHidden, shownName } from '../../ui'

type Member = Schemas['Member']

/**
 * The people of a space (members and guests) by user ID, and the addresses the list shows for them.
 * An address in the list can belong to somebody else by now: the server decides who holds it.
 * `complete` is false when the space has more people than the dialog loads.
 */
export type SpacePeople = { byId: Map<string, Member>; emails: Set<string>; complete: boolean }

async function loadSpacePeople(tenantId: string): Promise<SpacePeople> {
  const byId = new Map<string, Member>()
  const emails = new Set<string>()
  let cursor: string | undefined
  for (let i = 0; i < 20; i++) {
    const page = await unwrap(
      client.GET('/v1/tenants/{tenant_id}/members', { params: { path: { tenant_id: tenantId }, query: cursor ? { cursor } : {} } }),
    )
    for (const m of page.items) {
      byId.set(m.user_id, m)
      if (m.email) emails.add(m.email.toLowerCase()) // i18n-ignore: an email address as a key
    }
    if (!page.next_cursor) return { byId, emails, complete: true }
    cursor = page.next_cursor
  }
  return { byId, emails, complete: false }
}

/** After this time a list is old: `refreshIfOld` reads it again. */
export const PEOPLE_MAX_AGE_MS = 60_000

/**
 * The people of the space, read when the dialog opens and again on demand. `people` keeps the last
 * good answer while a new one loads and when it fails; null before the first one, and for a guest
 * (`enabled` false), who may not list them.
 */
export function useSpacePeople(tenantId: string, enabled: boolean) {
  const [state, setState] = useState<{ tenantId: string; people: SpacePeople; no: number } | null>(null)
  const reads = useRef(0)
  // The last read, also a failed one: so a failure is not tried again with every key.
  const last = useRef<{ tenantId: string; at: number; running: boolean; answer: Promise<SpacePeople | null> } | null>(null)

  /** Reads the list again. Null when it fails. An answer never replaces the one of a later read. */
  const refreshNow = useCallback((): Promise<SpacePeople | null> => {
    if (!enabled) return Promise.resolve(null)
    const no = ++reads.current
    const read = {
      tenantId,
      at: Date.now(),
      running: true,
      answer: loadSpacePeople(tenantId).then(
        (people) => {
          read.running = false
          setState((s) => (s && s.no > no ? s : { tenantId, people, no }))
          return people
        },
        () => {
          read.running = false
          return null
        },
      ) as Promise<SpacePeople | null>,
    }
    last.current = read
    return read.answer
  }, [tenantId, enabled])

  /** As `refreshNow`, but joins a read that runs already: not for what changed after that one began. */
  const refresh = useCallback(
    (): Promise<SpacePeople | null> => (last.current?.running && last.current.tenantId === tenantId ? last.current.answer : refreshNow()),
    [tenantId, refreshNow],
  )

  const refreshIfOld = useCallback(() => {
    if (!last.current || Date.now() - last.current.at >= PEOPLE_MAX_AGE_MS) void refresh()
  }, [refresh])

  useEffect(() => void refresh(), [refresh])

  return { people: enabled && state?.tenantId === tenantId ? state.people : null, refresh, refreshNow, refreshIfOld }
}

/**
 * A name as it reads, to compare names: without letter case, the form of the characters (NFKC),
 * characters that do not show, marks that belong to no letter, and extra spaces. The three blanks of
 * `ui/untrusted/hidden.ts` count as spaces.
 */
export function nameKey(name: string): string {
  const lower = name.normalize('NFKC').toLowerCase() // i18n-ignore: names compared without case, never shown
  return lower
    .normalize('NFKC')
    .replace(/[\s\u2800\u{1D159}\uFFFC]+/gu, ' ')
    .replace(/[\p{Default_Ignorable_Code_Point}\p{Cf}\p{Cc}\p{M}]/gu, '')
    .replace(/ +/g, ' ')
    .trim()
}

/**
 * The people of the space to choose from by name. A person's name comes from the person, so nobody
 * is offered whose name reads like the name of somebody else in the space (the caller too), has
 * characters that do not show, or is an address. Such a person gets the share by a typed address,
 * which the server resolves.
 */
export function choosable(people: Member[], callerId: string): { member: Member; key: string }[] {
  const keyed = people.map((member) => ({ member, key: nameKey(member.display_name) }))
  const count = new Map<string, number>()
  for (const { key } of keyed) count.set(key, (count.get(key) ?? 0) + 1)
  return keyed.filter(
    ({ member, key }) =>
      member.user_id !== callerId && key !== '' && count.get(key) === 1 && !key.includes('@') && !hasHidden(member.display_name, true),
  )
}

/** Letters of an alphabet, and letters that ordinary words never mix with it. For East Asian letters see `eastAsianInLatin`. */
const MIXES = [
  [/\p{Script=Latin}/u, /(?![\p{Script=Latin}\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\p{Script=Bopomofo}\p{Script=Common}\p{Script=Inherited}])\p{L}/u],
  [/\p{Script=Cyrillic}/u, /(?![\p{Script=Cyrillic}\p{Script=Common}\p{Script=Inherited}])\p{L}/u],
  [/\p{Script=Greek}/u, /(?![\p{Script=Greek}\p{Script=Common}\p{Script=Inherited}])\p{L}/u],
] as const

const LATIN = /\p{Script=Latin}/u
const EAST_ASIAN = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\p{Script=Bopomofo}]/u
const HANGUL_PART = /[\u1100-\u11FF\uA960-\uA97F\uD7B0-\uD7FF]/u

/**
 * East Asian names mix whole Latin words in, so their letters are allowed next to Latin ones. But some
 * look like a Latin letter: a Latin word has none between two of its letters, and no single part of a
 * Hangul syllable anywhere (NFKC has joined the parts that make a syllable). It looks at each letter
 * once: a name comes from its person and can be long.
 */
function eastAsianInLatin(word: string): boolean {
  if (!LATIN.test(word)) return false
  if (HANGUL_PART.test(word)) return true
  let latin = false
  let between = false
  for (const letter of word) {
    if (LATIN.test(letter)) {
      if (between) return true
      latin = true
    } else if (latin && EAST_ASIAN.test(letter)) between = true
  }
  return false
}

/**
 * True when one word of a name has letters of more than one alphabet, for example a Cyrillic letter
 * in a Latin word: such a name can look like another one. Names that look alike in one alphabet, or
 * with whole words of another, are not found: that needs the data of Unicode (backlog T-660).
 */
export function mixesAlphabets(name: string): boolean {
  const words = name.normalize('NFKC').split(/[^\p{L}\p{M}]+/u)
  return words.some((w) => MIXES.some(([one, other]) => one.test(w) && other.test(w)) || eastAsianInLatin(w))
}

/**
 * The name of a person as the share dialog shows it everywhere: hidden characters marked, and a
 * guest marked as one, because the role comes from the space and not from the person. A name that
 * mixes alphabets says so, also the name of a guest: two guests must not read the same.
 */
export function personName(name: string, role: Schemas['MemberRole'] | undefined): string {
  const shown = shownName(name)
  const mixed = mixesAlphabets(name)
  if (role === 'guest') return mixed ? t('share.add.guestMixedAlphabets', { name: shown }) : t('share.add.guest', { name: shown })
  return mixed ? t('share.add.mixedAlphabets', { name: shown }) : shown
}

/** The most people of the space that the add form offers for what is typed. */
const CHOICES_MAX = 5

/**
 * The people to offer for `typedText` (a `nameKey`; empty offers nobody). While the text stays the
 * same, a new list of people moves no choice away from the pointer: new people go to the end, and
 * who is no choice any more stays until `take` refuses them.
 */
export function useChoices(people: Member[], callerId: string, typedText: string) {
  const matching = typedText ? choosable(people, callerId).filter((c) => c.key.includes(typedText)).map((c) => c.member) : []
  const fresh = { text: typedText, members: matching.slice(0, CHOICES_MAX) }
  const [kept, setKept] = useState(fresh)
  let shown = kept
  if (kept.text !== typedText) shown = fresh
  else {
    const added = matching.filter((m) => !kept.members.some((k) => k.user_id === m.user_id)).slice(0, CHOICES_MAX - kept.members.length)
    if (added.length > 0) shown = { text: typedText, members: [...kept.members, ...added] }
  }
  if (shown !== kept) setKept(shown)

  /** The person as the newest list has them; null, with the new choices, when they are no choice any more or their shown name changed. */
  function take(m: Member): Member | null {
    const now = matching.find((x) => x.user_id === m.user_id)
    if (now && personName(now.display_name, now.role) === personName(m.display_name, m.role)) return now
    setKept(fresh)
    return null
  }

  return { choices: shown.members, take }
}
