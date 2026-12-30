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
const HIDDEN_ALL = /[\p{Default_Ignorable_Code_Point}\p{Cf}\p{Cc}\p{Zl}\p{Zp}\p{Zs}\u27E8\u2800\u{1D159}\uFFFC]/gu
const HIDDEN_ONE = /[\p{Default_Ignorable_Code_Point}\p{Cf}\p{Cc}\p{Zl}\p{Zp}\p{Zs}\u27E8\u2800\u{1D159}\uFFFC]/u
const KEEP = new Set([' ', '\n', '\t'])
/** In a name (`strict`), only a single space between other characters stays as it is. */
const KEEP_NAME = new Set([' '])
const MARKER = (c: string) => `\u27E8U+${c.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}\u27E9` // i18n-ignore: Unicode code point hex
/** Spaces a page would collapse or hide in a name: all but the last of a run, a leading or trailing one. */
const LOOSE_SPACE = / (?= )|^ | $/g

/**
 * Untrusted text as it is shown: each hidden character (see `HIDDEN_ALL`) as a visible marker
 * "⟨U+200B⟩", so that two names that differ only in such a character look different and the
 * shown text reads in the order it is stored. A carriage return is marked too: inside a quoted
 * string it is part of the value. For display only: requests send the server's values.
 */
export function revealHidden(text: string, strict = false): string {
  const keep = strict ? KEEP_NAME : KEEP
  const shown = text.replace(HIDDEN_ALL, (c) => (keep.has(c) ? c : MARKER(c)))
  // A name shows in one line of normal text, where tabs, line breaks and runs of spaces collapse:
  // there they are marked too, so `a<TAB>b`, `a  b` and `a b` look different.
  return strict ? shown.replace(LOOSE_SPACE, MARKER) : shown
}

/** True when `revealHidden(text, strict)` would mark something in `text`. */
export function hasHidden(text: string | null | undefined, strict = false): boolean {
  if (!text) return false
  const keep = strict ? KEEP_NAME : KEEP
  return [...text].some((c) => !keep.has(c) && HIDDEN_ONE.test(c)) || (strict && new RegExp(LOOSE_SPACE.source).test(text))
}

/** A name written by an agent, an app or a user, as shown: hidden characters and loose spaces marked. */
export function shownName(name: string): string {
  return revealHidden(name, true)
}
