// The people's copy of every failed step the server can write (card P-142): each reason of
// ruum-core `apps/deployments/stages.rs` and `node22.rs`, in the shape the API gives it, maps to a
// plain message; an unknown code gets the generic one with the code.
import { describe, expect, it } from 'vitest'
import type { MessageKey } from '../../i18n'
import en from '../../locales/en.json'
import et from '../../locales/et.json'
import type { Stage } from './api'
import { stepErrorReport, stepProblem, stepProblemKey, stepWaitingFor } from './stepErrors'

function failed(name: Stage['name'], code: string, hint: string | null = null, details: Record<string, unknown> = {}): Stage {
  return {
    name,
    state: 'failed',
    message: 'a message',
    error: { code: code as NonNullable<Stage['error']>['code'], hint, details },
    started_at: null,
    finished_at: null,
  }
}

/** Every server reason (comment of stepErrors.ts) and the message it gets. */
const cases: [string, Stage, MessageKey][] = [
  ['image quota', failed('build', 'quota_exceeded', null, { scope: 'app_images' }), 'error.imageQuota'],
  ['registry full', failed('build', 'conflict', null, { reason: 'registry_full' }), 'error.registryFull'],
  ['registry unavailable', failed('build', 'conflict', null, { reason: 'registry_unavailable' }), 'error.registryUnavailable'],
  ['build_failed', failed('build', 'validation_failed', null, { runtime_error: 'build_failed' }), 'apps.stepError.buildFailed'],
  ['build_timed_out', failed('build', 'internal', null, { runtime_error: 'build_timed_out' }), 'apps.stepError.buildTimedOut'],
  [
    'build_unavailable (no build slot)',
    failed('build', 'internal', 'try again in a few minutes', { runtime_error: 'runtime_unavailable' }),
    'apps.stepError.buildUnavailable',
  ],
  ['build_unavailable (another runtime error)', failed('build', 'internal', null, { runtime_error: 'internal' }), 'apps.stepError.ourSide'],
  ['build_unavailable (no OCI image)', failed('build', 'internal'), 'apps.stepError.ourSide'],
  ['runtime_not_ready (build)', failed('build', 'internal'), 'apps.stepError.ourSide'],
  [
    'build_slots_busy (card LIM-1: waited too long)',
    failed('build', 'workspace_limit_reached', 'builds', { limit: 1, waiting: false }),
    'apps.stepError.buildSlotsBusy',
  ],
  ['binding_not_allowed', failed('bindings', 'permission_denied', 'binding_not_allowed', { binding: 'db' }), 'apps.error.bindingNotAllowed'],
  ['bindings_not_ready', failed('bindings', 'conflict', 'bindings_not_ready', { binding: 'db' }), 'apps.stepError.bindingsNotReady'],
  ['database branch not ready', failed('bindings', 'conflict', 'database_branch_not_ready'), 'apps.stepError.databaseNotReady'],
  ['binding_invalid', failed('bindings', 'validation_failed', '/bindings/db/role', { pointer: '/bindings/db/role' }), 'apps.stepError.bindingInvalid'],
  ['bindings_failed', failed('bindings', 'internal'), 'apps.stepError.ourSide'],
  [
    'bindings_failed (database too large for a branch)',
    failed('bindings', 'database_too_large', 'make the database smaller, or copy it instead'),
    'apps.stepError.databaseTooLarge',
  ],
  [
    'bindings_failed (plan limit of branches)',
    failed('bindings', 'plan_limit_reached', 'delete a branch or move to a larger plan'),
    'apps.stepError.branchLimit',
  ],
  [
    'bindings_not_ready (a branch of a branch)',
    failed('bindings', 'conflict', 'make the branch of the live database (branch_of of this database), or copy this branch first'),
    'apps.stepError.bindingsConflict',
  ],
  ['static_root_empty', failed('image', 'validation_failed', '/static/root', { pointer: '/static/root' }), 'apps.stepError.staticRootEmpty'],
  ['static_name_percent', failed('image', 'validation_failed', 'static_name_percent', { file: '100%.html' }), 'apps.stepError.staticNamePercent'],
  ['quota_exceeded', failed('image', 'quota_exceeded'), 'apps.error.tooLarge'],
  ['image_failed', failed('image', 'internal'), 'apps.stepError.ourSide'],
  ['crashed', failed('start', 'internal', null, { exit_code: 1 }), 'apps.stepError.crashed'],
  ['crashed without an exit code', failed('start', 'internal', null, { exit_code: null }), 'apps.stepError.crashed'],
  ['runtime_refused (no capacity)', failed('start', 'internal', null, { runtime_error: 'runtime_unavailable' }), 'apps.stepError.startUnavailable'],
  ['runtime_refused (another runtime error)', failed('start', 'internal', null, { runtime_error: 'invalid_spec' }), 'apps.stepError.ourSide'],
  ['not_ready, unhealthy, not_running, start_failed', failed('start', 'internal'), 'apps.stepError.startFailed'],
  ['check_failed', failed('check', 'validation_failed', '/check/routes', { pointer: '/check/routes' }), 'apps.stepError.checkRoutes'],
  ['index_unreadable', failed('check', 'internal'), 'apps.stepError.ourSide'],
  ['secret_missing', failed('start', 'conflict', 'secret_missing'), 'apps.error.secretMissing'],
  ['migration_failed (a publish)', failed('switch', 'migration_failed'), 'apps.stepHelp.migration'],
  [
    'migration_failed (a preview, card W-2d)',
    failed('migrations', 'migration_failed', 'migration_failed', { pointer: '/migrations/db', migration: '0002_beds', file: 'migrations/0002_beds.sql' }),
    'apps.stepError.migrationFailed',
  ],
  ['migration_timed_out', failed('migrations', 'statement_timeout', 'migration_failed'), 'apps.stepError.migrationFailed'],
  ['migration_changed', failed('migrations', 'conflict', 'migration_changed', { migration: '0001_init' }), 'apps.stepError.migrationChanged'],
  ['migration_refused', failed('migrations', 'statement_not_allowed', 'remove_transaction_control'), 'apps.stepError.migrationRefused'],
  ['migration_refused (catalog text)', failed('migrations', 'statement_not_allowed', 'catalog_text_needs_manage'), 'apps.stepError.migrationRefused'],
  ['binding_not_allowed (migrations)', failed('migrations', 'permission_denied', 'binding_not_allowed', { binding: 'db' }), 'apps.error.bindingNotAllowed'],
  ['migrations_failed (branch busy)', failed('migrations', 'database_not_ready', 'retry'), 'apps.stepError.databaseNotReady'],
  ['migrations_failed', failed('migrations', 'internal'), 'apps.stepError.ourSide'],
  ['migrations_failed (no restore point)', failed('migrations', 'unavailable'), 'apps.stepError.ourSide'],
  ['migrations_failed (the branch does not serve)', failed('migrations', 'conflict', 'try again later'), 'apps.stepError.databaseNotReady'],
  ['migrations_timed_out', failed('migrations', 'statement_timeout', 'migrations_too_slow', { migration: '0400_x' }), 'apps.stepError.migrationsTooSlow'],
  ['too_many_migrations', failed('migrations', 'quota_exceeded', 'too_many_migrations', { migration: '0051_x' }), 'apps.stepError.tooManyMigrations'],
  ['payload_too_large', failed('unpack', 'payload_too_large'), 'apps.error.tooLarge'],
]

describe('step errors (card P-142)', () => {
  it.each(cases)('%s has its own plain message', (_, s, key) => {
    expect(stepProblemKey(s)).toBe(key)
    expect(stepProblem(s).known).toBe(true)
    expect(stepProblem({ ...s, message: 'A rewritten step description.' })).toEqual(stepProblem(s))
  })

  it('has every message in English and Estonian', () => {
    const keys = new Set(cases.map(([, , key]) => key))
    keys.add('apps.stepError.unknown')
    for (const key of keys) {
      expect(en.messages[key as keyof typeof en.messages], key).toBeTruthy()
      expect(et.messages[key as keyof typeof et.messages], key).toBeTruthy()
    }
  })

  it('says the build has no resources in the words the person asked for', () => {
    expect(et.messages['apps.stepError.buildUnavailable']).toBe('Ehitamiseks pole praegu piisavalt ressursse. Proovi mõne minuti pärast uuesti.')
  })

  it('gives an unknown code the generic message with the code', () => {
    for (const s of [failed('start', 'brand_new_code'), failed('bindings', 'rate_limited'), failed('switch', 'not_implemented')]) {
      expect(stepProblemKey(s)).toBeNull()
      const p = stepProblem(s)
      expect(p.known).toBe(false)
      expect(p.text).toContain(`(code ${s.error!.code})`)
    }
  })

  it('never reads a reason from the free text of the step (a hint or message the app could shape)', () => {
    const s = { ...failed('start', 'internal'), message: 'try again in a few minutes', error: { code: 'internal' as const, hint: 'secret_missing_not', details: {} } }
    expect(stepProblemKey(s)).toBe('apps.stepError.startFailed')
  })

  it('reports the step, the error and the ID as JSON for the copy button', () => {
    const s = failed('build', 'internal', 'try again in a few minutes', { runtime_error: 'runtime_unavailable' })
    expect(JSON.parse(stepErrorReport(s, 'dep-1'))).toEqual({
      deployment_id: 'dep-1',
      step: 'build',
      code: 'internal',
      hint: 'try again in a few minutes',
      message: 'a message',
      details: { runtime_error: 'runtime_unavailable' },
    })
  })
})

describe('a step that waits for a build slot (card LIM-1)', () => {
  const waiting = (details: Record<string, unknown>): Stage => ({
    name: 'build',
    state: 'pending',
    message: 'this space runs 2 build(s) at a time; this one waits for a free build slot',
    error: { code: 'workspace_limit_reached', hint: 'builds', details },
    started_at: null,
    finished_at: null,
  })

  it('reads the limit of a pending step with the code, and nothing of another step', () => {
    expect(stepWaitingFor(waiting({ limit: 2, waiting: true }))).toBe(2)
    // A limit the page cannot read still says it waits.
    expect(stepWaitingFor(waiting({ limit: 'x' }))).toBe(1)
    expect(stepWaitingFor({ ...waiting({ limit: 2 }), state: 'failed' })).toBeNull()
    expect(stepWaitingFor({ ...waiting({ limit: 2 }), error: null })).toBeNull()
    expect(stepWaitingFor(failed('build', 'internal'))).toBeNull()
  })
})
