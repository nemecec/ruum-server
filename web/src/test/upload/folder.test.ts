import { describe, expect, it } from 'vitest'
import {
  checkLimits,
  dirKey,
  dropEntries,
  entriesFromDrop,
  entriesFromPicker,
  entryCount,
  entryPath,
  folderPaths,
  FolderTooDeep,
  FolderTooLarge,
  MAX_DEPTH,
  MAX_ENTRIES,
} from '../../upload/folder'

/** A file as the folder picker gives it: its path from the picked folder in `webkitRelativePath`. */
function picked(path: string, body = 'x'): File {
  const f = new File([body], path.split('/').pop()!)
  Object.defineProperty(f, 'webkitRelativePath', { value: path })
  return f
}

type FakeEntry = {
  isFile: boolean
  isDirectory: boolean
  name: string
  file?: (ok: (f: File) => void) => void
  createReader?: () => { readEntries: (ok: (e: FakeEntry[]) => void) => void }
}

function fileEntry(name: string, body = 'x'): FakeEntry {
  return { isFile: true, isDirectory: false, name, file: (ok) => ok(new File([body], name)) }
}

/** A folder entry whose reader answers in batches of two, then an empty batch, like the browser. */
function dirEntry(name: string, children: FakeEntry[]): FakeEntry {
  return {
    isFile: false,
    isDirectory: true,
    name,
    createReader: () => {
      let i = 0
      return {
        readEntries: (ok) => {
          const batch = children.slice(i, i + 2)
          i += 2
          ok(batch)
        },
      }
    },
  }
}

describe('folder uploads', () => {
  it('reads the paths of a folder picker', () => {
    const entries = entriesFromPicker([picked('site/app.yaml'), picked('site/assets/app.css'), picked('site/index.html')])
    expect(entries.map(entryPath)).toEqual(['site/app.yaml', 'site/assets/app.css', 'site/index.html'])
    expect(entries[1].dirs).toEqual(['site', 'assets'])
  })

  it('lists every folder once, parents first, also empty ones', () => {
    const entries = entriesFromPicker([picked('site/assets/img/a.png'), picked('site/b.txt')])
    expect(folderPaths(entries, [['site', 'empty']]).map(dirKey)).toEqual(['site', 'site/assets', 'site/empty', 'site/assets/img'])
  })

  it('walks a dropped folder, in batches, and keeps empty folders', async () => {
    const tree = dirEntry('site', [fileEntry('app.yaml'), dirEntry('assets', [fileEntry('a.css'), fileEntry('b.css'), fileEntry('c.css')]), dirEntry('empty', [])])
    const { files, emptyDirs } = await entriesFromDrop([tree as never])
    expect(files.map(entryPath).sort()).toEqual(['site/app.yaml', 'site/assets/a.css', 'site/assets/b.css', 'site/assets/c.css'])
    expect(emptyDirs).toEqual([['site', 'empty']])
  })

  it('stops at the deepest nesting the platform packs', async () => {
    let tree = dirEntry('d0', [fileEntry('x')])
    for (let i = 1; i <= MAX_DEPTH; i++) tree = dirEntry(`d${i}`, [tree])
    await expect(entriesFromDrop([tree as never])).rejects.toBeInstanceOf(FolderTooDeep)
  })

  it('takes a drop as a folder upload only when it holds a folder', () => {
    const item = (e: FakeEntry) => ({ kind: 'file', webkitGetAsEntry: () => e })
    const withDir = { items: [item(fileEntry('a.txt')), item(dirEntry('site', []))] } as unknown as DataTransfer
    const filesOnly = { items: [item(fileEntry('a.txt'))] } as unknown as DataTransfer
    expect(dropEntries(withDir)).toHaveLength(2)
    expect(dropEntries(filesOnly)).toBeNull()
  })

  it('checks the largest file and the free storage of the plan', () => {
    const entries = entriesFromPicker([picked('s/small.txt', 'ab'), picked('s/big.bin', 'abcdefghij')])
    const check = checkLimits(entries, { maxFileBytes: 5, storageBytes: 100, usedBytes: 99 })
    expect(check.tooLarge.map(entryPath)).toEqual(['s/big.bin'])
    expect(check.ok.map(entryPath)).toEqual(['s/small.txt'])
    expect(check.fits).toBe(false)
    expect(check.freeBytes).toBe(1)
    expect(checkLimits(entries, null)).toMatchObject({ tooLarge: [], fits: true, maxFileBytes: null })
  })

  it('stops a picked folder deeper than the nesting limit, as a drop', () => {
    const deep = Array.from({ length: MAX_DEPTH + 1 }, (_, i) => `d${i}`).join('/')
    expect(() => entriesFromPicker([picked(`${deep}/x.txt`)])).toThrow(FolderTooDeep)
    const ok = Array.from({ length: MAX_DEPTH }, (_, i) => `d${i}`).join('/')
    expect(entriesFromPicker([picked(`${ok}/x.txt`)])).toHaveLength(1)
  })

  it('stops a picked folder with more files than one upload takes', () => {
    const many = { length: MAX_ENTRIES + 1 } as ArrayLike<File>
    expect(() => entriesFromPicker(many)).toThrow(FolderTooLarge)
  })

  it('stops reading a drop at the entry limit, also with empty folders only', async () => {
    // Empty folders carry no bytes: only the count stops them.
    const empties = Array.from({ length: MAX_ENTRIES + 5 }, (_, i) => dirEntry(`e${i}`, []))
    await expect(entriesFromDrop([dirEntry('site', empties) as never])).rejects.toBeInstanceOf(FolderTooLarge)
    const wide = Array.from({ length: MAX_ENTRIES + 1 }, (_, i) => dirEntry(`e${i}`, []))
    await expect(entriesFromDrop(wide as never[])).rejects.toBeInstanceOf(FolderTooLarge)
  })

  it('counts files and folders together, and stops a drop when asked', async () => {
    const entries = entriesFromPicker([picked('site/assets/a.css'), picked('site/b.txt')])
    expect(entryCount(entries, [['site', 'empty']])).toBe(5)
    const stop = new AbortController()
    stop.abort()
    await expect(entriesFromDrop([dirEntry('site', [fileEntry('a')]) as never], stop.signal)).rejects.toMatchObject({ name: 'AbortError' })
  })
})
