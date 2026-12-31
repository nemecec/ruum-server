// The people's copy of a failed deployment step (card P-142, copy.md 3.9 "Step errors"): what went
// wrong and what to do, in plain words, from the step's `AppStageError`.
//
// The API gives a failed step its `code` (an `ErrorCode`), a `hint` and `details`; the server's
// own reason (`build_unavailable`, `crashed`, ...) goes only into the event
// `app.deployment_failed`. So this file reads the reason back from the step name, the code, the
// hint and the typed fields of `details` (`runtime_error`, `exit_code`). Where the server sends the
// same fields for several reasons, they share one message. The server writes these failures in
// ruum-core `apps/deployments/stages.rs` (static apps, bindings), `preview_migrations.rs` (the
// migrations of a preview) and `node22.rs` (the builder and the start of a node22 app):
//
// | Step     | Server reason                  | code / hint / details                             | Message          |
// |----------|--------------------------------|---------------------------------------------------|------------------|
// | build    | build_failed                   | validation_failed                                 | buildFailed      |
// | build    | build_timed_out                | internal, runtime_error build_timed_out           | buildTimedOut    |
// | build    | build_unavailable (no slot)    | internal, runtime_error runtime_unavailable       | buildUnavailable |
// | build    | build_unavailable (other)      | internal, another runtime_error, or none          | ourSide          |
// | build    | runtime_not_ready              | internal                                          | ourSide          |
// | build    | build_slots_busy (card LIM-1:  | workspace_limit_reached, hint builds,             | buildSlotsBusy   |
// |          | waited too long for a slot)    | details.limit, details.waiting false              |                  |
// | build    | quota_exceeded (card REG-CAP)  | quota_exceeded, details.scope app_images          | error.imageQuota |
// | build    | registry_full                  | conflict, details.reason registry_full            | error.registryFull |
// | build    | registry_unavailable           | conflict, details.reason registry_unavailable     | error.registryUnavailable |
// | bindings | binding_not_allowed            | permission_denied, hint binding_not_allowed       | bindingNotAllowed|
// | bindings | bindings_not_ready             | conflict, hint bindings_not_ready                 | bindingsNotReady |
// | bindings | (database branch)              | conflict, hint database_branch_not_ready          | databaseNotReady |
// | bindings | binding_invalid                | validation_failed, hint a JSON pointer            | bindingInvalid   |
// | bindings | bindings_failed                | internal                                          | ourSide          |
// | bindings | bindings_failed (the database  | database_too_large                                | databaseTooLarge |
// |          | branch: createDatabaseBranch   | plan_limit_reached                                | branchLimit      |
// |          | refusals pass through)         | conflict, another hint (a branch of a branch)     | bindingsConflict |
// | image    | static_root_empty              | validation_failed, hint /static/root              | staticRootEmpty  |
// | image    | static_name_percent            | validation_failed, hint static_name_percent       | staticNamePercent|
// | image    | quota_exceeded                 | quota_exceeded                                    | tooLarge         |
// | image    | image_failed                   | internal                                          | ourSide          |
// | start    | crashed                        | internal, details.exit_code                       | crashed          |
// | start    | runtime_refused (no capacity)  | internal, runtime_error runtime_unavailable       | startUnavailable |
// | start    | runtime_refused (other)        | internal, another runtime_error                   | ourSide          |
// | start    | not_ready, unhealthy,          | internal, no hint, no typed details               | startFailed      |
// |          | not_running, start_failed,     |                                                   |                  |
// |          | runtime_not_ready,             |                                                   |                  |
// |          | bindings_failed                |                                                   |                  |
// | check    | check_failed                   | validation_failed, hint /check/routes             | checkRoutes      |
// | check    | index_unreadable               | internal                                          | ourSide          |
// | migrations | migration_failed,            | migration_failed or statement_timeout             | migrationFailed  |
// |          | migration_timed_out (card W-2d,|                                                   |                  |
// |          | preview_migrations.rs)         |                                                   |                  |
// | migrations | migration_changed            | conflict, hint migration_changed                  | migrationChanged |
// | migrations | migration_refused            | statement_not_allowed or validation_failed        | migrationRefused |
// | migrations | binding_not_allowed          | permission_denied, hint binding_not_allowed       | bindingNotAllowed|
// | migrations | migrations_timed_out         | statement_timeout, hint migrations_too_slow       | migrationsTooSlow|
// | migrations | too_many_migrations          | quota_exceeded, hint too_many_migrations          | tooManyMigrations|
// | migrations | migrations_failed            | database_not_ready, conflict (branch not serving) | databaseNotReady |
// | migrations | migrations_failed            | internal, unavailable (no restore point)          | ourSide          |
//
// Every step: `interrupted` (card PUBLISH-2: the server stopped while the step ran) is internal
// with the hint `interrupted`.
//
// Also known from other cards: hint `secret_missing`, code `migration_failed` and
// `payload_too_large`. Any other code gets the generic message with the code in it.
//
// A step that waits (card LIM-1) is `pending` with the same error fields: code
// `workspace_limit_reached`, hint `builds`, `details.limit` and `details.waiting` true. It has not
// failed; {@link stepWaitingFor} reads it.

import { t, type MessageKey } from '../../i18n'
import { imageErrorKey } from '../../api/errors'
import { shownName } from '../../ui'
import type { Stage } from './api'

/** The plain message of a failed step, and whether the page knew the error. */
export type StepProblem = { text: string; known: boolean }

/** The `details` field of a step error that the server types (never names from the archive). */
function detail(s: Stage, field: 'runtime_error' | 'exit_code' | 'scope' | 'reason' | 'secret'): unknown {
  const details = s.error?.details
  return details && typeof details === 'object' ? (details as Record<string, unknown>)[field] : undefined
}

/** The message key of a failed step, or null when the page does not know the error. */
export function stepProblemKey(s: Stage): MessageKey | null {
  const code: string = s.error?.code ?? ''
  const hint = s.error?.hint ?? ''
  const runtime = detail(s, 'runtime_error')
  const imageKey = imageErrorKey(code, detail(s, 'scope'), detail(s, 'reason'))
  if (imageKey) return imageKey
  // The hints and codes that say the same thing in every step.
  if (hint === 'interrupted') return 'apps.stepError.interrupted'
  if (hint === 'secret_missing') return 'apps.error.secretMissing'
  if (hint === 'binding_not_allowed') return 'apps.error.bindingNotAllowed'
  if (hint === 'bindings_not_ready') return 'apps.stepError.bindingsNotReady'
  if (hint === 'database_branch_not_ready' || hint === 'database_branches_not_ready') return 'apps.stepError.databaseNotReady'
  // The migrations of a preview on its database branch (card W-2d).
  if (s.name === 'migrations') {
    if (hint === 'migration_changed') return 'apps.stepError.migrationChanged'
    if (hint === 'migrations_too_slow') return 'apps.stepError.migrationsTooSlow'
    if (hint === 'too_many_migrations') return 'apps.stepError.tooManyMigrations'
    if (code === 'migration_failed' || code === 'statement_timeout') return 'apps.stepError.migrationFailed'
    if (code === 'statement_not_allowed' || code === 'validation_failed') return 'apps.stepError.migrationRefused'
    if (code === 'database_not_ready' || code === 'conflict') return 'apps.stepError.databaseNotReady'
    if (code === 'internal' || code === 'unavailable') return 'apps.stepError.ourSide'
    return null
  }
  if (code === 'migration_failed') return 'apps.stepHelp.migration'
  if (code === 'quota_exceeded' || code === 'payload_too_large') return 'apps.error.tooLarge'
  if (code === 'workspace_limit_reached') return 'apps.stepError.buildSlotsBusy'
  switch (s.name) {
    case 'build':
      if (code === 'validation_failed') return 'apps.stepError.buildFailed'
      if (code !== 'internal') return null
      if (runtime === 'build_timed_out') return 'apps.stepError.buildTimedOut'
      if (runtime === 'runtime_unavailable') return 'apps.stepError.buildUnavailable'
      return 'apps.stepError.ourSide'
    case 'bindings':
      if (code === 'permission_denied') return 'apps.error.bindingNotAllowed'
      if (code === 'validation_failed') return 'apps.stepError.bindingInvalid'
      if (code === 'database_too_large') return 'apps.stepError.databaseTooLarge'
      if (code === 'plan_limit_reached') return 'apps.stepError.branchLimit'
      if (code === 'conflict') return 'apps.stepError.bindingsConflict'
      if (code === 'internal') return 'apps.stepError.ourSide'
      return null
    case 'image':
      if (hint === 'static_name_percent') return 'apps.stepError.staticNamePercent'
      if (code === 'validation_failed') return 'apps.stepError.staticRootEmpty'
      if (code === 'internal') return 'apps.stepError.ourSide'
      return null
    case 'start':
      if (code !== 'internal') return null
      if (detail(s, 'exit_code') !== undefined) return 'apps.stepError.crashed'
      if (runtime === 'runtime_unavailable') return 'apps.stepError.startUnavailable'
      if (runtime !== undefined) return 'apps.stepError.ourSide'
      return 'apps.stepError.startFailed'
    case 'check':
      if (code === 'validation_failed') return 'apps.stepError.checkRoutes'
      if (code === 'internal') return 'apps.stepError.ourSide'
      return null
    default:
      return code === 'internal' ? 'apps.stepError.ourSide' : null
  }
}

/**
 * The build limit of the space that a `pending` step waits for (card LIM-1: no build slot of the
 * space is free), or null when the step does not wait for one.
 */
export function stepWaitingFor(s: Stage): number | null {
  if (s.state !== 'pending' || s.error?.code !== 'workspace_limit_reached') return null
  const details = s.error.details
  const limit = details && typeof details === 'object' ? (details as Record<string, unknown>).limit : undefined
  return typeof limit === 'number' && Number.isInteger(limit) && limit > 0 ? limit : 1
}

/** The plain message of a failed step: a known error's copy, else the generic one with its code. */
export function stepProblem(s: Stage): StepProblem {
  const key = stepProblemKey(s)
  if (key === 'apps.error.secretMissing') {
    const name = detail(s, 'secret')
    if (typeof name === 'string' && name) return { text: t('apps.error.secretMissingNamed', { name: shownName(name) }), known: true }
  }
  if (key) return { text: t(key), known: true }
  return { text: t('apps.stepError.unknown', { code: shownName(s.error?.code || s.name) }), known: false }
}

/**
 * The technical details of a failed step as JSON, for the copy button: what an agent or support
 * needs to find the failure (the step, the error and the ID of the preview or version).
 */
export function stepErrorReport(s: Stage, deploymentId: string): string {
  return JSON.stringify(
    {
      deployment_id: deploymentId,
      step: s.name,
      code: s.error?.code ?? null,
      hint: s.error?.hint ?? null,
      message: s.message,
      details: s.error?.details ?? null,
    },
    null,
    2,
  )
}
