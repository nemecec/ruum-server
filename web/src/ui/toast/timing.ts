import { useSyncExternalStore } from 'react'
import type { ToastKind } from './useToast'

/**
 * How long a notice stays (design-system 4.13, rule R6). `null`: until the person closes it.
 * One table for every toast and status panel of the app.
 */
export const NOTICE_MS = {
  success: 6_000,
  info: 6_000,
  /** A toast with an action ("Undo", "Show"): the spec's 10 s. */
  action: 10_000,
  warning: null,
  error: null,
  /** A status panel (uploads) after its last task succeeded. */
  panelDone: 5_000,
} as const satisfies Record<string, number | null>

function subscribe(onChange: () => void) {
  document.addEventListener('visibilitychange', onChange)
  return () => document.removeEventListener('visibilitychange', onChange)
}

/** True while the browser tab is hidden: notice timers wait (WCAG 2.2.1). */
export function useDocumentHidden(): boolean {
  return useSyncExternalStore(
    subscribe,
    () => document.visibilityState === 'hidden',
    () => false,
  )
}

/** How long a toast stays: from the table above. `null`: until it is closed. */
export function toastMs(kind: ToastKind, hasAction: boolean): number | null {
  if (kind === 'warning' || kind === 'error') return NOTICE_MS[kind]
  return hasAction ? NOTICE_MS.action : NOTICE_MS[kind]
}
