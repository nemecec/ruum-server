// Hidden-character visibility for untrusted text (cards U-2a, U2A-3, S-106, WEB-7): agent names,
// person names, SQL statements, reasons, and names from an app's app.yaml or migrations.

/**
 * Characters that change how text reads without being seen (Trojan Source, review U-2a): format
 * and direction controls (U+202A..U+202E, U+2066..U+2069, U+200E/F), zero-width characters and
 * the other default-ignorable characters (fillers, variation selectors), control characters,
 * separators, and spaces other than U+0020. Also three characters that Unicode does not count to
 * these and that show as nothing or as a gap: U+2800 (Braille blank), U+1D159 (null note head) and
 * U+FFFC (object replacement).
 * U+27E8, the bracket of the marker below, is in the list so that untrusted text cannot fake a
 * marker.
 */
const HIDDEN = '[\\p{Default_Ignorable_Code_Point}\\p{Cf}\\p{Cc}\\p{Zl}\\p{Zp}\\p{Zs}\\u27E8\\u2800\\u{1D159}\\uFFFC]'

/**
 * Ordinary writing that needs a character of `HIDDEN`, so that normal names stay readable:
 * - an emoji that Unicode recommends (`RGI_Emoji`): a joined one, one with a skin tone or a
 *   variation selector. The same characters anywhere else are marked;
 * - U+200C between two Arabic-script letters that would join without it (Persian, Urdu), where it
 *   changes the shape of the word. Anywhere else it does not show, and is marked.
 * The letters of right-to-left scripts are not in `HIDDEN` at all.
 */
const JOINS_NEXT = '\\u0626\\u0628\\u062A-\\u062E\\u0633-\\u063A\\u0641-\\u0647\\u0649\\u064A\\u0679\\u067E\\u0686\\u06A9\\u06AF\\u06BE\\u06C1\\u06CC'
const JOINS_BEFORE = `${JOINS_NEXT}\\u0622-\\u0625\\u0627\\u0629\\u062F-\\u0632\\u0648\\u0671\\u0688\\u0691\\u0698\\u06BA\\u06D2\\u06D5`
const NON_JOINER = `(?<=[${JOINS_NEXT}])\\u200C(?=[${JOINS_BEFORE}])`

/** Finds what stays (`keep`) and what is marked. A browser without the `v` flag marks the emoji too. */
const SHOWN = (() => {
  try {
    return new RegExp(`(?<keep>\\p{RGI_Emoji}|${NON_JOINER})|${HIDDEN}`, 'gv')
  } catch {
    return new RegExp(`(?<keep>(?!))|${HIDDEN}`, 'gu')
  }
})()
const KEEP = new Set([' ', '\n', '\t'])
/** In a name (`strict`), only a single space between other characters stays as it is. */
const KEEP_NAME = new Set([' '])
const MARKER = (c: string) => `\u27E8U+${c.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}\u27E9` // i18n-ignore: Unicode code point hex
/** Spaces a page would collapse or hide in a name: all but the last of a run, a leading or trailing one. */
const LOOSE_SPACE = / (?= )|^ | $/g

/**
 * Untrusted text as it is shown: each hidden character (see `HIDDEN`) as a visible marker
 * "⟨U+200B⟩", so that two names that differ only in such a character look different and the
 * shown text reads in the order it is stored. A carriage return is marked too: inside a quoted
 * string it is part of the value. For display only: requests send the server's values.
 */
export function revealHidden(text: string, strict = false): string {
  const keep = strict ? KEEP_NAME : KEEP
  const shown = text.replace(SHOWN, (c, kept?: string) => (kept !== undefined || keep.has(c) ? c : MARKER(c)))
  // A name shows in one line of normal text, where tabs, line breaks and runs of spaces collapse:
  // there they are marked too, so `a<TAB>b`, `a  b` and `a b` look different.
  return strict ? shown.replace(LOOSE_SPACE, MARKER) : shown
}

/** True when `revealHidden(text, strict)` would mark something in `text`. */
export function hasHidden(text: string | null | undefined, strict = false): boolean {
  return Boolean(text) && revealHidden(text!, strict) !== text
}

/**
 * A name written by an agent, an app or a user, as shown: hidden characters and loose spaces marked.
 * Call it once, where the name goes on the screen (a marker's own bracket is marked too), and never
 * on a value that goes back to the server.
 */
export function shownName(name: string): string {
  return revealHidden(name, true)
}
