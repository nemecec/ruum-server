// Folder uploads in the file browser (card UI-APPS): a dropped or picked folder with its subfolders
// and files. The limits of the plan are checked first (`getLimits`: the largest file and the free
// storage), then the folders are made, then the files go into the session's upload queue, which
// shows the progress of each file (uploads.tsx).

import { useState, type ReactNode } from 'react'
import { formatBytes } from '../../components/format'
import { Actions, Button, Dialog, ErrorNote, Note, ProseList, Stack, Text } from '../../ui'
import { checkLimits, entryPath, FolderTooDeep, MAX_DEPTH, type FolderEntry, type LimitCheck } from '../../upload/folder'
import { t } from '../../i18n'
import type { Node } from './api'
import { conflictsOf, folderPlans, prepareFolders, uploadLimits, type PreparedFolders } from './folderUploadPlan'
import { ConflictDialog } from './uploads'
import { useUploads } from './useUploads'

type Started = { files: FolderEntry[]; emptyDirs: string[][]; folder: Node; label: string }

/** The name of the uploaded folder for the toast: the top folder when there is one, else the target. */
function uploadName(files: FolderEntry[], emptyDirs: string[][], fallback: string): string {
  const tops = new Set([...files.map((f) => f.dirs[0]), ...emptyDirs.map((d) => d[0])].filter(Boolean))
  return tops.size === 1 ? [...tops][0]! : fallback
}

/**
 * The folder upload of a page: `start` runs it, `ui` holds its dialogs and its progress line, and
 * `onDone` reloads the page's list when the folders are made (the files follow in the queue).
 */
export function useFolderUpload(onFoldersMade: () => void): {
  start: (files: FolderEntry[], emptyDirs: string[][], folder: Node, fallbackLabel: string) => Promise<void>
  fail: (e: unknown) => void
  ui: ReactNode
} {
  const uploads = useUploads()
  const [error, setError] = useState<unknown>()
  const [making, setMaking] = useState<{ done: number; total: number } | null>(null)
  const [limits, setLimits] = useState<{ job: Started; check: LimitCheck } | null>(null)
  const [conflicts, setConflicts] = useState<{ job: Started; prepared: PreparedFolders; names: string[] } | null>(null)

  async function start(files: FolderEntry[], emptyDirs: string[][], folder: Node, fallbackLabel: string) {
    setError(undefined)
    const job: Started = { files, emptyDirs, folder, label: uploadName(files, emptyDirs, fallbackLabel) }
    const check = checkLimits(files, await uploadLimits(folder.tenant_id))
    if (check.tooLarge.length || !check.fits) {
      setLimits({ job, check })
      return
    }
    await make(job)
  }

  async function make(job: Started) {
    try {
      setMaking({ done: 0, total: 0 })
      const prepared = await prepareFolders(job.folder, job.files, job.emptyDirs, (done, total) => setMaking({ done, total }))
      setMaking(null)
      onFoldersMade()
      const names = conflictsOf(job.files, prepared)
      if (names.length) {
        setConflicts({ job, prepared, names })
        return
      }
      queue(job, prepared, 'keep')
    } catch (e) {
      setMaking(null)
      setError(e)
      onFoldersMade()
    }
  }

  function queue(job: Started, prepared: PreparedFolders, choice: 'version' | 'keep' | 'skip') {
    const plans = folderPlans(job.files, prepared, choice)
    if (plans.length) uploads.add(plans, job.folder.tenant_id, job.label)
  }

  const fail = (e: unknown) => setError(e instanceof FolderTooDeep ? new Error(t('folderUpload.tooDeep', { n: MAX_DEPTH })) : e)

  const ui = (
    <>
      <ErrorNote error={error} />
      {making && (
        <Note role="status">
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
            void make({ ...job, files: check.ok })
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
  return { start, fail, ui }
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
                  {entryPath(f)} ({formatBytes(f.file.size)})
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
