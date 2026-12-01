// The data of the app pages (card UI-APPS): the app and its deployments, loaded again every few
// seconds while something runs, and the name of a deployment ("Version 12", or a preview's label).

import { useEffect } from 'react'
import { useApi } from '../../api/useApi'
import { formatTime } from '../../components/format'
import { t } from '../../i18n'
import { getApp, listDeployments, type App, type Deployment } from './api'
import { isRunning, previewName } from './status'

/** Every deployment of the app, newest first (a few pages at most: previews end after 7 days). */
async function allDeployments(appId: string): Promise<Deployment[]> {
  const out: Deployment[] = []
  let cursor: string | undefined
  for (let i = 0; i < 10; i++) {
    const page = await listDeployments(appId, cursor)
    out.push(...page.items)
    if (!page.next_cursor) break
    cursor = page.next_cursor
  }
  return out
}

export type AppData = { app: App; deployments: Deployment[] }

/** The app and its deployments; while something runs, they load again every few seconds. */
export function useAppData(appId: string) {
  const state = useApi(async (): Promise<AppData> => {
    const [app, deployments] = await Promise.all([getApp(appId), allDeployments(appId)])
    return { app, deployments }
  }, [appId])
  const busy = state.data && (state.data.app.status.state === 'updating' || state.data.deployments.some(isRunning))
  const { reload } = state
  useEffect(() => {
    if (!busy || state.loading) return
    const id = setTimeout(reload, 3000)
    return () => clearTimeout(id)
  }, [busy, state.loading, reload, state.data])
  return state
}

/** The name of a deployment in lists and titles: "Version 12", or the preview's label. */
export function deploymentTitle(d: Deployment, numbers: Map<string, number>): string {
  if (d.environment === 'live') return t('apps.fact.version', { n: numbers.get(d.id) ?? 1 })
  return previewName(d, formatTime)
}
