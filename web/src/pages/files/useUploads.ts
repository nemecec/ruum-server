import { createContext, useContext, useEffect, useRef } from 'react'
import type { UploadProgress, UploadTarget } from '../../upload/upload'
import type { Node } from './api'

/** One file in the upload list. */
export type UploadItem = {
  id: string
  name: string
  size: number
  progress: UploadProgress
  status: 'waiting' | 'active' | 'done' | 'failed' | 'canceled'
  error?: unknown
  node?: Node
  /** The folder that a folder upload uploads: the panel header names it. */
  folder?: string
}

/** Where one file goes, and what the UI knows to tell the person about it afterwards. */
export type UploadPlan = {
  file: File
  target: UploadTarget
  /**
   * For a new file that the page thought had a free name (`on_conflict: fail`): the server
   * answered `name_taken`, because the name was taken after the page read its list. At the end of
   * the round the queue gives these files back, once per callback, so the page can ask the
   * person instead of replacing or renaming a file silently. It returns `false` when it cannot
   * ask (the page is gone); the files then fail with the server's answer.
   */
  onNameTaken?: (files: File[]) => boolean
}


export type DoneListener = (nodes: Node[]) => void

export type UploadsApi = {
  items: UploadItem[]
  /**
   * Adds files to the queue. `folderName` names the folder in the summary toast. `uploaded`: the
   * folder that a folder upload made; the panel header names it and "Show" opens it.
   */
  add: (plans: UploadPlan[], tenantId: string, folderName?: string, uploaded?: { id: string; name: string }) => void
  cancel: (id: string) => void
  /** Puts a failed upload back into the queue. */
  retry: (id: string) => void
  /** Stops every upload that runs or waits, and empties the list. */
  cancelAll: () => void
  clear: () => void
  /** Runs `listener` with the uploaded nodes each time the queue is done. */
  onDone: (listener: DoneListener) => () => void
  busy: boolean
}

export const UploadsContext = createContext<UploadsApi | null>(null)

export function useUploads(): UploadsApi {
  const u = useContext(UploadsContext)
  if (!u) throw new Error('useUploads outside UploadsProvider')
  return u
}

/** Calls `listener` when uploads finish (to reload the folder on the screen). */
export function useUploadsDone(listener: DoneListener): void {
  const { onDone } = useUploads()
  const ref = useRef(listener)
  useEffect(() => {
    ref.current = listener
  }, [listener])
  useEffect(() => onDone((nodes) => ref.current(nodes)), [onDone])
}

