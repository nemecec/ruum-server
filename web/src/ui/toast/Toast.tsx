import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type FocusEvent,
  type HTMLAttributes,
  type KeyboardEvent,
  type ReactNode,
  type Ref,
} from 'react'
import { errorText } from '../../api/errors'
import { Button, IconButton } from '../button/Button'
import { cx } from '../cx'
import { Icon, type IconName } from '../icon/Icon'
import { onClearToasts } from './clear'
import { toastMs, useDocumentHidden } from './timing'
import { ToastContext, type ToastKind, type ToastOptions } from './useToast'
import './toast.css'
import { t } from '../../i18n'

type ToastData = { id: number; text: string; options: ToastOptions; kind: ToastKind }

let nextId = 1

const icons: Record<ToastKind, IconName> = { success: 'success', info: 'info', warning: 'warning', error: 'error' }

/**
 * The toasts of the app (design-system 4.13, rule R6): at most 3, the oldest leaves first. Success
 * and info toasts stay 6 s, toasts with an action ("Undo", "Show") 10 s; warnings and errors stay
 * until they are closed. Hover, the focus inside a toast and a hidden browser tab pause the timer,
 * which starts again in full. Alt+T moves the focus to the newest toast, and Escape there closes it
 * and gives the focus back. A toast never takes the focus by itself.
 *
 * Screen readers hear toasts through two live regions that exist from the start: a polite
 * `status` for success, info and warnings, and an assertive one for errors. A toast is added into
 * the right one, so it is read. A region that is inserted with its text already in it is often not
 * read.
 */
export function ToastProvider({ children }: { children: ReactNode }) {
  const [toasts, setToasts] = useState<ToastData[]>([])
  const region = useRef<HTMLElement>(null)
  // Where the focus was before Alt+T: Escape on a toast gives it back.
  const back = useRef<HTMLElement | null>(null)
  const remove = useCallback((id: number) => setToasts((list) => list.filter((t) => t.id !== id)), [])
  // `clearToasts` ends a round: a `toast` that work of an earlier round still holds does nothing.
  const [round, setRound] = useState(0)
  const live = useRef(0)
  useEffect(
    () =>
      onClearToasts(() => {
        live.current += 1
        setRound(live.current)
        setToasts([])
      }),
    [],
  )
  const toast = useCallback(
    (text: string, options: ToastOptions = {}) => {
      if (round !== live.current) return
      const kind = options.kind ?? (options.error ? 'error' : 'success')
      setToasts((list) => [...list.slice(-2), { id: nextId++, text, options, kind }])
    },
    [round],
  )
  const update = useCallback(
    (id: number, patch: Partial<ToastData>) => setToasts((list) => list.map((t) => (t.id === id ? { ...t, ...patch } : t))),
    [],
  )
  const escape = useCallback(
    (id: number) => {
      remove(id)
      const to = back.current
      back.current = null
      if (to?.isConnected) to.focus()
    },
    [remove],
  )
  const item = (x: ToastData) => (
    <ToastItem key={x.id} toast={x} onDone={() => remove(x.id)} onEscape={() => escape(x.id)} onUpdate={(patch) => update(x.id, patch)} />
  )

  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (!e.altKey || e.ctrlKey || e.metaKey || e.code !== 'KeyT') return
      const all = region.current?.querySelectorAll<HTMLElement>('.ui-toast')
      const newest = all?.[all.length - 1]
      if (!newest) return
      e.preventDefault()
      const from = document.activeElement
      if (from instanceof HTMLElement && !region.current?.contains(from)) back.current = from
      newest.focus()
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [])

  const api = useMemo(() => ({ toast }), [toast])
  return (
    <ToastContext.Provider value={api}>
      {children}
      <ToastRegion regionRef={region}>
        <div className="ui-toast-live" role="status" aria-live="polite">
          {toasts.filter((x) => x.kind !== 'error').map(item)}
        </div>
        {/* Assertive, as an alert, without the alert role: an empty alert would look like an error to tools that list alerts. */}
        <div className="ui-toast-live" aria-live="assertive">
          {toasts.filter((x) => x.kind === 'error').map(item)}
        </div>
      </ToastRegion>
    </ToastContext.Provider>
  )
}

/** The fixed region of the toasts. */
export function ToastRegion({ children, regionRef }: { children: ReactNode; regionRef?: Ref<HTMLElement> }) {
  return (
    <section ref={regionRef} className="ui-toasts" aria-label={t('ui.toasts')}>
      {children}
    </section>
  )
}

/** One toast as it looks, without timers (for the catalogue). The provider puts it into a live region. */
export function ToastView(
  props: { text: string; kind?: ToastKind; error?: boolean; children?: ReactNode; onDismiss: () => void } & Omit<
    HTMLAttributes<HTMLDivElement>,
    'className' | 'style'
  >,
) {
  const { text, kind: given, error, children, onDismiss, ...rest } = props
  const kind = given ?? (error ? 'error' : 'success')
  return (
    <div className={cx('ui-toast', `ui-toast-${kind}`)} tabIndex={-1} {...rest}>
      <Icon name={icons[kind]} />
      <p>{text}</p>
      {children}
      <IconButton icon="close" size="sm" label={t('ui.toast.dismiss')} onClick={onDismiss} />
    </div>
  )
}

function ToastItem(props: { toast: ToastData; onDone: () => void; onEscape: () => void; onUpdate: (patch: Partial<ToastData>) => void }) {
  const { toast, onDone, onUpdate } = props
  const [busy, setBusy] = useState(false)
  const [hover, setHover] = useState(false)
  const [focus, setFocus] = useState(false)
  const hidden = useDocumentHidden()
  const ms = toastMs(toast.kind, Boolean(toast.options.undo || toast.options.action))
  const paused = hover || focus || hidden
  // onDone changes on each render of the provider; the timer must not start again for that.
  const done = useRef(onDone)
  useEffect(() => {
    done.current = onDone
  })
  // The timer starts again in full after each pause, and after the text changes (after Undo).
  const text = toast.text
  useEffect(() => {
    if (ms === null || paused) return
    const timer = setTimeout(() => done.current(), ms)
    return () => clearTimeout(timer)
  }, [ms, paused, text])

  return (
    <ToastView
      text={toast.text}
      kind={toast.kind}
      onDismiss={onDone}
      onMouseEnter={() => setHover(true)}
      onMouseLeave={() => setHover(false)}
      onFocus={() => setFocus(true)}
      onBlur={(e: FocusEvent<HTMLDivElement>) => {
        if (!e.currentTarget.contains(e.relatedTarget as globalThis.Node | null)) setFocus(false)
      }}
      onKeyDown={(e: KeyboardEvent<HTMLDivElement>) => {
        if (e.key !== 'Escape') return
        e.stopPropagation()
        props.onEscape()
      }}
    >
      {toast.options.undo && (
        <Button
          size="sm"
          busy={busy}
          onClick={async () => {
            if (busy) return
            setBusy(true)
            try {
              const text = await toast.options.undo!()
              onUpdate({ text: text || t('ui.toast.undone'), options: {} })
            } catch (e) {
              onUpdate({ text: t('ui.toast.undoFailed', { error: errorText(e) }), options: {}, kind: 'error' })
            }
          }}
        >
          {t('ui.toast.undo')}
        </Button>
      )}
      {toast.options.action && (
        <Button
          size="sm"
          onClick={() => {
            toast.options.action!.run()
            onDone()
          }}
        >
          {toast.options.action.label}
        </Button>
      )}
    </ToastView>
  )
}
