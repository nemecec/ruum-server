import { useEffect, type RefObject } from 'react'

const FOCUSABLE = 'a[href], button:not([disabled]), input:not([disabled]):not([type=hidden]), select:not([disabled]), textarea:not([disabled]), summary'

/** The controls in `root` that a person can reach now. */
export function focusables(root: Element): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
    (el) => !el.closest('[inert]') && (el.checkVisibility?.({ visibilityProperty: true }) ?? true),
  )
}

/** What had the focus last: the element, its ancestors up to the region, and the controls before it. */
interface Last {
  el: Element
  ancestors: Element[]
  before: HTMLElement[]
}

function remember(region: Element, el: Element): Last {
  const ancestors: Element[] = []
  for (let up = el.parentElement; up && up !== region; up = up.parentElement) ancestors.push(up)
  const all = focusables(region)
  return { el, ancestors, before: all.slice(0, Math.max(all.indexOf(el as HTMLElement), 0)) }
}

/** The control that took the place of the removed one: the next in the nearest part that is still there. */
function successor(last: Last): HTMLElement | undefined {
  for (const part of last.ancestors) {
    if (!part.isConnected) continue
    const all = focusables(part)
    if (!all.length) continue
    // A control that is disabled or hidden now is not a place to count from.
    const before = last.before.filter((el) => all.includes(el)).at(-1)
    return all[before ? all.indexOf(before) + 1 : 0] ?? all.at(-1)
  }
  return undefined
}

/**
 * Keeps the focus in the region when the focused control goes away with its own action: a row that
 * is restored, a tag that is removed, "Change" that opens a form in its place (WCAG 2.4.3). The
 * browser then drops the focus to the document, and a keyboard or screen reader starts at the top
 * again. The focus goes to the control that took its place, else to the region. A place that a
 * component chose itself always wins: this one acts only when nothing has the focus.
 *
 * It waits while Enter or Space is down: a held Enter repeats the click, so it would also act on the
 * next row. A row action without a dialog must still be one that can be undone (design-system 4.0).
 */
export function useKeepFocus(region: RefObject<HTMLElement | null>) {
  useEffect(() => {
    const root = region.current
    if (!root) return
    let last: Last | null = null
    let timer: ReturnType<typeof setTimeout> | undefined
    /** Enter or Space is down. */
    let held = false

    const onFocus = (e: FocusEvent) => {
      const el = e.target
      // The focus is somewhere, so nothing is lost. In the region it is the new place to keep.
      last = el instanceof Element && el !== root && root.contains(el) ? remember(root, el) : null
    }
    const onPointer = (e: PointerEvent) => {
      // A press beside the control gives the focus up on purpose.
      if (last && e.target instanceof Node && !last.el.contains(e.target)) last = null
    }
    const check = () => {
      if (!last || last.el.isConnected || timer || held) return
      // After the effects of the page, which may choose a better place.
      timer = setTimeout(() => {
        timer = undefined
        if (held) return
        const lost = last
        const active = document.activeElement
        if (!lost || lost.el.isConnected || (active && active !== document.body)) return
        last = null
        const next = successor(lost)
        if (next) next.focus()
        else root.focus({ preventScroll: true })
      }, 50)
    }
    const release = () => {
      if (!held) return
      held = false
      check()
    }
    // Another key ends the wait too: macOS sends no keyup for a key that went down with Command.
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Enter' || e.key === ' ') held = true
      else release()
    }
    const observer = new MutationObserver(check)

    document.addEventListener('focusin', onFocus)
    document.addEventListener('pointerdown', onPointer)
    document.addEventListener('keydown', onKeyDown, true)
    document.addEventListener('keyup', release, true)
    window.addEventListener('blur', release)
    observer.observe(root, { childList: true, subtree: true })
    return () => {
      clearTimeout(timer)
      observer.disconnect()
      document.removeEventListener('focusin', onFocus)
      document.removeEventListener('pointerdown', onPointer)
      document.removeEventListener('keydown', onKeyDown, true)
      document.removeEventListener('keyup', release, true)
      window.removeEventListener('blur', release)
    }
  }, [region])
}
