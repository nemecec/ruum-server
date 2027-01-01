// The data of the app pages (card UI-APPS): the app and its deployments, loaded again every few
// seconds while something runs, and the name of a deployment ("Version 12", or a preview's label).

import { useEffect, useState } from 'react'
import { useApi, type ApiState } from '../../api/useApi'
import { formatTime } from '../../components/format'
import { t } from '../../i18n'
import { isNoAccess } from '../files/api'
import { getApp, listDeployments, type App, type Deployment } from './api'
import { isRunning, previewName, withPreviewExpiry } from './status'

/** The newest previews that every app page reads (one page), and the size of an older page. */
export const PREVIEW_LIMIT = 200

/**
 * The most older pages that the list of open previews looks through (P-159). The server cannot
 * list only the open previews yet, so an older one is found by reading the ended ones before it.
 * With an `open` filter on `listAppDeployments` this constant and {@link useOlderOpenPreviews} go.
 */
export const MAX_OLDER_PREVIEW_PAGES = 5

/** A stop for the loop over the pages of live versions, on bad data only (1000 versions a page). */
const MAX_LIVE_PAGES = 1000

/**
 * Every live deployment of the app, all pages. Version numbers count them from the oldest, so the
 * list must be complete; there are few (one per publish), unlike previews.
 */
async function liveDeployments(appId: string): Promise<Deployment[]> {
  const out: Deployment[] = []
  let cursor: string | undefined
  for (let i = 0; i < MAX_LIVE_PAGES; i++) {
    const page = await listDeployments(appId, { environment: 'live', cursor, limit: 1000 })
    out.push(...page.items)
    if (!page.next_cursor) break
    cursor = page.next_cursor
  }
  return out
}

/** A preview that a person can still open, or that is being made. */
export function isOpenPreview(d: Deployment): boolean {
  return d.environment === 'preview' && (d.state === 'ready' || isRunning(d))
}

/**
 * The open previews behind the newest page, for the list of open previews only: it reads at most
 * {@link MAX_OLDER_PREVIEW_PAGES} pages, once, not at each poll. `more`: the history goes on.
 */
export function useOlderOpenPreviews(appId: string, from: string | null): ApiState<{ items: Deployment[]; more: boolean }> {
  return useApi(async () => {
    const items: Deployment[] = []
    let cursor = from
    for (let i = 0; cursor && i < MAX_OLDER_PREVIEW_PAGES; i++) {
      const page = await listDeployments(appId, { environment: 'preview', cursor, limit: PREVIEW_LIMIT })
      items.push(...page.items.map(withPreviewExpiry).filter(isOpenPreview))
      cursor = page.next_cursor ?? null
    }
    return { items, more: cursor !== null }
  }, [appId, from])
}

export type AppData = {
  app: App
  /** The newest previews and every live version, newest first. */
  deployments: Deployment[]
  /** The cursor of the previews before those, or null: see {@link useOlderOpenPreviews}. */
  olderPreviews: string | null
}

export type AppDataState = ApiState<AppData> & {
  /** A failed reload while the page already shows data: the page keeps the data and says so. */
  staleError: unknown
  /** The app when it answered, also when its deployments did not: the title of the failed page. */
  knownApp: App | undefined
}

/**
 * The app and its deployments. While something runs they load again every few seconds, unless
 * `poll` is false (the page of one deployment follows it with its own waiting read). A failed
 * reload keeps the data on the page (`staleError`), so an open dialog stays open.
 */
export function useAppData(appId: string, { poll = true }: { poll?: boolean } = {}): AppDataState {
  const [known, setKnown] = useState<App>()
  const state = useApi(async (): Promise<AppData> => {
    const reading = getApp(appId)
    reading.then(setKnown, (e) => {
      if (isNoAccess(e)) setKnown(undefined)
    })
    const [app, live, previews] = await Promise.all([reading, liveDeployments(appId), listDeployments(appId, { environment: 'preview', limit: PREVIEW_LIMIT })])
    const deployments = [...previews.items.map(withPreviewExpiry), ...live].sort((a, b) => b.created_at.localeCompare(a.created_at))
    return { app, deployments, olderPreviews: previews.next_cursor ?? null }
  }, [appId])
  const busy = state.data && (state.data.app.status.state === 'updating' || state.data.deployments.some(isRunning))
  const { reload } = state
  useEffect(() => {
    if (!poll || !busy || state.loading) return
    const id = setTimeout(reload, 3000)
    return () => clearTimeout(id)
  }, [poll, busy, state.loading, reload, state.data])
  const stale = state.data !== undefined && Boolean(state.error)
  return { ...state, error: stale ? undefined : state.error, staleError: stale ? state.error : undefined, knownApp: known?.node.id === appId ? known : undefined }
}

/** The name of a deployment in lists and titles: "Version 12", or the preview's label. */
export function deploymentTitle(d: Deployment, numbers: Map<string, number>): string {
  if (d.environment === 'live') return t('apps.fact.version', { n: numbers.get(d.id) ?? 1 })
  return previewName(d, formatTime)
}
