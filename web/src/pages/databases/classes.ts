// The privacy classes of planned columns (design-system 4.22): the three classes, a column's key and
// its label. Used by ClassChoice.tsx and the dialogs that send the chosen classes.

import type { Schemas } from '../../api/client'
import type { DataClass } from './api'
import { sqlName } from './helpers'

export const DATA_CLASSES: DataClass[] = ['normal', 'personal', 'secret']

export type PlannedColumn = Schemas['PlannedColumn']

/** An unambiguous key of a column: names may hold dots and quotes, so the parts are never joined with a dot. */
export const columnKey = (c: PlannedColumn) => JSON.stringify([c.schema, c.table, c.column])

/** "customers.email", or `"a.b".c` when a name needs quotes; the schema shows when it is not `public`. */
export function columnLabel(c: PlannedColumn): string {
  const parts = c.schema === 'public' ? [c.table, c.column] : [c.schema, c.table, c.column]
  return parts.map(sqlName).join('.')
}
