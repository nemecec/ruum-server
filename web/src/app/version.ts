// The version of the web app in this tab, and the version that the edge serves now (design 12.7,
// decision 42; card APP-1). Each build has a version (`__RUUM_WEB_VERSION__`, set by vite.config.ts
// from `RUUM_WEB_VERSION`, else made at build time), and the build writes it to `/version.json`
// next to index.html. The edge serves that file and index.html with `Cache-Control: no-cache`, so a
// check always sees the live release. A tab that sees another version offers to reload.

declare const __RUUM_WEB_VERSION__: string | undefined

/** The version of the web app in this tab. */
export const WEB_VERSION: string = typeof __RUUM_WEB_VERSION__ === 'string' ? __RUUM_WEB_VERSION__ : 'dev'

/** Where the live version is. */
export const VERSION_PATH = '/version.json'

/** The version that the edge serves now, or `null` when it cannot be read (offline, an old edge). */
export async function fetchLiveVersion(): Promise<string | null> {
  try {
    const res = await fetch(VERSION_PATH, { cache: 'no-store', credentials: 'omit', headers: { accept: 'application/json' } })
    if (!res.ok) return null
    const body: unknown = await res.json()
    const version = (body as { version?: unknown } | null)?.version
    return typeof version === 'string' && version.length > 0 && version.length <= 200 ? version : null
  } catch {
    return null
  }
}

let holds = 0

/**
 * Keeps the tab from reloading by itself (uploads that run). Returns the release. The notice still
 * shows; only the automatic reload at the next page change waits.
 */
export function holdReload(): () => void {
  holds += 1
  let released = false
  return () => {
    if (released) return
    released = true
    holds -= 1
  }
}

/** True while something holds the automatic reload. */
export function reloadHeld(): boolean {
  return holds > 0
}
