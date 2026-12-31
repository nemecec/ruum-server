// Folder uploads in the file browser (card UI-APPS): a dropped or picked folder with its subfolders
// and files. The limits of the plan are checked first (`getLimits`: the largest file and the free
// storage), then the folders are made, then the files go into the session's upload queue, which
// shows the progress of each file (uploads.tsx).

import { useRef, useState, type ReactNode } from 'react'
import { formatBytes } from '../../components/format'
import { Actions, Button, Dialog, ErrorNote, Note, ProseList, Stack, Text, shownName } from '../../ui'
import { checkLimits, dirKey, entryCount, entryPath, FolderTooDeep, FolderTooLarge, MAX_DEPTH, MAX_ENTRIES, type FolderEntry, type LimitCheck } from '../../upload/folder'
import { t } from '../../i18n'
import type { Node } from './api'
import { conflictsOf, folderPlans, prepareFolders, uploadLimits, type PreparedFolders } from './folderUploadPlan'
import { ConflictDialog } from './uploads'
import { useUploads } from './useUploads'

type Started = { files: FolderEntry[]; emptyDirs: string[][]; folder: Node; label: string }

/** The top folder of the upload, when there is one (a dropped or picked folder). */
function topFolder(files: FolderEntry[], emptyDirs: string[][]): string | null {
  const tops = new Set([...files.map((f) => f.dirs[0]), ...emptyDirs.map((d) => d[0])].filter(Boolean))
  return tops.size === 1 ? [...tops][0]! : null
}

/** The name of the uploaded folder for the toast: the top folder when there is one, else the target. */
function uploadName(files: FolderEntry[], emptyDirs: string[][], fallback: string): string {
  return topFolder(files, emptyDirs) ?? fallback
}

/**
 * The folder upload of a page: `start` runs it, `ui` holds its dialogs and its progress line, and
 * `onDone` reloads the page's list when the folders are made (the files follow in the queue).
 *
 * One folder upload runs at a time (Kimi re-check of UI-APPS): a second drop or pick while one
 * reads or makes folders is refused with a message, so Stop always belongs to the upload it shows,
 * and an older upload can never clear the progress of a newer one.
 */
export function useFolderUpload(onFoldersMade: () => void): {
  /**
   * Starts reading a dropped folder: the progress line shows "Reading the folder..." with Stop.
   * `null` when another folder upload still runs (the page then says so and does nothing).
   */
  reading: () => AbortSignal | null
  /** `signal`: the one `reading` gave for a drop; a picked folder starts without one. */
  start: (files: FolderEntry[], emptyDirs: string[][], folder: Node, fallbackLabel: string, signal?: AbortSignal) => Promise<void>
  /** `signal`: the upload the error belongs to; without it (a picked folder refused before it starts) only the message is shown. */
  fail: (e: unknown, signal?: AbortSignal) => void
  ui: ReactNode
} {
  const uploads = useUploads()
  const [error, setError] = useState<unknown>()
  const [making, setMaking] = useState<{ done: number; total: number } | null>(null)
  // The running upload (reading a dropped folder, or making the folders): Stop aborts it.
  const active = useRef<AbortController | null>(null)

  /** A new upload, or `null` (with the busy message) while another one runs. */
  function begin(): AbortSignal | null {
    if (active.current) {
      setError(new Error(t('folderUpload.busy')))
      return null
    }
    setError(undefined)
    const c = new AbortController()
    active.current = c
    return c.signal
  }

  function current(signal: AbortSignal): boolean {
    return active.current?.signal === signal
  }

  /** The upload of `signal` has left the running part (done, failed, stopped, or waits in a dialog). */
  function finish(signal: AbortSignal) {
    if (!current(signal)) return
    active.current = null
    setMaking(null)
  }

  function reading(): AbortSignal | null {
    const signal = begin()
    if (signal) setMaking({ done: 0, total: 0 })
    return signal
  }
  const [limits, setLimits] = useState<{ job: Started; check: LimitCheck } | null>(null)
  const [conflicts, setConflicts] = useState<{ job: Started; prepared: PreparedFolders; names: string[] } | null>(null)

  async function start(files: FolderEntry[], emptyDirs: string[][], folder: Node, fallbackLabel: string, given?: AbortSignal) {
    const signal = given ?? begin()
    if (!signal || !current(signal)) return
    try {
      // The one check before any write: the picker's list and a drop's tree alike.
      if (entryCount(files, emptyDirs) > MAX_ENTRIES) throw new FolderTooLarge()
      const job: Started = { files, emptyDirs, folder, label: uploadName(files, emptyDirs, fallbackLabel) }
      const check = checkLimits(files, await uploadLimits(folder.tenant_id))
      signal.throwIfAborted()
      if (check.tooLarge.length || !check.fits) {
        finish(signal)
        setLimits({ job, check })
        return
      }
      await make(job, signal)
    } catch (e) {
      fail(e, signal)
    }
  }

  async function make(job: Started, signal: AbortSignal) {
    try {
      setMaking({ done: 0, total: 0 })
      const prepared = await prepareFolders(job.folder, job.files, job.emptyDirs, (done, total) => current(signal) && setMaking({ done, total }), signal)
      // Stop during the last folder: nothing is queued (Kimi re-check of UI-APPS).
      signal.throwIfAborted()
      finish(signal)
      onFoldersMade()
      const names = conflictsOf(job.files, prepared)
      if (names.length) {
        setConflicts({ job, prepared, names })
        return
      }
      queue(job, prepared, 'keep')
    } catch (e) {
      fail(e, signal)
      onFoldersMade()
    }
  }

  function queue(job: Started, prepared: PreparedFolders, choice: 'version' | 'keep' | 'skip') {
    const plans = folderPlans(job.files, prepared, choice)
    // The panel header names the uploaded folder, and the toast's "Show" opens it (card UX-2).
    const top = topFolder(job.files, job.emptyDirs)
    const made = top === null ? undefined : prepared.folders.get(dirKey([top]))
    if (plans.length) uploads.add(plans, job.folder.tenant_id, job.label, made && top !== null ? { id: made.id, name: top } : undefined)
  }

  function fail(e: unknown, signal?: AbortSignal) {
    if (signal) {
      // An upload that is no longer the running one says nothing (it cannot clear another's line).
      if (active.current && !current(signal)) return
      finish(signal)
    }
    // Stop was pressed: nothing to say.
    if (e instanceof DOMException && e.name === 'AbortError') return
    if (e instanceof FolderTooDeep) setError(new Error(t('folderUpload.tooDeep', { n: MAX_DEPTH })))
    else if (e instanceof FolderTooLarge) setError(new Error(t('folderUpload.tooMany', { n: MAX_ENTRIES })))
    else setError(e)
  }

  const ui = (
    <>
      <ErrorNote error={error} />
      {making && (
        <Note
          role="status"
          action={
            <Button size="sm" onClick={() => active.current?.abort()}>
              {t('folderUpload.stop')}
            </Button>
          }
        >
          {making.total ? t('folderUpload.making', { done: making.done, total: making.total }) : t('folderUpload.reading')}
        </Note>
      )}
      {limits && (
        <LimitDialog
          check={limits.check}
          onClose={() => setLimits(null)}
          onContinue={() => {
            const { job, check } = limits
            setLimits(null)
            const signal = begin()
            if (signal) void make({ ...job, files: check.ok }, signal)
          }}
        />
      )}
      {conflicts && (
        <ConflictDialog
          names={conflicts.names}
          onClose={() => setConflicts(null)}
          onChoose={(choice) => {
            const { job, prepared } = conflicts
            setConflicts(null)
            queue(job, prepared, choice)
          }}
        />
      )}
    </>
  )
  return { reading, start, fail, ui }
}

/** Files over the plan's file limit, or a folder larger than the free storage (copy: folderUpload.*). */
function LimitDialog(props: { check: LimitCheck; onClose: () => void; onContinue: () => void }) {
  const { check } = props
  const n = check.tooLarge.length
  const canGoOn = check.fits && check.ok.length > 0
  return (
    <Dialog title={canGoOn ? t('folderUpload.limit.title', { n }) : t('folderUpload.full.title')} open onClose={props.onClose}>
      <Stack gap={4}>
        {n > 0 && (
          <>
            <Text>{t('folderUpload.limit.text', { n, max: formatBytes(check.maxFileBytes ?? 0) })}</Text>
            <ProseList size="sm">
              {check.tooLarge.slice(0, 8).map((f) => (
                <li key={entryPath(f)}>
                  {shownName(entryPath(f))} ({formatBytes(f.file.size)})
                </li>
              ))}
              {n > 8 && <li>{t('conflict.more', { n: n - 8 })}</li>}
            </ProseList>
          </>
        )}
        {!check.fits && <Note tone="danger">{t('folderUpload.full.text', { size: formatBytes(check.totalBytes), free: formatBytes(check.freeBytes) })}</Note>}
        <Actions>
          <Button onClick={props.onClose}>{t('common.cancel')}</Button>
          {canGoOn && (
            <Button variant="primary" onClick={props.onContinue}>
              {t('folderUpload.limit.continue', { n: check.ok.length })}
            </Button>
          )}
        </Actions>
      </Stack>
    </Dialog>
  )
}
