// What Ruum did after the last publish, and why an always-on app does not run now (card U-W3C;
// docs/ux/apps/README.md APP-15; docs/design-proposals/2026-12-22-automatic-rollback.md 4.6). The
// server decides and sends codes (`App.release_watch`, `AppStatus.reason`); this page says them in
// plain words. An app that nothing happened to shows nothing.

import { useId, type ReactNode } from 'react'
import { Link } from 'react-router'
import { useApi } from '../../api/useApi'
import { Actor } from '../../app/names'
import { tenantPath } from '../../app/tenant'
import { formatDate, formatWhenInline } from '../../components/format'
import { Actions, Button, Note, Stack, Text } from '../../ui'
import { t } from '../../i18n'
import { getIssue, issuePath } from '../issues/api'
import { isOpenStatus } from '../issues/helpers'
import type { App, Deployment } from './api'

type Watch = NonNullable<App['release_watch']>

/** The live versions between `target` and `bad`: going back leaves them out. Their numbers follow one another. */
export function skippedVersions(numbers: Map<string, number>, target: string | null, bad: string): { first: number; last: number; count: number } | null {
  const from = target === null ? undefined : numbers.get(target)
  const to = numbers.get(bad)
  if (from === undefined || to === undefined || to - from < 2) return null
  return { first: from + 1, last: to - 1, count: to - from - 1 }
}

/** A version that an automatic rollback made: an app never publishes in another way. */
export function byRuum(d: Deployment): boolean {
  return d.environment === 'live' && d.created_by.actor.kind === 'app'
}

/** Who published a version: a person, an agent, or Ruum when it went back by itself. */
export function PublishedBy({ d }: { d: Deployment }) {
  return byRuum(d) ? <span>{t('apps.release.byRuum')}</span> : <Actor pair={d.created_by} />
}

/** True when a person can publish this version again (the same rule as its button in Versions). */
function canGoLive(d: Deployment | undefined): d is Deployment {
  return d !== undefined && !d.reclaimed_at && (d.state === 'superseded' || d.state === 'rolled_back')
}

type ReleaseNoteProps = {
  app: App
  deployments: Deployment[]
  numbers: Map<string, number>
  tenantId: string
  /**
   * Opens the dialog that makes an older version live again. `tablesMayDiffer`: Ruum did not go back
   * by itself because of the tables, so the dialog must say it too.
   */
  onGoBack: (d: Deployment, tablesMayDiffer: boolean) => void
}

/** The banner of the last publish: Ruum went back, suggests it, or could not do it. */
export function ReleaseNote(props: ReleaseNoteProps) {
  const watch = props.app.release_watch
  // `watching`: no problem so far.
  if (!watch || watch.state === 'watching') return null
  return <WatchNote key={`${watch.deployment_id}:${watch.state}`} {...props} watch={watch} />
}

function WatchNote({ app, deployments, numbers, tenantId, onGoBack, watch }: ReleaseNoteProps & { watch: Watch }) {
  const titleId = useId()
  // The person may not see the issue, or it is gone: then there is no link to it.
  const issue = useApi(
    () => (watch.issue_id ? getIssue(watch.issue_id).catch(() => null) : Promise.resolve(null)),
    [tenantId, watch.issue_id],
  )
  const n = numbers.get(watch.deployment_id)
  if (n === undefined) return null
  if (watch.state === 'suggested') {
    // A suggestion ends when its issue is closed (proposal 4.6); the server leaves that to the page.
    if (issue.loading && issue.data === undefined) return null
    if (issue.data && !isOpenStatus(issue.data.content.status)) return null
  }
  const find = (id: string | null) => (id === null ? undefined : deployments.find((d) => d.id === id))
  const target = find(watch.target_deployment_id)
  const targetNumber = target && numbers.get(target.id)
  const skipped = skippedVersions(numbers, watch.target_deployment_id, watch.deployment_id)
  const wentBack = watch.state === 'rolled_back'
  const known = wentBack || watch.state === 'suggested' || watch.state === 'migration_blocked' || watch.state === 'rollback_blocked'
  const canPublish = Boolean(app.my_permissions?.publish)
  // After going back: the version that Ruum took back. Else: the earlier version that works.
  const choice = wentBack ? find(watch.deployment_id) : target
  const choiceNumber = choice && numbers.get(choice.id)
  const liveNumber = app.live_deployment ? numbers.get(app.live_deployment.id) : undefined

  let title: string
  if (wentBack) {
    const when = formatWhenInline(watch.at)
    title = targetNumber === undefined ? t('apps.release.wentBack.unknown', { when }) : t('apps.release.wentBack', { n: targetNumber, when })
  } else if (!known) title = t('apps.release.other', { n })
  // Ruum could not finish its watch: it saw no problem, and it cannot say that there is none.
  else if (watch.state === 'rollback_blocked' && watch.signal === null) title = t('apps.release.unsure', { n })
  else title = t('apps.release.problem', { n })

  const lines: ReactNode[] = []
  if (watch.signal !== null || (known && watch.state !== 'rollback_blocked')) lines.push(t('apps.release.why', { signal: watch.signal ?? 'other', n }))
  if (wentBack) {
    if (liveNumber !== undefined && targetNumber !== undefined) lines.push(t('apps.release.liveNow', { target: targetNumber, live: liveNumber }))
    if (skipped) lines.push(t('apps.release.skipped', skipped))
  } else if (known) {
    if (watch.state === 'suggested') lines.push(t('apps.release.suggested'))
    else if (watch.state === 'migration_blocked') lines.push(t('apps.release.migration'))
    else lines.push(issue.data ? t('apps.release.blockedIssue') : t('apps.release.blocked'))
    if (targetNumber === undefined) lines.push(t('apps.release.noTarget'))
    else if (skipped) lines.push(t('apps.release.skips', skipped))
  }

  return (
    <section aria-labelledby={titleId}>
      <Note tone="warning">
        <Stack gap={2}>
          <Text id={titleId} weight="strong" title={formatDate(watch.at)}>
            {title}
          </Text>
          {lines.map((line, i) => (
            <Text key={i}>{line}</Text>
          ))}
          <Actions align="start">
            {known && canPublish && canGoLive(choice) && choiceNumber !== undefined && (
              <Button variant={wentBack ? 'secondary' : 'primary'} onClick={() => onGoBack(choice, watch.state === 'migration_blocked')}>
                {wentBack ? t('apps.release.publishAgain', { n: choiceNumber }) : t('apps.release.goBack', { n: choiceNumber })}
              </Button>
            )}
            {issue.data && <Link to={issuePath(tenantId, issue.data.node.id)}>{t('apps.release.issue')}</Link>}
            <Link to={tenantPath(tenantId, 'apps', app.node.id, 'versions')}>{t('apps.release.versions')}</Link>
          </Actions>
        </Stack>
      </Note>
    </section>
  )
}

/**
 * Why the live version of an always-on app does not run now (`AppStatus.reason`, card LR-5b). The
 * server's own message is English, so it is not shown; people without `edit` get no cause.
 */
export function AlwaysOnNote({ app }: { app: App }) {
  const { reason, state } = app.status
  const edit = app.my_permissions?.deploy ? 'yes' : 'no'
  if (reason === 'always_on_backoff') return <Note tone="warning">{t('apps.alwaysOn.backoff', { edit })}</Note>
  if (reason !== 'always_on_waiting') return null
  // `degraded`: every place of the space is taken (the server says it to people with `edit` only).
  if (state === 'degraded') return <Note tone="warning">{t('apps.alwaysOn.full')}</Note>
  return <Note>{t('apps.alwaysOn.waiting', { edit })}</Note>
}
