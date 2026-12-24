// The data of the app pages (card UI-APPS): the app and its deployments, loaded again every few
// seconds while something runs, and the name of a deployment ("Version 12", or a preview's label).

import { useEffect } from 'react'
import { useApi, type ApiState } from '../../api/useApi'
import { formatTime } from '../../components/format'
import { t } from '../../i18n'
import { getApp, listDeployments, type App, type Deployment } from './api'
import { isRunning, previewName, withPreviewExpiry } from './status'

/** Page size and number of recent previews kept regardless of state. */
export const PREVIEW_LIMIT = 200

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

/** Keep one page of history plus open previews on later pages. */
async function recentPreviews(appId: string): Promise<Deployment[]> {
  const first = await listDeployments(appId, { environment: 'preview', limit: PREVIEW_LIMIT })
  const previews = new Map(first.items.map((d) => [d.id, withPreviewExpiry(d)]))
  let cursor = first.next_cursor
  const seen = new Set<string>()
  while (cursor && !seen.has(cursor)) {
    seen.add(cursor)
    const page = await listDeployments(appId, { environment: 'preview', cursor, limit: PREVIEW_LIMIT })
    for (const item of page.items) {
      const d = withPreviewExpiry(item)
      if (previews.has(d.id) || d.state === 'ready' || isRunning(d)) previews.set(d.id, d)
    }
    cursor = page.next_cursor
  }
  return [...previews.values()]
}

export type AppData = {
  app: App
  /** The newest previews and every live version, newest first. */
  deployments: Deployment[]
}

export type AppDataState = ApiState<AppData> & {
  /** A failed reload while the page already shows data: the page keeps the data and says so. */
  staleError: unknown
}

/**
 * The app and its deployments. While something runs they load again every few seconds, unless
 * `poll` is false (the page of one deployment follows it with its own waiting read). A failed
 * reload keeps the data on the page (`staleError`), so an open dialog stays open.
 */
export function useAppData(appId: string, { poll = true }: { poll?: boolean } = {}): AppDataState {
  const state = useApi(async (): Promise<AppData> => {
    const [app, live, previews] = await Promise.all([getApp(appId), liveDeployments(appId), recentPreviews(appId)])
    const deployments = [...previews, ...live].sort((a, b) => b.created_at.localeCompare(a.created_at))
    return { app, deployments }
  }, [appId])
  const busy = state.data && (state.data.app.status.state === 'updating' || state.data.deployments.some(isRunning))
  const { reload } = state
  useEffect(() => {
    if (!poll || !busy || state.loading) return
    const id = setTimeout(reload, 3000)
    return () => clearTimeout(id)
  }, [poll, busy, state.loading, reload, state.data])
  const stale = state.data !== undefined && Boolean(state.error)
  return { ...state, error: stale ? undefined : state.error, staleError: stale ? state.error : undefined }
}

/** The name of a deployment in lists and titles: "Version 12", or the preview's label. */
export function deploymentTitle(d: Deployment, numbers: Map<string, number>): string {
  if (d.environment === 'live') return t('apps.fact.version', { n: numbers.get(d.id) ?? 1 })
  return previewName(d, formatTime)
}
