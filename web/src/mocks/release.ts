// What the automatic rollback leaves behind, as the server answers it (card U-W3C; ruum-core
// `apps/rollback.rs`, `ReleaseWatch::of`): the live versions, `App.release_watch` and its issue. The
// tests call it; in the browser `?mockRelease=suggested` on a page load does.

import type { Schemas } from '../api/client'
import { appIds, appState } from './apps'
import { byUser, ids } from './db'
import { addMockIssue } from './issues'

type Watch = Schemas['AppReleaseWatch']
type Deployment = Schemas['AppDeployment']

export const MOCK_RELEASES = ['rolled_back', 'suggested', 'migration_blocked', 'rollback_blocked'] as const
export type MockRelease = (typeof MOCK_RELEASES)[number]

export const releaseIds = {
  skipped: '0190a000-0000-7000-8000-000000000641',
  bad: '0190a000-0000-7000-8000-000000000642',
  back: '0190a000-0000-7000-8000-000000000643',
  issue: '0190a000-0000-7000-8000-000000000f41',
}

const titles: Record<MockRelease, string> = {
  rolled_back: 'Automatic rollback: high 5xx error rate after publish',
  suggested: 'The new version has a problem; you can go back: high 5xx error rate after publish',
  migration_blocked: 'Automatic rollback skipped (migrations applied): high 5xx error rate after publish',
  rollback_blocked: 'The new version has a problem and stays live: live app crashed after publish',
}

/**
 * "Garden planner" after a publish with a problem. Version 2 works; version 3 was replaced within
 * minutes, so nothing shows that it works; version 4 has the problem. After `rolled_back`, version
 * 5 is a copy of version 2 that the app itself made live.
 */
export function mockRelease(state: MockRelease, change: Partial<Watch> = {}): Watch {
  const s = appState(appIds.app)
  const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString()
  const good = s.deployments.find((d) => d.id === appIds.live2)!
  const copy = (id: string, at: string, p: Partial<Deployment>): Deployment => ({
    ...structuredClone(good),
    id,
    version_id: id,
    created_by: byUser(),
    created_at: at,
    published_at: at,
    ...p,
  })
  good.state = 'superseded'
  const bad = copy(releaseIds.bad, ago(130), {
    state: state === 'rolled_back' ? 'rolled_back' : 'live',
    label: 'Faster list',
    migrations: state === 'migration_blocked' ? [{ binding: 'plants', database_id: '0190a000-0000-7000-8000-000000000601', name: '0004_add_beds', status: 'applied' }] : [],
  })
  s.deployments.unshift(bad, copy(releaseIds.skipped, ago(135), { state: 'superseded', label: 'New colours' }))
  s.liveId = bad.id
  if (state === 'rolled_back') {
    const actor = { kind: 'app', id: appIds.app, display_name: 'Garden planner' } as const
    s.deployments.unshift(copy(releaseIds.back, ago(120), { state: 'live', created_by: { actor, on_behalf_of: null } }))
    s.liveId = releaseIds.back
  }
  addMockIssue({
    id: releaseIds.issue,
    parentId: ids.teamRoot,
    content: {
      title: titles[state],
      status: 'open',
      source: 'monitoring',
      template_ref: { template_id: 'gallery:issue-error', version: '1.0.0' },
      fields: { error_type: 'AutoRollback', environment: 'live', severity: 'high' },
      body: '',
      assignee: null,
      links: { app_id: appIds.app, deployment_id: bad.id },
      muted_until: null,
    },
  })
  const watch: Watch = {
    deployment_id: bad.id,
    state,
    signal: state === 'rollback_blocked' ? 'crashes' : 'error_rate',
    // The server names no target when the version stays live after a crash (`left_live`).
    target_deployment_id: state === 'rollback_blocked' ? null : good.id,
    issue_id: releaseIds.issue,
    at: ago(120),
    ...change,
  }
  s.releaseWatch = { watch, live: s.liveId }
  return watch
}
