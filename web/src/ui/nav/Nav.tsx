import { useLayoutEffect, useRef, type ReactNode } from 'react'
import { NavLink, useLocation } from 'react-router'
import './nav.css'
import { t } from '../../i18n'

/**
 * Breadcrumbs (design-system 4.3): a `nav` with an ordered list; the separators are CSS, not text.
 * The last crumb is the current place, with `aria-current`.
 */
export function Breadcrumbs({ label, hidden, children }: { label?: string; hidden?: boolean; children: ReactNode }) {
  return (
    <nav aria-label={label ?? t('ui.breadcrumbs')} className="ui-breadcrumbs" hidden={hidden}>
      <ol>{children}</ol>
    </nav>
  )
}

export function Crumb({ children }: { children: ReactNode }) {
  return <li>{children}</li>
}

/** The current crumb: plain text with `aria-current` (`page`, or `location` inside a picker). */
export function CurrentCrumb({ children, current = 'page' }: { children: ReactNode; current?: 'page' | 'location' }) {
  return (
    <li>
      <span aria-current={current}>{children}</span>
    </li>
  )
}

/**
 * Sub-pages as tabs of links (Space settings). The active one has `aria-current="page"`. Where the
 * tabs do not fit (a phone), the strip scrolls sideways, and the active tab is in view on load.
 */
export function Tabs({ label, items }: { label: string; items: { to: string; label: string; end?: boolean }[] }) {
  const strip = useRef<HTMLUListElement>(null)
  const { pathname } = useLocation()
  useLayoutEffect(() => {
    const ul = strip.current
    if (!ul) return
    const show = () => {
      const active = ul.querySelector('[aria-current=page]')
      if (!active) return
      const box = ul.getBoundingClientRect()
      const tab = active.getBoundingClientRect()
      if (tab.right > box.right) ul.scrollLeft += Math.ceil(tab.right - box.right)
      else if (tab.left < box.left) ul.scrollLeft -= Math.ceil(box.left - tab.left)
    }
    show()
    // The tabs get wider when the font loads and when a count comes ("Issues (2)").
    if (typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(show)
    for (const li of Array.from(ul.children)) ro.observe(li)
    return () => ro.disconnect()
  }, [pathname])
  return (
    <nav aria-label={label} className="ui-tabs">
      <ul ref={strip}>
        {items.map((i) => (
          <li key={i.to}>
            <NavLink to={i.to} end={i.end}>
              {i.label}
            </NavLink>
          </li>
        ))}
      </ul>
    </nav>
  )
}
