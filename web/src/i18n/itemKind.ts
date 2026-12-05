// The kind of the items a message is about (card ET-KIND, the person's decision of 2026-12-05):
// a message names it when the screen knows it ("3 files", et "3 faili"; "2 folders", et
// "2 kausta"), and says "item" (et "fail või kaust") only for a mix or an unknown kind. The
// messages take it as the select argument `itemKind`, as the access lines of the activity log
// (audit.grant.*) do.

/** The value of the `itemKind` select of a message. */
export type ItemKind = 'file' | 'folder' | 'other'

/**
 * The kind of a group of items: `file` when all are files, `folder` when all are folders, and
 * `other` for a mix, an empty group, or any other kind of node (a link, an app, a database).
 */
export function itemKindOf(items: readonly { kind: string }[]): ItemKind {
  if (items.length === 0) return 'other'
  if (items.every((n) => n.kind === 'file')) return 'file'
  if (items.every((n) => n.kind === 'folder')) return 'folder'
  return 'other'
}
