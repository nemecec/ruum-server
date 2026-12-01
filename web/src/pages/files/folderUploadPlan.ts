// The server side of a folder upload (card UI-APPS): the folders of the upload are made in the
// target folder (or reused when a folder of that name is already there), and each file gets its
// target. Files whose names are taken in a reused folder come back as conflicts, so the person is
// asked once, as for single files (copy.md 3.2).

import { client, unwrap } from '../../api/client'
import { dirKey, entryPath, folderPaths, type FolderEntry, type UploadLimits } from '../../upload/folder'
import { nameKey, newVersionTarget, type Node } from './api'
import type { ConflictChoice } from './uploads'
import type { UploadPlan } from './useUploads'

/** The folders of a prepared upload (by `dirKey`; `''` is the target) and the files already in them. */
export type PreparedFolders = {
  folders: Map<string, Node>
  /** For folders that were there before: their files by `nameKey`. New folders have none. */
  existing: Map<string, Map<string, Node>>
}

/** All children of a folder, every page; `signal` stops before the next page. */
async function allChildren(folder: Node, signal?: AbortSignal): Promise<Node[]> {
  const out: Node[] = []
  let cursor: string | undefined
  // A folder has a bounded number of pages; the limit only stops a loop on bad data.
  for (let i = 0; i < 1000; i++) {
    signal?.throwIfAborted()
    const page = await unwrap(
      client.GET('/v1/nodes/{node_id}/children', {
        params: { path: { node_id: folder.id }, query: cursor ? { cursor } : {}, header: { 'Ruum-Tenant': folder.tenant_id } },
      }),
    )
    out.push(...page.items)
    if (!page.next_cursor) break
    cursor = page.next_cursor
  }
  return out
}

/**
 * Makes the folders of the upload under `target`, parents first. A folder whose name is already a
 * folder there is reused (an upload of a newer copy of the same folder adds versions); a name that a
 * file holds gets a new name (" (2)"). `onProgress` counts the folders done; `signal` stops before
 * the next folder.
 */
export async function prepareFolders(
  target: Node,
  files: FolderEntry[],
  emptyDirs: string[][],
  onProgress?: (done: number, total: number) => void,
  signal?: AbortSignal,
): Promise<PreparedFolders> {
  const folders = new Map<string, Node>([['', target]])
  const existing = new Map<string, Map<string, Node>>()
  const children = new Map<string, Node[]>()
  const childrenOf = async (key: string) => {
    if (!children.has(key)) children.set(key, await allChildren(folders.get(key)!, signal))
    return children.get(key)!
  }
  const paths = folderPaths(files, emptyDirs)
  let done = 0
  onProgress?.(done, paths.length)
  for (const dirs of paths) {
    // Stop: the folders made so far stay (each is a plain folder), no file is queued.
    signal?.throwIfAborted()
    const key = dirKey(dirs)
    const parentKey = dirKey(dirs.slice(0, -1))
    const parent = folders.get(parentKey)!
    const name = dirs[dirs.length - 1]
    // A folder that this upload made has no older children to look at.
    const fresh = parentKey !== '' && !existing.has(parentKey)
    const same = fresh ? undefined : (await childrenOf(parentKey)).find((n) => n.kind === 'folder' && nameKey(n.name) === nameKey(name))
    if (same) {
      folders.set(key, same)
      const files = new Map<string, Node>()
      for (const n of await childrenOf(key)) if (n.kind === 'file') files.set(nameKey(n.name), n)
      existing.set(key, files)
    } else {
      const res = await unwrap(
        client.POST('/v1/nodes', {
          params: { header: { 'Ruum-Tenant': parent.tenant_id } },
          body: { parent_id: parent.id, name, kind: 'folder', on_conflict: 'rename' },
        }),
      )
      folders.set(key, res.node)
    }
    done++
    onProgress?.(done, paths.length)
  }
  signal?.throwIfAborted()
  // Files at the top of the upload go straight into the target: its files can clash too.
  if (files.some((f) => f.dirs.length === 0)) {
    const top = new Map<string, Node>()
    for (const n of await childrenOf('')) if (n.kind === 'file') top.set(nameKey(n.name), n)
    existing.set('', top)
  }
  return { folders, existing }
}

/** The files whose names are taken in their folder, as paths inside the upload. */
export function conflictsOf(files: FolderEntry[], prepared: PreparedFolders): string[] {
  return files.filter((f) => prepared.existing.get(dirKey(f.dirs))?.has(nameKey(f.file.name))).map(entryPath)
}

/** The upload plans of the files, with the person's answer for names that are taken. */
export function folderPlans(files: FolderEntry[], prepared: PreparedFolders, choice: ConflictChoice): UploadPlan[] {
  const plans: UploadPlan[] = []
  for (const f of files) {
    const key = dirKey(f.dirs)
    const folder = prepared.folders.get(key)!
    const old = prepared.existing.get(key)?.get(nameKey(f.file.name))
    if (old && choice === 'skip') continue
    // An explicit new version never joins the version before (C-8).
    if (old && choice === 'version') plans.push({ file: f.file, target: newVersionTarget(old) })
    else plans.push({ file: f.file, target: { target: 'new_file', parent_id: folder.id, name: f.file.name, on_conflict: 'rename' } })
  }
  return plans
}

/** The limits of the space for a folder upload (`getLimits`); `null` when they cannot be read. */
export async function uploadLimits(tenantId: string): Promise<UploadLimits | null> {
  try {
    const res = await unwrap(client.GET('/v1/tenants/{tenant_id}/limits', { params: { path: { tenant_id: tenantId } } }))
    return { maxFileBytes: res.limits.max_file_bytes, storageBytes: res.limits.storage_bytes, usedBytes: res.usage.storage_bytes }
  } catch {
    // The server checks the limits again on every upload; the check here only warns early.
    return null
  }
}
