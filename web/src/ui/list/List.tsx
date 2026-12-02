import { useId, type HTMLAttributes, type KeyboardEvent, type LiHTMLAttributes, type ReactNode } from 'react'
import { Button } from '../button/Button'
import { cx } from '../cx'
import { ErrorNote } from '../feedback/Feedback'
import { Icon } from '../icon/Icon'
import { Text } from '../text/Text'
import './list.css'
import { t } from '../../i18n'

type ItemProps = Omit<LiHTMLAttributes<HTMLLIElement>, 'className' | 'style'>

/** A list of rows with dividers (sessions, keys, members, activity). An `ol` with `ordered`. */
export function List({
  ordered,
  children,
  ...rest
}: { ordered?: boolean; children: ReactNode } & Omit<HTMLAttributes<HTMLElement>, 'className' | 'style'>) {
  const As = ordered ? 'ol' : 'ul'
  return (
    <As className="ui-list" {...rest}>
      {children}
    </As>
  )
}

/**
 * One row of a List: its parts side by side, wrapping on a narrow screen. `block` stacks them
 * (a version with its actions under it). `undone`: crossed out (an undone change).
 */
export function ListRow({
  block,
  undone,
  current,
  children,
  ...rest
}: { block?: boolean; undone?: boolean; current?: boolean; children: ReactNode } & ItemProps) {
  return (
    <li
      className={cx('ui-list-row', block && 'ui-list-row-block', undone && 'ui-list-row-undone', current && 'ui-list-row-current')}
      {...rest}
    >
      {children}
    </li>
  )
}

/** The text of a row that is crossed out when the row is undone. */
export function ListRowMain({ children }: { children: ReactNode }) {
  return <span className="ui-list-row-main">{children}</span>
}

/** The muted line of a List when it has no rows ("No app passwords."). */
export function ListEmpty({ children }: { children: ReactNode }) {
  return <li className="ui-list-empty">{children}</li>
}

/** Facts as terms and values (a `dl`): the details of an item, a profile. */
export function Facts({ children }: { children: ReactNode }) {
  return <dl className="ui-facts">{children}</dl>
}

export function Fact({ label, children }: { label: ReactNode; children: ReactNode }) {
  return (
    <>
      <dt>{label}</dt>
      <dd>{children}</dd>
    </>
  )
}

/**
 * A scrolling list of choices with one selection (the folder picker, design-system 4.12.1, rule R4):
 * a radio group. Tab reaches the selected option; the arrow keys, Home and End move between the
 * options; Space selects; Enter opens (an option with `onOpen`).
 */
export function Picker({ label, children }: { label: string; children: ReactNode }) {
  function onKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return
    const options = Array.from(e.currentTarget.querySelectorAll<HTMLElement>('[role="radio"]:not([aria-disabled="true"])'))
    if (options.length === 0) return
    e.preventDefault()
    const at = options.indexOf(document.activeElement as HTMLElement)
    const next =
      e.key === 'Home'
        ? 0
        : e.key === 'End'
          ? options.length - 1
          : e.key === 'ArrowDown'
            ? Math.min(options.length - 1, at + 1)
            : Math.max(0, at < 0 ? 0 : at - 1)
    options[next].focus()
  }
  return (
    <div className="ui-picker" role="radiogroup" aria-label={label} onKeyDown={onKeyDown}>
      {children}
    </div>
  )
}

/**
 * One choice of a Picker: a radio with a check when selected, and an optional separate "Open ›"
 * button. A click or Space selects; a double click, Enter or the button opens. `tabbable`: the
 * option that Tab reaches (the selected one, or the first one).
 */
export function PickerItem({
  icon,
  children,
  badges,
  selected,
  disabled,
  tabbable,
  onSelect,
  onFocus,
  onOpen,
  openText,
  openLabel,
}: {
  icon?: ReactNode
  children: ReactNode
  /** Badges after the name ("has app.yaml"). */
  badges?: ReactNode
  selected: boolean
  disabled?: boolean
  tabbable?: boolean
  onSelect: () => void
  /** The option got the focus (the picker keeps the roving tab stop on it). */
  onFocus?: () => void
  onOpen?: () => void
  /** The visible word of the open button ("Open"). */
  openText?: string
  /** The name of the open button; it starts with `openText` (WCAG 2.5.3). */
  openLabel?: string
}) {
  // The name of the radio is the folder's name; the badges describe it.
  const id = useId()
  return (
    <div className={cx('ui-picker-row', selected && 'ui-picker-row-selected', disabled && 'ui-picker-row-disabled')}>
      <div
        role="radio"
        aria-checked={selected}
        aria-disabled={disabled || undefined}
        aria-labelledby={`${id}-name`}
        aria-describedby={badges ? `${id}-badges` : undefined}
        tabIndex={tabbable && !disabled ? 0 : -1}
        className="ui-picker-item"
        onFocus={onFocus}
        onClick={() => !disabled && onSelect()}
        onDoubleClick={() => !disabled && onOpen?.()}
        onKeyDown={(e) => {
          if (disabled) return
          if (e.key === ' ') {
            e.preventDefault()
            onSelect()
          } else if (e.key === 'Enter' && onOpen) {
            e.preventDefault()
            onOpen()
          }
        }}
      >
        <span className="ui-picker-radio" aria-hidden="true">
          {selected && <Icon name="check" small />}
        </span>
        {icon}
        <span className="ui-picker-name" id={`${id}-name`}>
          {children}
        </span>
        {badges && (
          <span className="ui-picker-badges" id={`${id}-badges`}>
            {badges}
          </span>
        )}
      </div>
      {onOpen && !disabled && (
        <button type="button" className="ui-picker-open" tabIndex={-1} aria-label={openLabel} onClick={onOpen}>
          {openText}
          <span aria-hidden="true">›</span>
        </button>
      )}
    </div>
  )
}

/** A file in a Picker: shown greyed, never a choice (app.yaml in the new-app picker). */
export function PickerFile({ icon, children }: { icon?: ReactNode; children: ReactNode }) {
  return (
    <div className="ui-picker-file">
      {icon}
      <span className="ui-picker-name">{children}</span>
    </div>
  )
}

export function PickerEmpty({ children }: { children: ReactNode }) {
  return <p className="ui-picker-empty">{children}</p>
}

/** "Load more" under a paged list, while the server has more items (`next_cursor`). */
export function LoadMore({
  state,
}: {
  state: { data: { nextCursor: string | null } | undefined; loadMore: () => void; loadingMore: boolean; moreError: unknown }
}) {
  if (!state.data?.nextCursor) return null
  return (
    <div className="ui-load-more">
      <ErrorNote error={state.moreError} />
      <div className="ui-load-more-row">
        <Text as="span" tone="muted" size="sm">
          {t('ui.loadMore.more')}
        </Text>
        <Button disabled={state.loadingMore} busy={state.loadingMore} onClick={state.loadMore}>
          {state.loadingMore ? t('ui.loadMore.loading') : t('ui.loadMore')}
        </Button>
      </div>
    </div>
  )
}
