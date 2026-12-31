import { createContext, useContext, useLayoutEffect, useRef, useState, type DragEventHandler, type MouseEventHandler, type ReactNode, type ThHTMLAttributes, type TdHTMLAttributes } from 'react'
import { cx } from '../cx'
import { VisuallyHidden } from '../text/Text'
import './table.css'

/** The table has little room: it hides the `hideNarrow` columns and shows their facts under the name. */
const Narrow = createContext(false)

/**
 * The room below which a table is narrow, in px: a phone, and also a wider window where the table
 * stands beside the navigation or an open details panel (card UXWALK). A window of 640 px gives a
 * table 606 px.
 */
const NARROW_BELOW = 610

function isNarrow(width: number): boolean {
  // Without a layout (a unit test) the width is 0: then the window decides.
  if (width === 0) return typeof window.matchMedia === 'function' && window.matchMedia('(max-width: 640px)').matches
  return width < NARROW_BELOW
}

/**
 * A data table with a caption (visually hidden unless `showCaption`). When the table is wider than
 * its place (a narrow screen, long words), its wrapper scrolls sideways and becomes a focusable,
 * named region, so keyboard users can scroll it too (WCAG 1.4.10, 2.1.1).
 */
export function Table({ caption, showCaption, children }: { caption: string; showCaption?: boolean; children: ReactNode }) {
  const wrap = useRef<HTMLDivElement>(null)
  const [scrolls, setScrolls] = useState(false)
  const [narrow, setNarrow] = useState(false)
  useLayoutEffect(() => {
    const el = wrap.current
    if (!el) return
    const check = () => {
      setNarrow(isNarrow(el.clientWidth))
      setScrolls(el.scrollWidth > el.clientWidth + 1)
    }
    check()
    if (typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(check)
    ro.observe(el)
    if (el.firstElementChild) ro.observe(el.firstElementChild)
    return () => ro.disconnect()
  }, [])
  return (
    <div
      ref={wrap}
      className={cx('ui-table-wrap', narrow && 'ui-table-narrow')}
      tabIndex={scrolls ? 0 : undefined}
      role={scrolls ? 'region' : undefined}
      aria-label={scrolls ? caption : undefined}
    >
      <table className="ui-table">
        {showCaption ? (
          <caption className="ui-table-caption">{caption}</caption>
        ) : (
          <caption>
            <VisuallyHidden>{caption}</VisuallyHidden>
          </caption>
        )}
        <Narrow.Provider value={narrow}>{children}</Narrow.Provider>
      </table>
    </div>
  )
}

export function THead({ children }: { children: ReactNode }) {
  return <thead>{children}</thead>
}

export function TBody({ children }: { children: ReactNode }) {
  return <tbody>{children}</tbody>
}

/**
 * A row. `selected`: the selected row background. `dropTarget`: the dashed outline while files are
 * dragged over a folder row.
 */
export function Tr(props: {
  selected?: boolean
  dropTarget?: boolean
  /** Greyed: an item that is not live, such as an app in the trash (card UI-3). */
  muted?: boolean
  children: ReactNode
  onDragOver?: DragEventHandler
  onDrop?: DragEventHandler
  /** A right click on the row: its row menu at the pointer (card UI-3). */
  onContextMenu?: MouseEventHandler
}) {
  const { selected, dropTarget, muted, ...rest } = props
  return <tr className={cx(selected && 'ui-row-selected', dropTarget && 'ui-row-drop', muted && 'ui-row-muted') || undefined} {...rest} />
}

type CellOptions = {
  /** Hidden where the table is narrow, as on the phone (the column is extra there). */
  hideNarrow?: boolean
  /** Numbers: right aligned, tabular figures. */
  numeric?: boolean
  /** The checkbox column. */
  check?: boolean
  /** The row's buttons, at the end. */
  actions?: boolean
  /** A name from a person (a space, a person, a folder): a long one wraps and does not widen the table. */
  name?: boolean
}

function cellClass({ hideNarrow, numeric, check, actions, name }: CellOptions) {
  return (
    cx(hideNarrow && 'ui-hide-narrow', numeric && 'ui-cell-numeric', check && 'ui-cell-check', actions && 'ui-cell-actions', name && 'ui-cell-name') ||
    undefined
  )
}

export function Th({
  hideNarrow,
  numeric,
  check,
  actions,
  ...rest
}: Omit<CellOptions, 'name'> & Omit<ThHTMLAttributes<HTMLTableCellElement>, 'className' | 'style'>) {
  return <th className={cellClass({ hideNarrow, numeric, check, actions })} {...rest} />
}

export function Td({
  hideNarrow,
  numeric,
  check,
  actions,
  name,
  ...rest
}: CellOptions & Omit<TdHTMLAttributes<HTMLTableCellElement>, 'className' | 'style'>) {
  return <td className={cellClass({ hideNarrow, numeric, check, actions, name })} {...rest} />
}

/** A column header that sorts (`aria-sort` on the header, the arrow is decorative). */
export function SortHeader(props: {
  label: string
  /** The sort of this column: none, or the direction. */
  sort: 'none' | 'ascending' | 'descending'
  onSort: () => void
  hideNarrow?: boolean
}) {
  return (
    <th scope="col" className={props.hideNarrow ? 'ui-hide-narrow' : undefined} aria-sort={props.sort}>
      <button type="button" className="ui-sort" onClick={props.onSort}>
        {props.label}
        <span aria-hidden="true">{props.sort === 'ascending' ? ' ↑' : props.sort === 'descending' ? ' ↓' : ''}</span>
      </button>
    </th>
  )
}

/**
 * The name cell of a file row: the kind icon and the name (a link or a button). `meta` is a second
 * line that shows only in a narrow table (the phone), where the other columns are hidden (who changed it, when).
 */
export function NameCell({ icon, children, meta }: { icon: ReactNode; children: ReactNode; meta?: ReactNode }) {
  return (
    <span className="ui-name-cell">
      {icon}
      <span className="ui-name-cell-text">
        {children}
        {meta && <span className="ui-cell-meta">{meta}</span>}
      </span>
    </span>
  )
}

/** A line under the main text of a cell that shows only in a narrow table (the hidden columns' facts). */
export function NarrowMeta({ children }: { children: ReactNode }) {
  return <span className="ui-cell-meta">{children}</span>
}

/**
 * A second line of a row that shows only in a narrow table (the phone, P-153): the facts and buttons of the columns
 * that are hidden there (`hideNarrow`), side by side, wrapping as needed. The copy of a control in
 * such a column goes into `WideOnly`. Put this line in the row's first
 * cell; give that cell an `aria-labelledby` without this line, so the row header keeps a short name.
 */
export function NarrowLine({ children }: { children: ReactNode }) {
  // Rendered only in a narrow table, and the column's copy only in a wide one (`WideOnly`): one name,
  // one control, also where no style sheet applies.
  return useContext(Narrow) ? <div className="ui-narrow-line">{children}</div> : null
}

/**
 * A control that is in the page only where the table is wide: a button whose action is also in the
 * row menu, or the column's copy of a control that a narrow table shows in its `NarrowLine`.
 */
export function WideOnly({ children }: { children: ReactNode }) {
  return useContext(Narrow) ? null : <>{children}</>
}
