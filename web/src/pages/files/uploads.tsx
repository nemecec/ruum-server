// The upload queue of the whole session (design-system 4.5): it lives above the pages, so uploads
// go on and stay visible when the person opens Agents, Trash or another folder. The panel sits at
// the bottom right.

import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { useNavigate } from 'react-router'
import { RuumApiError } from '../../api/client'
import { holdReload } from '../../app/version'
import { errorText } from '../../api/errors'
import { focusPageHeading } from '../../components/dom'
import { formatBytes } from '../../components/format'
import {
  Actions,
  Button,
  Dialog,
  ErrorNote,
  Fieldset,
  FloatingPanel,
  Indent,
  List,
  ListRow,
  ProgressBar,
  ProseList,
  Radio,
  Row,
  Stack,
  Text,
  shownName,
  useToast,
} from '../../ui'
import { uploadBlob, type UploadProgress } from '../../upload/upload'
import type { Node } from './api'
import { UploadsContext, type DoneListener, type UploadItem, type UploadPlan } from './useUploads'
import { currentIntl, t, type MessageKey } from '../../i18n'

type Job = UploadPlan & {
  item: UploadItem
  tenantId: string
  controller: AbortController
  folderName?: string
  uploaded?: { id: string; name: string }
  /** The round the job belongs to: "Stop uploads" ends a round early. */
  round: Round
}

export function UploadsProvider({ children }: { children: ReactNode }) {
  const { toast } = useToast()
  const navigate = useNavigate()
  const [items, setItems] = useState<UploadItem[]>([])
  // The failed uploads, for "Try again".
  const failedJobs = useRef(new Map<string, Job>())
  const queue = useRef<Job[]>([])
  const running = useRef(false)
  const round = useRef<Round>(newRound())
  const controllers = useRef(new Map<string, AbortController>())
  const listeners = useRef(new Set<DoneListener>())
  const busy = items.some((i) => i.status === 'active' || i.status === 'waiting')

  // Warn before the page goes away while uploads run.
  useEffect(() => {
    if (!busy) return
    const warn = (e: BeforeUnloadEvent) => {
      e.preventDefault()
      e.returnValue = ''
    }
    window.addEventListener('beforeunload', warn)
    // No reload by itself for a new release of the web app while uploads run (card APP-1).
    const release = holdReload()
    return () => {
      release()
      window.removeEventListener('beforeunload', warn)
    }
  }, [busy])

  // Stop the uploads when the session ends (sign-out).
  useEffect(() => {
    const all = controllers.current
    return () => all.forEach((c) => c.abort())
  }, [])

  const update = (id: string, patch: Partial<UploadItem>) => setItems((list) => list.map((i) => (i.id === id ? { ...i, ...patch } : i)))

  /** The end of a round: questions, the one notice, and the listeners. */
  const finish = useCallback(
    (r: Round) => {
      // A round the person stopped ends quietly: no question about taken names and no toast. The
      // pages still get the files that did go up, so their lists show them.
      if (r.stopped) {
        listeners.current.forEach((l) => l(r.nodes))
        return
      }
      // Files whose name was taken after the page read its list go back to the page, which asks
      // the person (copy.md 3.2). When it cannot ask, they fail with the server's answer.
      const byPage = new Map<(files: File[]) => boolean, { job: Job; error: unknown }[]>()
      for (const x of r.nameTaken) byPage.set(x.job.onNameTaken!, [...(byPage.get(x.job.onNameTaken!) ?? []), x])
      for (const [ask, taken] of byPage) {
        const ids = new Set(taken.map((x) => x.job.item.id))
        if (ask(taken.map((x) => x.job.file))) {
          setItems((list) => list.filter((i) => !ids.has(i.id)))
        } else {
          for (const x of taken) {
            update(x.job.item.id, { status: 'failed', error: x.error })
            failedJobs.current.set(x.job.item.id, x.job)
          }
          r.failed += taken.length
        }
      }
      // One notice per round (rule R6): when all went well, the toast, with "Show" when the files
      // went to one folder; the panel closes by itself. A failure keeps the panel open and the panel
      // says it, so there is no toast.
      if (r.nodes.length && !r.failed) {
        const place = r.places.size === 1 ? [...r.places][0]!.split('/') : null
        const show = place && place[1] ? { label: t('uploads.toast.show'), run: () => navigate(`/t/${place[0]}/files/${place[1]}`) } : undefined
        toast(summary(r), show ? { action: show } : {})
      }
      listeners.current.forEach((l) => l(r.nodes))
    },
    [toast, navigate],
  )

  const run = useCallback(async () => {
    if (running.current) return
    running.current = true
    // The rounds this loop ran jobs of, in order: one, or two when "Stop uploads" ended one.
    const rounds = new Set<Round>()
    while (queue.current.length) {
      const job = queue.current.shift()!
      if (job.controller.signal.aborted) continue
      const r = job.round
      rounds.add(r)
      update(job.item.id, { status: 'active' })
      try {
        const res = await uploadBlob(job.file, job.target, {
          tenantId: job.tenantId,
          signal: job.controller.signal,
          onProgress: (progress) => update(job.item.id, { progress }),
        })
        // A new version from the web UI never joins the version before (`coalesce: false`, C-8).
        update(job.item.id, { status: 'done', node: res.node, progress: { phase: 'completing', done: 1, total: 1 } })
        r.nodes.push(res.node)
        r.places.add(`${res.node.tenant_id}/${job.uploaded?.id ?? res.node.parent_id ?? ''}`)
        if (job.folderName) r.folders.add(job.folderName)
      } catch (error) {
        if (job.onNameTaken && error instanceof RuumApiError && error.code === 'name_taken' && !job.controller.signal.aborted) {
          r.nameTaken.push({ job, error })
        } else if (job.controller.signal.aborted) {
          update(job.item.id, { status: 'canceled' })
        } else {
          update(job.item.id, { status: 'failed', error })
          failedJobs.current.set(job.item.id, job)
          r.failed++
        }
      } finally {
        controllers.current.delete(job.item.id)
      }
    }
    running.current = false
    round.current = newRound()
    for (const r of rounds) finish(r)
  }, [finish])

  const add = useCallback(
    (plans: UploadPlan[], tenantId: string, folderName?: string, uploaded?: { id: string; name: string }) => {
      const jobs: Job[] = plans.map((p) => {
        const item: UploadItem = {
          id: crypto.randomUUID(),
          name: p.file.name,
          size: p.file.size,
          progress: { phase: 'hashing', done: 0, total: p.file.size },
          status: 'waiting',
          folder: uploaded?.name,
        }
        const controller = new AbortController()
        controllers.current.set(item.id, controller)
        return { ...p, item, tenantId, controller, folderName, uploaded, round: round.current }
      })
      // Finished items of an earlier round leave the list when a new round starts.
      if (!running.current) failedJobs.current.clear()
      setItems((list) => [
        ...(running.current ? list : list.filter((i) => i.status === 'active' || i.status === 'waiting')),
        ...jobs.map((j) => j.item),
      ])
      queue.current.push(...jobs)
      void run()
    },
    [run],
  )

  const cancel = useCallback((id: string) => {
    controllers.current.get(id)?.abort(new DOMException(t('uploads.cancelled.reason'), 'AbortError'))
    setItems((list) => list.map((i) => (i.id === id && i.status === 'waiting' ? { ...i, status: 'canceled' } : i)))
  }, [])

  const clear = useCallback(() => {
    setItems((list) => list.filter((i) => i.status === 'active' || i.status === 'waiting'))
    failedJobs.current.clear()
  }, [])

  const retry = useCallback(
    (id: string) => {
      const job = failedJobs.current.get(id)
      if (!job) return
      failedJobs.current.delete(id)
      // While its round still runs, the failure no longer counts: the round can end with the toast.
      if (job.round.failed > 0) job.round.failed--
      const controller = new AbortController()
      controllers.current.set(id, controller)
      const item: UploadItem = { ...job.item, status: 'waiting', error: undefined, progress: { phase: 'hashing', done: 0, total: job.file.size } }
      setItems((list) => list.map((i) => (i.id === id ? item : i)))
      queue.current.push({ ...job, item, controller, round: round.current })
      void run()
    },
    [run],
  )

  const cancelAll = useCallback(() => {
    // The running round ends quietly (see `finish`); uploads added after this start a new one.
    round.current.stopped = true
    round.current.nameTaken = []
    round.current = newRound()
    queue.current = []
    controllers.current.forEach((c) => c.abort(new DOMException(t('uploads.cancelled.reason'), 'AbortError')))
    failedJobs.current.clear()
    setItems([])
  }, [])

  const onDone = useCallback((listener: DoneListener) => {
    listeners.current.add(listener)
    return () => {
      listeners.current.delete(listener)
    }
  }, [])

  return (
    <UploadsContext.Provider value={{ items, add, cancel, retry, cancelAll, clear, onDone, busy }}>
      {children}
      <UploadPanel items={items} onCancel={cancel} onRetry={retry} onCancelAll={cancelAll} onClear={clear} />
    </UploadsContext.Provider>
  )
}

/** What one round of the queue did, for the toast at its end. */
type Round = {
  nodes: Node[]
  failed: number
  folders: Set<string>
  /** Where the files went, as `tenant/folder`: "Show" opens the folder when there is one. */
  places: Set<string>
  nameTaken: { job: Job; error: unknown }[]
  /** The person chose "Stop uploads": the round ends without a question or a toast. */
  stopped: boolean
}

function newRound(): Round {
  return { nodes: [], failed: 0, folders: new Set(), places: new Set(), nameTaken: [], stopped: false }
}

/** The toast at the end of a round where every file went up (copy.md 3.2). */
function summary(r: Round): string {
  const n = r.nodes.length
  const folder = r.folders.size === 1 ? [...r.folders][0] : null
  if (n === 1) return t('uploads.toast.one', { name: shownName(r.nodes[0].name) })
  return folder ? t('uploads.toast.toFolder', { n, folder: shownName(folder) }) : t('uploads.toast.many', { n })
}

const phaseLabels: Record<UploadProgress['phase'], MessageKey> = {
  hashing: 'uploads.phase.hashing',
  uploading: 'uploads.phase.uploading',
  completing: 'uploads.phase.completing',
}

function statusText(item: UploadItem): string {
  switch (item.status) {
    case 'waiting':
      return t('uploads.status.waiting')
    case 'done': {
      if (item.node && item.node.name !== item.name) return t('uploads.status.savedAs', { name: shownName(item.node.name) })
      return t('uploads.status.done')
    }
    case 'canceled':
      return t('uploads.status.cancelled')
    case 'failed':
      return t('uploads.status.failed', { error: errorText(item.error, { name: item.name }) })
    case 'active': {
      const { phase, done, total } = item.progress
      if (phase !== 'uploading') return t(phaseLabels[phase])
      const pct = total ? Math.floor((done / total) * 100) : 0
      return t('uploads.status.progress', { phase: t(phaseLabels[phase]), pct: currentIntl().formatNumber(pct / 100, { style: 'percent' }) })
    }
  }
}

const isOpen = (i: UploadItem) => i.status === 'active' || i.status === 'waiting'

function header(items: UploadItem[]): string {
  const open = items.filter(isOpen).length
  const failed = items.filter((i) => i.status === 'failed').length
  const folders = new Set(items.map((i) => i.folder))
  const folder = folders.size === 1 ? [...folders][0] : undefined
  const n = items.length - open + 1
  if (open) return folder ? t('uploads.header.runningFolder', { folder: shownName(folder), n, total: items.length }) : t('uploads.header.running', { n, total: items.length })
  if (failed) return t('uploads.header.failed', { n: failed })
  return t('uploads.header.done', { n: items.length })
}

/**
 * The upload panel at the bottom right, on every page of the session (design-system 4.5, rule
 * R6). It stays while uploads run or one failed. When all succeeded, the toast tells it and the
 * panel closes by itself 5 s later; hover, the focus inside and a hidden tab hold it. The header
 * has a chevron that folds the list and a close X; while uploads run, the X asks before it stops
 * them.
 */
export function UploadPanel(props: {
  items: UploadItem[]
  onCancel: (id: string) => void
  onRetry: (id: string) => void
  onCancelAll: () => void
  onClear: () => void
}) {
  const { items } = props
  const running = items.some(isOpen)
  const failed = items.filter((i) => i.status === 'failed').length
  const [open, setOpen] = useState(true)
  const [asking, setAsking] = useState(false)
  const empty = items.length === 0
  // Throttled announcements (rule R6): the start and each 25 % of the files. A failed row is an
  // alert of its own, and the end of a batch that went well is the toast's to say, not the panel's.
  const finished = items.filter((i) => !isOpen(i)).length
  const quarter = running ? Math.floor((finished / items.length) * 4) : -1
  const now = header(items)
  // State that follows the list, set while rendering (no effect): only these changes count.
  const [seen, setSeen] = useState({ empty, quarter: -1 })
  const [said, setSaid] = useState('')
  if (seen.empty !== empty || seen.quarter !== quarter) {
    setSeen({ empty, quarter })
    // A new batch after the panel closed starts open.
    if (empty) setOpen(true)
    if (!running && asking) setAsking(false)
    setSaid(running || failed > 0 ? now : '')
  }
  function dismiss() {
    props.onClear()
    focusPageHeading()
  }
  if (empty) return null
  return (
    <>
      <FloatingPanel
        label={t('uploads.label')}
        title={now}
        open={open}
        toggle={{ onToggle: () => setOpen(!open), showLabel: t('uploads.show'), hideLabel: t('uploads.hide') }}
        close={{ label: t('uploads.close'), onClose: () => (running ? setAsking(true) : dismiss()) }}
        autoClose={!running && !failed ? { onClose: props.onClear } : null}
        announce={said}
      >
        <List>
          {items.map((i) => {
            const { done, total } = i.progress
            const saved = i.node && i.node.name !== i.name ? i.node.name : i.name
            return (
              <ListRow key={i.id} block>
                <Row justify="between" nowrap>
                  <Text as="span" truncate>
                    {shownName(saved)}
                  </Text>
                  <Text as="span" tone="muted" size="sm" numeric>
                    {formatBytes(i.size)}
                  </Text>
                </Row>
                {i.status === 'active' && i.progress.phase === 'uploading' && (
                  <ProgressBar max={total || 1} value={done} label={t('uploads.progress.label', { name: shownName(i.name) })} />
                )}
                <Row justify="between" nowrap>
                  <Text
                    as="span"
                    tone={i.status === 'failed' ? 'danger' : 'muted'}
                    size="sm"
                    role={i.status === 'failed' ? 'alert' : undefined}
                  >
                    {statusText(i)}
                  </Text>
                  {isOpen(i) && (
                    <Button size="sm" aria-label={t('uploads.cancel.label', { name: shownName(i.name) })} onClick={() => props.onCancel(i.id)}>
                      {t('common.cancel')}
                    </Button>
                  )}
                  {i.status === 'failed' && (
                    <Button size="sm" aria-label={t('uploads.retry.label', { name: shownName(i.name) })} onClick={() => props.onRetry(i.id)}>
                      {t('uploads.retry')}
                    </Button>
                  )}
                </Row>
              </ListRow>
            )
          })}
        </List>
        {running && finished > 0 && (
          <Actions align="start">
            <Button variant="link" onClick={props.onClear}>
              {t('uploads.clear')}
            </Button>
          </Actions>
        )}
      </FloatingPanel>
      {/* The question goes away by itself when the last upload ends while it is open. */}
      {asking && running && (
        <Dialog title={t('uploads.stopAll.title')} open size="sm" onClose={() => setAsking(false)}>
          <Stack gap={4}>
            <Text>{t('uploads.stopAll.text', { n: items.filter(isOpen).length })}</Text>
            <Actions>
              <Button onClick={() => setAsking(false)}>{t('uploads.stopAll.keep')}</Button>
              <Button
                variant="danger"
                onClick={() => {
                  setAsking(false)
                  props.onCancelAll()
                  focusPageHeading()
                }}
              >
                {t('uploads.stopAll.confirm')}
              </Button>
            </Actions>
          </Stack>
        </Dialog>
      )}
    </>
  )
}

export type ConflictChoice = 'version' | 'keep' | 'skip'


/**
 * Asks once per batch what to do with files whose names are already in the folder (copy.md 3.2):
 * save as a new version (the default), keep both, or skip. A new version never joins the version
 * before (`coalesce: false`, C-8, decision 0003-6), so the earlier content always stays in
 * Versions.
 */
export function ConflictDialog(props: { names: string[]; onChoose: (choice: ConflictChoice) => void | Promise<void>; onClose: () => void }) {
  const { names } = props
  const [choice, setChoice] = useState<ConflictChoice>('version')
  const [error, setError] = useState<unknown>()
  const [busy, setBusy] = useState(false)
  // An upload conflict is always about files (`itemKind` of the messages, card ET-KIND).
  const title = names.length === 1 ? t('conflict.title.one', { name: shownName(names[0]) }) : t('conflict.title', { n: names.length, itemKind: 'file' })
  const one = names.length === 1
  return (
    <Dialog title={title} open onClose={props.onClose}>
      <Stack
        as="form"
        gap={4}
        onSubmit={async (e) => {
          e.preventDefault()
          setBusy(true)
          setError(undefined)
          try {
            await props.onChoose(choice)
          } catch (err) {
            setError(err)
            setBusy(false)
          }
        }}
      >
        {names.length > 1 && (
          <ProseList size="sm">
            {names.slice(0, 8).map((n) => (
              <li key={n}>{shownName(n)}</li>
            ))}
            {names.length > 8 && <li>{t('conflict.more', { n: names.length - 8 })}</li>}
          </ProseList>
        )}
        <Fieldset legend={one ? t('conflict.question.one') : t('conflict.question', { n: names.length, itemKind: 'file' })}>
          <Radio
            name="conflict"
            checked={choice === 'version'}
            onChange={() => setChoice('version')}
            aria-describedby="conflict-version"
            label={t('conflict.version')}
          />
          {choice === 'version' && (
            <Indent>
              <Text id="conflict-version" tone="muted" size="sm">
                {one ? t('conflict.version.help.one') : t('conflict.version.help')}
              </Text>
            </Indent>
          )}
          <Radio
            name="conflict"
            checked={choice === 'keep'}
            onChange={() => setChoice('keep')}
            label={one ? t('conflict.keep.one') : t('conflict.keep')}
          />
          <Radio name="conflict" checked={choice === 'skip'} onChange={() => setChoice('skip')} label={t('conflict.skip')} />
        </Fieldset>
        <ErrorNote error={error} />
        <Actions>
          <Button onClick={props.onClose}>{t('common.cancel')}</Button>
          <Button type="submit" variant="primary" disabled={busy} busy={busy}>
            {t('common.continue')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}
