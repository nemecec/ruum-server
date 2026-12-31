// Words for the states of apps and their deployments (docs/ux/apps/copy.md 3.9; README APP-3, APP-4,
// APP-13). People see steps, previews, versions and "Live"; never stages, deployments or
// environments.

import { shownName, type BadgeTone } from '../../ui'
import { currentIntl, t, type MessageKey } from '../../i18n'
import type { App, Deployment, LogRecord, Stage } from './api'
import { stepWaitingFor } from './stepErrors'

/** The people's name of each step (`AppDeploymentStage.name`). An unknown step keeps its code. */
const stepKeys: Record<string, MessageKey> = {
  unpack: 'apps.step.unpack',
  validate: 'apps.step.validate',
  build: 'apps.step.build',
  test: 'apps.step.test',
  bindings: 'apps.step.bindings',
  migrations: 'apps.step.migrations',
  image: 'apps.step.image',
  start: 'apps.step.start',
  check: 'apps.step.check',
  switch: 'apps.step.switch',
}

export function stepName(name: string): string {
  const key = stepKeys[name]
  return key ? t(key) : shownName(name)
}

/**
 * The steps that people see: a skipped step is left out (`build` and `test` of a static app, and
 * `test` always in step 3). A node22 app shows its build.
 */
export function visibleSteps(stages: Stage[]): Stage[] {
  return stages.filter((s) => s.state !== 'skipped')
}

/** The step that runs now, or the first that waits. */
export function currentStep(d: Deployment): Stage | undefined {
  return d.stages.find((s) => s.state === 'running') ?? d.stages.find((s) => s.state === 'pending')
}

export function failedStep(d: Deployment): Stage | undefined {
  return d.stages.find((s) => s.state === 'failed')
}

/** True while the steps of a deployment run: the page waits for its next state. */
export function isRunning(d: Deployment): boolean {
  return d.state === 'pending' || d.state === 'running'
}

/** Older servers omit the expiry. Their explicit deployment state still applies. */
export function withPreviewExpiry(d: Deployment): Deployment {
  if (d.environment === 'preview' && (d.state === 'ready' || isRunning(d)) &&
      'expires_at' in d && typeof d.expires_at === 'string' && Date.parse(d.expires_at) <= Date.now()) {
    return { ...d, state: 'expired', url: null }
  }
  return d
}

/** The badge of a deployment: a preview's state, or a version's when it is not plain. */
export function deploymentBadge(d: Deployment): { tone: BadgeTone; text: string } | null {
  switch (d.state) {
    case 'pending':
    case 'running': {
      const step = currentStep(d)
      return { tone: 'primary', text: step ? t('apps.badge.gettingReady.step', { step: stepName(step.name) }) : t('apps.badge.gettingReady') }
    }
    case 'ready':
      return { tone: 'success', text: t('apps.badge.ready') }
    case 'live':
      return { tone: 'success', text: t('apps.badge.live') }
    case 'failed': {
      const step = failedStep(d)
      return { tone: 'danger', text: step ? t('apps.badge.failed.step', { step: stepName(step.name) }) : t('apps.badge.failed') }
    }
    case 'expired':
      return { tone: 'neutral', text: t('apps.badge.ended') }
    case 'rolled_back':
      return { tone: 'warning', text: t('apps.badge.takenBack') }
    case 'superseded':
      return d.environment === 'preview' ? { tone: 'neutral', text: t('apps.badge.ended') } : null
    default:
      return { tone: 'neutral', text: shownName(d.state) }
  }
}

/** The badge of an app (`AppStatus.state`, APP-13: "Live", not "Ready"). */
export function appBadge(app: App): { tone: BadgeTone; text: string } {
  switch (app.status.state) {
    case 'provisioning':
      return { tone: 'neutral', text: t('apps.status.notLive') }
    case 'ready':
      return { tone: 'success', text: t('apps.badge.live') }
    case 'updating':
      return { tone: 'primary', text: t('apps.status.publishing') }
    case 'degraded':
      return { tone: 'warning', text: t('apps.status.attention') }
    case 'suspended':
      return { tone: 'warning', text: t('apps.status.paused') }
    case 'failed':
      return { tone: 'danger', text: t('apps.status.failed') }
    default:
      return { tone: 'neutral', text: shownName(app.status.state) }
  }
}

/**
 * The version numbers of the live deployments: each publish (and each Go back) is a version of the
 * app node, numbered from the oldest (APP-3). `live` is every live deployment, newest first.
 */
export function versionNumbers(live: Deployment[]): Map<string, number> {
  const ordered = live.filter((d) => d.environment === 'live').sort((a, b) => a.created_at.localeCompare(b.created_at))
  return new Map(ordered.map((d, i) => [d.id, i + 1]))
}

/** The name of a preview as shown: its label with hidden characters marked, else "Preview of 14:05". */
export function previewName(d: Deployment, time: (iso: string) => string): string {
  // Marked as it is, never trimmed first: two labels that differ only at an end look different.
  return d.label?.trim() ? shownName(d.label) : t('apps.preview.unnamed', { time: time(d.created_at) })
}

// Step progress (card UX-4, docs/ux/apps/components.md 4.30, rule R5): numbers, times, the summary
// line and the log grouped by step.

/**
 * The steps to show before the first answer of the server: a static app without bindings
 * (ruum-core `stages::initial`), all waiting. The page never shows a blank frame (R5).
 */
export const FIRST_STEPS: Stage[] = ['unpack', 'validate', 'image', 'start', 'check'].map((name) => ({
  name: name as Stage['name'],
  state: 'pending',
  message: null,
  error: null,
  started_at: null,
  finished_at: null,
}))

const stateLabelKeys: Record<Stage['state'], MessageKey> = {
  pending: 'apps.stepState.a11y.pending',
  running: 'apps.stepState.a11y.running',
  done: 'apps.stepState.a11y.done',
  failed: 'apps.stepState.a11y.failed',
  skipped: 'apps.stepState.a11y.skipped',
}

/** The state of a step in words, for screen readers ("done", "running", "waiting"). */
export function stepStateLabel(state: Stage['state']): string {
  return t(stateLabelKeys[state] ?? 'apps.stepState.a11y.pending')
}

function ms(iso: string | null | undefined): number | null {
  if (!iso) return null
  const v = Date.parse(iso)
  return Number.isNaN(v) ? null : v
}

/** "under 1 s", "48 s", "2 min 5 s". */
export function formatDuration(millis: number): string {
  if (millis < 1000) return t('apps.duration.underSecond')
  const all = Math.round(millis / 1000)
  if (all < 60) return t('apps.duration.seconds', { n: all })
  return t('apps.duration.minutes', { m: Math.floor(all / 60), s: all % 60 })
}

/**
 * The time of a step: how long a finished step took, or how long the running one runs so far
 * (`now`). Nothing for a step that did not start.
 */
export function stepTime(s: Stage, now: number): string | null {
  const start = ms(s.started_at)
  if (start === null) return null
  // A running step counts from 1 s: "running for under 1 s so far" does not read well.
  if (s.state === 'running') return t('apps.step.elapsed', { time: formatDuration(Math.max(1000, now - start)) })
  const end = ms(s.finished_at)
  if (end === null) return null
  return formatDuration(Math.max(0, end - start))
}

/** How long the whole run took: from the deployment's start to the last finished step. */
export function runTime(d: Deployment): number | null {
  const start = ms(d.created_at)
  const ends = d.stages.map((s) => ms(s.finished_at)).filter((x): x is number => x !== null)
  if (start === null || ends.length === 0) return null
  return Math.max(0, Math.max(...ends) - start)
}

/**
 * The one summary line above the steps (a `role="status"` region): "Step 3 of 6: Building…" while
 * they run, then "Ready to try, took 48 s", "All steps done, took 48 s" or "Failed at step 4:
 * Starting". It changes only when a step changes, so a screen reader hears each step once.
 */
export function stepSummary(d: Deployment, steps: Stage[]): string {
  const total = steps.length
  const failed = steps.findIndex((s) => s.state === 'failed')
  if (d.state === 'failed' || failed >= 0) {
    if (failed < 0) return t('apps.badge.failed')
    return t('apps.steps.summary.failed', { n: failed + 1, step: stepName(steps[failed].name) })
  }
  if (isRunning(d)) {
    // No build slot of the space is free yet (card LIM-1).
    if (!steps.some((s) => s.state === 'running') && steps.some((s) => stepWaitingFor(s) !== null)) {
      return t('apps.steps.summary.waiting')
    }
    let i = steps.findIndex((s) => s.state === 'running')
    if (i < 0) i = steps.findIndex((s) => s.state === 'pending')
    if (i < 0) i = total - 1
    return t('apps.steps.summary.running', { n: i + 1, total, step: stepName(steps[i]?.name ?? '') })
  }
  const took = runTime(d)
  if (d.environment === 'preview' && d.state === 'ready') {
    return took === null ? t('apps.badge.ready') : t('apps.steps.summary.ready', { time: formatDuration(took) })
  }
  return took === null ? t('apps.steps.summary.done.plain') : t('apps.steps.summary.done', { time: formatDuration(took) })
}

/** The log records oldest first. The server sends them newest first; equal times keep the order the steps wrote them. */
export function oldestFirst(items: LogRecord[]): LogRecord[] {
  return [...items].reverse().sort((a, b) => (ms(a.at) ?? 0) - (ms(b.at) ?? 0))
}

export type LogGroup = { step: Stage | null; n: number | null; lines: LogRecord[] }

/**
 * The log records under the step that wrote them, oldest first. A record names no step, so it
 * goes to the first step that ran at its time (from `started_at` to `finished_at`), else to the
 * last step that had started by then (the app's own lines of its first start go to "Starting" or
 * later). A record before any step goes to a group of its own (`step: null`) at the top.
 */
export function groupLog(items: LogRecord[], steps: Stage[]): LogGroup[] {
  const groups: LogGroup[] = steps.map((s, i) => ({ step: s, n: i + 1, lines: [] }))
  const other: LogGroup = { step: null, n: null, lines: [] }
  for (const r of oldestFirst(items)) {
    const at = ms(r.at) ?? 0
    let index = steps.findIndex((s) => {
      const start = ms(s.started_at)
      const end = ms(s.finished_at)
      return start !== null && start <= at && (end === null || at <= end)
    })
    if (index < 0) {
      for (let i = steps.length - 1; i >= 0; i--) {
        const start = ms(steps[i].started_at)
        if (start !== null && start <= at) {
          index = i
          break
        }
      }
    }
    if (index < 0) other.lines.push(r)
    else groups[index].lines.push(r)
  }
  return [other, ...groups].filter((g) => g.lines.length > 0)
}

/** "14:35:07": a log time with seconds, in the person's locale. */
export function formatLogTime(iso: string): string {
  return currentIntl().formatTime(new Date(iso), { hour: 'numeric', minute: '2-digit', second: '2-digit' })
}
