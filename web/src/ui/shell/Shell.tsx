import {
  createElement,
  useEffect,
  useId,
  useRef,
  useState,
  useSyncExternalStore,
  type DragEventHandler,
  type FormEventHandler,
  type ReactNode,
} from 'react'
import { Link, NavLink, useMatch } from 'react-router'
import { Button, IconButton } from '../button/Button'
import { cx } from '../cx'
import { VisuallyHidden } from '../text/Text'
import { NOTICE_MS, useDocumentHidden } from '../toast/timing'
import { focusables, useKeepFocus } from './keepFocus'
import { wordmark, type BrandShape } from '../../design/generated/brand'
import './shell.css'
import { t } from '../../i18n'

// The app shell (design-system 4.1): the top bar, the rail (a menu on the phone), the main region,
// and the layout parts of pages: the split view with the details panel, the selection bar, the drop
// zone and the floating upload panel.

/** "Skip to content": the first focusable element of every page. */
export function SkipLink({ target = 'main' }: { target?: string }) {
  return (
    <a className="ui-skip" href={`#${target}`}>
      {t('ui.skip')}
    </a>
  )
}

/** The top bar: the wordmark, the space switcher, the search and the menu toggle on the phone. */
export function TopBar({ children }: { children: ReactNode }) {
  return (
    <header className="ui-topbar">
      <div className="ui-topbar-row">{children}</div>
    </header>
  )
}

/**
 * The wordmark "Ruum": a link to Files, or plain text where there is no Files (a share link). The
 * brand is not translated. `label` names the link by where it goes ("Ruum, files"), so it is never
 * read as the same word as a label next to it.
 */
export function Brand({ to, label, children }: { to?: string; label?: string; children: ReactNode }) {
  // The theme's wordmark (design 12.6) is drawn; the name stays as text for screen readers.
  const content = wordmark ? (
    <>
      <Wordmark />
      <VisuallyHidden>{children}</VisuallyHidden>
    </>
  ) : (
    children
  )
  if (!to) return <span className="ui-brand">{content}</span>
  return (
    <NavLink to={to} className="ui-brand" aria-label={label}>
      {content}
    </NavLink>
  )
}

/** One shape of the wordmark (plain SVG shapes; check-theme.mjs allows nothing else). */
function shape(node: BrandShape, key: number): ReactNode {
  return createElement(node.tag, { key, ...node.props }, ...node.children.map(shape))
}

/** The theme's wordmark, coloured by the colour tokens, so it follows light and dark. Decorative. */
function Wordmark() {
  if (!wordmark) return null
  return (
    <svg className="ui-wordmark" {...wordmark.props} aria-hidden="true" focusable="false">
      {wordmark.children.map(shape)}
    </svg>
  )
}

/** A place in the top bar that takes the free width (the space switcher). */
export function TopBarItem({ children, grow }: { children: ReactNode; grow?: boolean }) {
  return <div className={cx('ui-topbar-item', grow && 'ui-topbar-item-grow')}>{children}</div>
}

/** The search form of the top bar (`role="search"`). */
export function SearchForm(props: {
  id: string
  label: string
  name: string
  defaultValue: string
  onSubmit: FormEventHandler<HTMLFormElement>
}) {
  return (
    <form role="search" aria-label={props.label} className="ui-search" onSubmit={props.onSubmit}>
      <label htmlFor={props.id}>
        <VisuallyHidden>{props.label}</VisuallyHidden>
      </label>
      <input
        key={props.defaultValue}
        id={props.id}
        name={props.name}
        type="search"
        className="ui-search-input"
        placeholder={props.label}
        defaultValue={props.defaultValue}
      />
    </form>
  )
}

/** The "Menu" button that shows the navigation on the phone. Hidden on wider screens. */
export function MenuToggle({ open, controls, onToggle }: { open: boolean; controls: string; onToggle: () => void }) {
  return (
    <span className="ui-menu-toggle">
      <Button icon="menu" aria-expanded={open} aria-controls={controls} onClick={onToggle}>
        {t('ui.menu')}
      </Button>
    </span>
  )
}

/** Below the top bar: the rail and the main region side by side (stacked on the phone). */
export function AppBody({ children }: { children: ReactNode }) {
  return <div className="ui-app-body">{children}</div>
}

/** The main navigation: a rail on the left; on the phone it shows only when the menu is open. */
export function NavRail({ id, label, open, children }: { id: string; label: string; open: boolean; children: ReactNode }) {
  return (
    <nav id={id} aria-label={label} className={cx('ui-rail', open && 'ui-rail-open')}>
      {children}
    </nav>
  )
}

/** A group of navigation items; `end` sits at the bottom of the rail (the account). */
export function NavList({ end, children }: { end?: boolean; children: ReactNode }) {
  return <ul className={cx('ui-nav-list', end && 'ui-nav-list-end')}>{children}</ul>
}

/**
 * A navigation link; the current page has `aria-current="page"` and the selected look. It is the
 * current one when the address is `to` or below it, or when the page says so (`current`).
 */
export function NavItem({ to, current, onClick, children }: { to: string; current?: boolean; onClick?: () => void; children: ReactNode }) {
  const under = useMatch({ path: to, end: false }) !== null
  return (
    <li>
      <Link to={to} className="ui-nav-item" aria-current={under || current ? 'page' : undefined} onClick={onClick}>
        {children}
      </Link>
    </li>
  )
}

/** A button in the navigation (Sign out). */
export function NavButton({ onClick, children }: { onClick: () => void; children: ReactNode }) {
  return (
    <li>
      <button type="button" className="ui-nav-item" onClick={onClick}>
        {children}
      </button>
    </li>
  )
}

/**
 * The main region; the new page moves focus here (`tabIndex=-1`). A control that goes away with its
 * own action gives the focus to the one that took its place (`useKeepFocus`).
 */
export function AppMain({ id = 'main', children }: { id?: string; children: ReactNode }) {
  const ref = useRef<HTMLElement>(null)
  useKeepFocus(ref)
  return (
    <main ref={ref} id={id} className="ui-main" tabIndex={-1}>
      {children}
    </main>
  )
}

/** The width under which the layout is the phone layout (the CSS uses the same 640 px). */
export const NARROW_QUERY = '(max-width: 640px)'

function subscribeNarrow(onChange: () => void) {
  if (typeof window === 'undefined' || !window.matchMedia) return () => {}
  const q = window.matchMedia(NARROW_QUERY)
  q.addEventListener?.('change', onChange)
  return () => q.removeEventListener?.('change', onChange)
}

/** True on the phone layout. */
export function useNarrow(): boolean {
  return useSyncExternalStore(
    subscribeNarrow,
    () => (typeof window !== 'undefined' && window.matchMedia ? window.matchMedia(NARROW_QUERY).matches : false),
    () => false,
  )
}

/**
 * A list and the details of one item beside it (design-system 4.7). On the phone the details
 * panel is a modal sheet over the list: the list is `inert` while the sheet is open, so the focus
 * never goes under the sheet (WCAG 2.4.11), and Escape closes it (`onCloseAside`). When the panel
 * closes, the focus goes back to the control of the list that had it last (it opened the panel), else
 * to the name of the same row (a table made narrow by the panel drops its "Details" button), and to
 * the main area when the row is gone or the page opened with the panel.
 */
export function SplitView({
  children,
  aside,
  asideLabel,
  onCloseAside,
}: {
  children: ReactNode
  aside?: ReactNode
  asideLabel: string
  onCloseAside?: () => void
}) {
  const narrow = useNarrow()
  const open = Boolean(aside)
  // Remembered all the time, not when the panel opens: the content of the panel takes the focus in its
  // own effect, before the effect below runs.
  const opener = useRef<{ el: HTMLElement; row: Element | null } | null>(null)
  function rememberOpener(target: EventTarget) {
    const el = target instanceof Element ? target.closest<HTMLElement>('a[href], button, input, select, textarea') : null
    // A dialog of the page is gone when it closes; it is not a place in the list.
    if (el && !el.closest('dialog')) opener.current = { el, row: el.closest('tr, li') }
  }

  useEffect(() => {
    if (!open) return
    return () => {
      // Only when the focus was in the panel or got lost with it.
      const active = document.activeElement
      if (active && active !== document.body && active.isConnected) return
      const { el, row } = opener.current ?? {}
      const inRow = row?.isConnected ? focusables(row) : []
      const back = el?.isConnected ? el : (inRow.find((c) => c.closest('th')) ?? inRow.at(-1))
      back?.focus()
      if (!back || document.activeElement !== back) document.querySelector<HTMLElement>('main')?.focus({ preventScroll: true })
    }
  }, [open])

  return (
    <div className={cx('ui-split', open && 'ui-split-with-aside', open && narrow && 'ui-split-modal')}>
      <div
        className="ui-split-main"
        inert={open && narrow ? true : undefined}
        onFocusCapture={(e) => rememberOpener(e.target)}
        // Safari does not focus a button on a click.
        onClickCapture={(e) => rememberOpener(e.target)}
      >
        {children}
      </div>
      {aside && (
        <aside
          className="ui-split-aside"
          aria-label={asideLabel}
          role={narrow ? 'dialog' : undefined}
          aria-modal={narrow ? true : undefined}
          onKeyDown={(e) => {
            if (e.key === 'Escape' && onCloseAside) {
              e.stopPropagation()
              onCloseAside()
            }
          }}
        >
          {aside}
        </aside>
      )}
    </div>
  )
}

/** The bar over a list while items are selected: the count and the bulk actions. */
export function SelectionBar({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="ui-selection-bar" role="region" aria-label={label}>
      {children}
    </div>
  )
}

/**
 * The drop zone (design-system 4.6): while files are dragged over a folder the person can change,
 * a dashed edge and "Drop to upload to *folder*". A visual aid only: "Upload" is the accessible way.
 */
export function DropZone(props: {
  active: boolean
  hint: string
  /**
   * Shows the hint while something inside the zone is the target (a folder row, card UI-3): the
   * zone itself is not highlighted then, the hint names the row's folder.
   */
  hintOnly?: boolean
  children: ReactNode
  onDragOver?: DragEventHandler
  onDragLeave?: DragEventHandler
  onDrop?: DragEventHandler
}) {
  const { active, hint, hintOnly, children, ...handlers } = props
  return (
    <div className={cx('ui-drop-zone', active && 'ui-drop-zone-active')} {...handlers}>
      {/* Floats above the page, so the list does not move under the pointer while it drags. */}
      {(active || hintOnly) && (
        <p className="ui-drop-hint" aria-hidden="true">
          {hint}
        </p>
      )}
      {children}
    </div>
  )
}

/**
 * A panel fixed at the bottom right (design-system 4.5, the upload panel): a header with a live
 * title and its buttons, and a body that folds.
 */
export function FloatingPanel(props: {
  label: string
  title: ReactNode
  open: boolean
  /** The chevron toggle of the body, with `aria-expanded` (rule R6: never "+" and "−"). */
  toggle?: { onToggle: () => void; showLabel: string; hideLabel: string }
  /** The close X, with its accessible name. */
  close?: { label: string; onClose: () => void }
  /** More controls of the header, before the toggle. */
  actions?: ReactNode
  /**
   * Closes the panel by itself after `ms` (rule R6: a status panel 5 s after its last success). The
   * timer waits while the pointer is over the panel, the focus is in it or the tab is hidden, and
   * then starts again in full.
   */
  autoClose?: { ms?: number; onClose: () => void } | null
  /** What screen readers hear: a polite live region inside the panel, throttled by the caller. */
  announce?: string
  children: ReactNode
}) {
  const bodyId = useId()
  const [hover, setHover] = useState(false)
  const [focus, setFocus] = useState(false)
  const hidden = useDocumentHidden()
  const auto = props.autoClose
  const paused = hover || focus || hidden
  const onAuto = useRef(auto?.onClose)
  useEffect(() => {
    onAuto.current = auto?.onClose
  })
  const ms = auto ? (auto.ms ?? NOTICE_MS.panelDone) : null
  // A focused button that leaves the panel (a row's "Try again" when the row waits again) takes
  // the focus with it, and not every browser sends a blur event then: watch the panel's content.
  const section = useRef<HTMLElement>(null)
  useEffect(() => {
    const el = section.current
    if (!focus || !el) return
    const watch = new MutationObserver(() => {
      if (!el.contains(document.activeElement)) setFocus(false)
    })
    watch.observe(el, { childList: true, subtree: true })
    return () => watch.disconnect()
  }, [focus])
  // The same for the pointer: when the element under it goes away (a row's Cancel button or
  // progress bar when its upload ends), React sends no mouseleave when the pointer then leaves
  // the panel, and the panel waited for ever (bug of 2026-12-04). So while the pointer counts as
  // over the panel, each move on the page checks it, and leaving the window ends it.
  useEffect(() => {
    const el = section.current
    if (!hover || !el) return
    const move = (e: MouseEvent) => {
      if (!(e.target instanceof globalThis.Node) || !el.contains(e.target)) setHover(false)
    }
    const out = (e: MouseEvent) => {
      if (e.relatedTarget === null) setHover(false)
    }
    document.addEventListener('mousemove', move, true)
    document.addEventListener('mouseout', out, true)
    return () => {
      document.removeEventListener('mousemove', move, true)
      document.removeEventListener('mouseout', out, true)
    }
  }, [hover])
  useEffect(() => {
    if (ms === null || paused) return
    const timer = setTimeout(() => onAuto.current?.(), ms)
    return () => clearTimeout(timer)
  }, [ms, paused])
  return (
    <section
      ref={section}
      className="ui-floating-panel"
      aria-label={props.label}
      onMouseEnter={() => setHover(true)}
      onMouseLeave={() => setHover(false)}
      onFocus={(e) => setFocus(e.target.matches(':focus-visible'))}
      onPointerDown={() => setFocus(false)}
      onKeyUp={(e) => setFocus(e.target instanceof HTMLElement && e.target.matches(':focus-visible'))}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as globalThis.Node | null)) setFocus(false)
      }}
    >
      <div className="ui-floating-head">
        <h2>{props.title}</h2>
        <div className="ui-floating-controls">
          {props.actions}
          {props.toggle && (
            <IconButton
              icon={props.open ? 'chevronDown' : 'chevronUp'}
              aria-expanded={props.open}
              aria-controls={bodyId}
              label={props.open ? props.toggle.hideLabel : props.toggle.showLabel}
              onClick={props.toggle.onToggle}
            />
          )}
          {props.close && <IconButton icon="close" label={props.close.label} onClick={props.close.onClose} />}
        </div>
      </div>
      <VisuallyHidden role="status" aria-live="polite">
        {props.announce}
      </VisuallyHidden>
      <div className="ui-floating-body" id={bodyId} hidden={!props.open}>
        {props.children}
      </div>
    </section>
  )
}
