// Folder uploads (card UI-APPS): the files of a dropped or picked folder, with the path of each file
// inside it. The upload itself is the chunked upload of `upload.ts`, one file at a time; this module
// only reads the folder tree from the browser and checks it against the limits of the plan.

/** One file of a folder upload: the folders above it (from the dropped or picked folder down) and the file. */
export type FolderEntry = { dirs: string[]; file: File }

/** The key of a folder path, for maps: the segments joined with `/` (a name never holds `/`). */
export function dirKey(dirs: string[]): string {
  return dirs.join('/')
}

/**
 * The files of a folder picker (`<input webkitdirectory>`): each `File` carries its path from the
 * picked folder in `webkitRelativePath` ("site/assets/app.css"). The same limits as a drop: a
 * folder deeper than `MAX_DEPTH` throws `FolderTooDeep`, one with more than `MAX_ENTRIES` files
 * throws `FolderTooLarge` (the browser has listed the files already; nothing is written yet).
 */
export function entriesFromPicker(files: ArrayLike<File>): FolderEntry[] {
  if (files.length > MAX_ENTRIES) throw new FolderTooLarge()
  const out: FolderEntry[] = []
  for (const file of Array.from(files)) {
    const parts = (file.webkitRelativePath || file.name).split('/').filter(Boolean)
    parts.pop()
    if (parts.length > MAX_DEPTH) throw new FolderTooDeep()
    out.push({ dirs: parts, file })
  }
  return out
}

/** The part of the File and Directory Entries API that a drop gives (`webkitGetAsEntry`). */
type Entry = {
  isFile: boolean
  isDirectory: boolean
  name: string
  file?: (ok: (f: File) => void, fail: (e: unknown) => void) => void
  createReader?: () => { readEntries: (ok: (entries: Entry[]) => void, fail: (e: unknown) => void) => void }
}

/** The deepest folder nesting that a folder upload reads (the app packer stops at 32, too). */
export const MAX_DEPTH = 32

/**
 * The most files and folders, together, that one folder upload takes. Each folder is one request
 * and each file one upload, one after the other: a tree of many thousands (empty folders included,
 * which the storage check does not see) would hold the tab for a long time and flood the space with
 * writes. A drop stops reading at this count; nothing is written before the check.
 */
export const MAX_ENTRIES = 10_000

/**
 * The entries of a drop, read at once: the browser empties `DataTransfer` after the event, so the
 * entries must be taken before the first `await`. Returns `null` when the drop holds no folder
 * (plain files go the usual way).
 */
export function dropEntries(dt: DataTransfer): Entry[] | null {
  const items = Array.from(dt.items ?? [])
  const entries: Entry[] = []
  for (const i of items) {
    if (i.kind !== 'file') continue
    const e = (i as unknown as { webkitGetAsEntry?: () => Entry | null }).webkitGetAsEntry?.()
    if (e) entries.push(e)
  }
  return entries.some((e) => e.isDirectory) ? entries : null
}

function readFile(e: Entry): Promise<File> {
  return new Promise((ok, fail) => e.file!(ok, fail))
}

/**
 * All entries of a folder: `readEntries` answers in batches until an empty one. One folder with more
 * than `MAX_ENTRIES` children stops the read (`FolderTooLarge`).
 */
async function readAll(e: Entry, signal?: AbortSignal): Promise<Entry[]> {
  const reader = e.createReader!()
  const all: Entry[] = []
  for (;;) {
    signal?.throwIfAborted()
    const batch = await new Promise<Entry[]>((ok, fail) => reader.readEntries(ok, fail))
    if (!batch.length) return all
    all.push(...batch)
    if (all.length > MAX_ENTRIES) throw new FolderTooLarge()
  }
}

/**
 * Walks dropped folders and files into folder entries. Folders without files are kept as empty
 * folders. Stops with `FolderTooDeep` or `FolderTooLarge` (more than `MAX_ENTRIES` files and
 * folders) as soon as it sees one, and with the signal's reason when `signal` aborts.
 */
export async function entriesFromDrop(entries: Entry[], signal?: AbortSignal): Promise<{ files: FolderEntry[]; emptyDirs: string[][] }> {
  const files: FolderEntry[] = []
  const emptyDirs: string[][] = []
  let seen = 0
  async function walk(e: Entry, dirs: string[]) {
    signal?.throwIfAborted()
    if (++seen > MAX_ENTRIES) throw new FolderTooLarge()
    if (e.isFile) {
      files.push({ dirs, file: await readFile(e) })
      return
    }
    if (!e.isDirectory) return
    const here = [...dirs, e.name]
    if (here.length > MAX_DEPTH) throw new FolderTooDeep()
    const children = await readAll(e, signal)
    if (!children.length) emptyDirs.push(here)
    for (const c of children) await walk(c, here)
  }
  for (const e of entries) await walk(e, [])
  return { files, emptyDirs }
}

/** A folder holds more than `MAX_ENTRIES` files and folders. */
export class FolderTooLarge extends Error {
  constructor() {
    super('folder has too many entries')
    this.name = 'FolderTooLarge'
  }
}

/** The files and folders of an upload, together (the count that `MAX_ENTRIES` limits). */
export function entryCount(files: FolderEntry[], emptyDirs: string[][] = []): number {
  return files.length + folderPaths(files, emptyDirs).length
}

/** A folder nests deeper than `MAX_DEPTH`. */
export class FolderTooDeep extends Error {
  constructor() {
    super('folder too deep')
    this.name = 'FolderTooDeep'
  }
}

/** Every folder that the upload needs, parents before children. */
export function folderPaths(files: FolderEntry[], emptyDirs: string[][] = []): string[][] {
  const seen = new Map<string, string[]>()
  for (const dirs of [...files.map((f) => f.dirs), ...emptyDirs]) {
    for (let i = 1; i <= dirs.length; i++) {
      const p = dirs.slice(0, i)
      seen.set(dirKey(p), p)
    }
  }
  return [...seen.values()].sort((a, b) => a.length - b.length || dirKey(a).localeCompare(dirKey(b)))
}

/** The plan limits that a folder upload checks before it starts (`getLimits`). */
export type UploadLimits = { maxFileBytes: number; storageBytes: number; usedBytes: number }

/** What the limits say about a folder: files over the file limit, and whether the rest fits. */
export type LimitCheck = {
  tooLarge: FolderEntry[]
  ok: FolderEntry[]
  totalBytes: number
  freeBytes: number
  fits: boolean
  /** The largest file of the plan; `null` when the limits are not known. */
  maxFileBytes: number | null
}

export function checkLimits(files: FolderEntry[], limits: UploadLimits | null): LimitCheck {
  const tooLarge = limits ? files.filter((f) => f.file.size > limits.maxFileBytes) : []
  const ok = limits ? files.filter((f) => f.file.size <= limits.maxFileBytes) : files
  const totalBytes = ok.reduce((n, f) => n + f.file.size, 0)
  const freeBytes = limits ? Math.max(0, limits.storageBytes - limits.usedBytes) : Number.POSITIVE_INFINITY
  return { tooLarge, ok, totalBytes, freeBytes, fits: totalBytes <= freeBytes, maxFileBytes: limits?.maxFileBytes ?? null }
}

/** The path of a file inside the upload, for lists and questions ("site/assets/app.css"). */
export function entryPath(e: FolderEntry): string {
  return [...e.dirs, e.file.name].join('/')
}
