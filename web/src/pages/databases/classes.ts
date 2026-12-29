// The privacy classes of planned columns (design-system 4.22): the three classes, a column's key and
// its label. Used by ClassChoice.tsx and the dialogs that send the chosen classes.

import type { Schemas } from '../../api/client'
import type { DataClass } from './api'
import { sqlName } from './helpers'

export const DATA_CLASSES: DataClass[] = ['normal', 'personal', 'secret']

export type PlannedColumn = Schemas['PlannedColumn']

/** An unambiguous key of a column: names may hold dots and quotes, so the parts are never joined with a dot. */
export const columnKey = (c: PlannedColumn) => JSON.stringify([c.schema, c.table, c.column])

const rank = (k: DataClass) => DATA_CLASSES.indexOf(k)

/** The class that a dialog starts with: the stricter of the class that applies now and the suggestion
    of the author. So a click without a choice never lowers a class (T-595). */
export function startClass(c: PlannedColumn): DataClass {
  const { suggested_class: suggested, current_class: now } = c
  if (suggested && now) return rank(suggested) > rank(now) ? suggested : now
  return now ?? suggested ?? 'personal'
}

/** "customers.email", or `"a.b".c` when a name needs quotes; the schema shows when it is not `public`. */
export function columnLabel(c: PlannedColumn): string {
  const parts = c.schema === 'public' ? [c.table, c.column] : [c.schema, c.table, c.column]
  return parts.map(sqlName).join('.')
}
