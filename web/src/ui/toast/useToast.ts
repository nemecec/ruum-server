import { createContext, useContext } from 'react'

/** The kind of a toast (design-system 4.13, rule R6): it sets the icon, the timer and the live region. */
export type ToastKind = 'success' | 'info' | 'warning' | 'error'

export type ToastOptions = {
  /** `success` when not given. A warning or an error stays until it is closed. */
  kind?: ToastKind
  /**
   * Undoes what the toast reports. The toast shows "Undo" and then what the undo did, or that it
   * could not. The toast outlives a change of space: the calls name the space of the action (the
   * `Ruum-Tenant` header), never the space of the page.
   */
  undo?: () => Promise<string | void>
  /** One more action, for example "Invite people". */
  action?: { label: string; run: () => void }
  /** The same as `kind: 'error'`: an alert for screen readers, and the toast stays until it is closed. */
  error?: boolean
}

export type ToastApi = { toast: (text: string, options?: ToastOptions) => void }

export const ToastContext = createContext<ToastApi>({ toast: () => {} })

/** Shows toasts: short messages at the bottom that go away by themselves (design-system 4.13). */
export function useToast(): ToastApi {
  return useContext(ToastContext)
}
