// Words for the states of apps and their deployments (docs/ux/apps/copy.md 3.9; README APP-3, APP-4,
// APP-13). People see steps, previews, versions and "Live"; never stages, deployments or
// environments.

import type { BadgeTone } from '../../ui'
import { t, type MessageKey } from '../../i18n'
import type { App, Deployment, Stage } from './api'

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
  return key ? t(key) : name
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
      return { tone: 'neutral', text: d.state }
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
      return { tone: 'neutral', text: app.status.state }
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

/** The name of a preview: its label, else "Preview of 14:05" (names table). */
export function previewName(d: Deployment, time: (iso: string) => string): string {
  return d.label?.trim() || t('apps.preview.unnamed', { time: time(d.created_at) })
}
