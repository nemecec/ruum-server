import { describe, expect, it } from 'vitest'
import { parse } from 'yaml'
import spec from '../../../contracts/openapi.yaml?raw'
import { appErrorText } from '../pages/apps/AppError'
import { stepProblem } from '../pages/apps/stepErrors'
import { RuumApiError } from '../api/client'
import { errorCopy, errorDetails, errorReference, errorText } from '../api/errors'

const codes = (parse(spec) as { components: { schemas: { ErrorCode: { enum: string[] } } } }).components.schemas.ErrorCode.enum

describe('error copy (copy.md section 4)', () => {
  it('has copy for every error code of the contract', () => {
    expect(Object.keys(errorCopy).sort()).toEqual([...codes].sort())
  })

  it.each(codes)('never shows the API message or hint for %s', (code) => {
    const e = new RuumApiError(400, { code: code as never, message: 'the node has an internal problem', hint: 'send on_conflict: rename' })
    const text = errorText(e)
    const rewritten = new RuumApiError(400, { code: e.code, hint: e.hint, message: 'A new sentence about a limit of 1 agents and an item named "Wrong".' })
    expect(errorText(rewritten)).toBe(text)
    expect(text).not.toMatch(/node|tenant|on_conflict|hint/i)
    expect(text[0]).toBe(text[0].toUpperCase())
    expect(text.endsWith('.')).toBe(true)
  })

  it('names the item of a name conflict, from the context or structured details', () => {
    const e = new RuumApiError(409, { code: 'name_taken', message: 'the folder already has a node named "Wrong"', details: { name: 'Pärna 12' }, hint: 'pick another name, or send on_conflict: rename' })
    expect(errorText(e)).toBe("There's already an item called Pärna 12 here. Pick another name.")
    expect(errorText(e, { name: 'Plan' })).toBe("There's already an item called Plan here. Pick another name.")
  })

  it('names the limit of a plan', () => {
    const e = new RuumApiError(403, { code: 'plan_limit_reached', message: 'the limit of 1 agents', details: { limit: 'members', max: 1 }, hint: 'invite the person as a guest, or move to a team plan' })
    expect(errorText(e)).toBe("You've reached the member limit of your plan. Remove a member, or an admin can change the plan.")
  })

  it('names the limit that the screen knows while the server names none', () => {
    const e = new RuumApiError(403, { code: 'plan_limit_reached', message: 'the limit of 5 members' })
    expect(errorText(e, { limit: 'agents' })).toMatch(/agent limit/)
    expect(errorText(e)).toBe("You've reached a limit of your plan. An admin can change the plan.")
  })

  it('reads the limit that the server names, and not the one that the screen expects', () => {
    // The answer of a publish that asks for one always-on app too many (crates/ruum-core/src/apps/limits.rs).
    const e = new RuumApiError(403, { code: 'plan_limit_reached', message: 'another app of this space is always on already', details: { limit: 'always_on_apps', max: 1 }, hint: 'set resources.min_instances to 0' })
    expect(errorText(e, { limit: 'agents' })).toBe("You've reached a limit of your plan. An admin can change the plan.")
    expect(appErrorText(e, 'Acme')).toContain('always-on app')
    // Other limits of a publish keep the text about the number of apps.
    const apps = new RuumApiError(403, { code: 'plan_limit_reached', message: 'the plan allows 3 app(s)' })
    expect(appErrorText(apps, 'Acme')).toContain('app limit')
  })

  it('says that a space is busy, and that nothing went live', () => {
    const e = new RuumApiError(409, { code: 'conflict', message: 'busy', details: { reason: 'space_busy' } })
    expect(appErrorText(e, 'Acme')).toBe('Another change in this space is under way, so nothing went live. Try again in a few seconds.')
    expect(appErrorText(new RuumApiError(409, { code: 'conflict', message: 'x' }), 'Acme')).toBeNull()
  })

  it('says which rule a refused name breaks, also a rule of a newer server', () => {
    const text = (details?: Record<string, unknown>) => errorText(new RuumApiError(422, { code: 'validation_failed', message: 'x', details }))
    const general = text()
    const other = text({ field: 'name', reason: 'a rule of tomorrow' })
    expect(other).toBe("This name can't be used here. Pick another name.")
    const known = ['empty', 'too_long', 'slash', 'dots', 'space', 'control', 'direction'].map((reason) => text({ field: 'name', reason }))
    expect(new Set([general, other, ...known]).size).toBe(known.length + 2)
    // Another field, or an older server: the general text.
    expect(text({ field: 'title', reason: 'empty' })).toBe(general)
  })

  it('reads the answers that the server gives today about app.yaml', () => {
    const e = (hint: string, details: Record<string, unknown>) => new RuumApiError(422, { code: 'validation_failed', message: 'x', hint, details })
    expect(appErrorText(e('/runtime', { stage: 'validate', pointer: '/runtime', code: 'enum' }), '', true)).toContain('Check /runtime')
    expect(appErrorText(e('', { stage: 'validate', pointer: '', line: 3 }), '', true)).toContain('Check the contents of the app.yaml')
    // "/" is the whole file (a missing `runtime`): no place to name.
    expect(appErrorText(e('/', { stage: 'validate', pointer: '/', code: 'schema' }), '', true)).toBe('Check the contents of the app.yaml file, then make a new preview.')
    // No stable hint for a missing file yet (ET1-2): general copy, and the answer is under Details.
    expect(appErrorText(e('put app.yaml at the root of the archive or folder', { stage: 'validate', pointer: '' }), '', true)).toContain('Details say where')
  })

  it.each([
    '/static/headers/Your account is locked. Call 555 0100 to unlock it',
    '/static/headers/~1index.html',
    '/static/headers/www.evil.example',
    `/static/headers/${'a'.repeat(65)}`,
    `/static/headers/${'a'.repeat(60)}/${'b'.repeat(60)}`,
    '/a/b/c/d/e/f/g',
    '/runtime\nCall us',
    'runtime',
  ])('never puts free text of app.yaml into the sentence: %s', (pointer) => {
    const e = new RuumApiError(422, { code: 'validation_failed', message: 'x', hint: pointer, details: { stage: 'validate', pointer, code: 'schema' } })
    expect(appErrorText(e, '', true)).toBe('Check the contents of the app.yaml file, then make a new preview.')
  })

  it('asks only for steps that exist when the app images are full', () => {
    const e = new RuumApiError(403, { code: 'quota_exceeded', message: 'x', details: { scope: 'app_images' } })
    expect(errorText(e)).toBe('This space has reached its storage limit for app images. Delete unused apps for good from the trash, or try again when old previews have ended.')
  })

  it('uses structured image, secret and manifest refusals after a server wording change', () => {
    for (const message of ['Original refusal', 'Completely different wording']) {
      const error = (code: RuumApiError['code'], hint: string, details?: Record<string, unknown>) =>
        new RuumApiError(code === 'validation_failed' ? 422 : code === 'quota_exceeded' ? 403 : 409, { code, hint, details, message })
      expect(errorText(error('quota_exceeded', '', { scope: 'app_images' }))).toMatch(/storage limit for app images/)
      expect(errorText(error('conflict', '', { reason: 'registry_full' }))).toContain('Storage for app images is full')
      expect(errorText(error('conflict', '', { reason: 'registry_unavailable' }))).toContain('Storage for app images is unavailable')
      expect(errorText(error('conflict', '', { reason: 'version_reclaimed' }))).toBe('Ruum removed this version to free up space. Choose another version or make a new preview.')
      expect(errorText(error('conflict', '', { reason: 'version_files_gone' }))).toBe('Files for this version are missing. Choose another version or make a new preview.')
      expect(errorText(error('conflict', '', { reason: 'image_gone' }))).toMatch(/Make a new preview/)
      expect(appErrorText(error('conflict', 'secret_missing', { secret: 'MAIL_KEY' }), '')).toContain('Enter the secret MAIL_KEY')
      expect(appErrorText(error('validation_failed', 'manifest_not_utf8'), '', true)).toContain('UTF-8')
      expect(appErrorText(error('validation_failed', 'manifest_too_large'), '', true)).toContain('too large')
      expect(appErrorText(error('validation_failed', 'manifest_invalid', { pointer: '/runtime' }), '', true)).toContain('/runtime')
      expect(appErrorText(error('validation_failed', ''), '', true)).toMatch(/app.yaml or the app's files/)
    }
  })

  it('uses localised retry copy for a code the UI does not know', () => {
    const e = new RuumApiError(409, { code: 'branch_locked' as never, message: 'the branch is locked by a migration', hint: 'wait' })
    expect(errorText(e)).toBe("Ruum couldn't do this just now. Try again in a moment.")
  })

  it('shows the copy in the language of the UI', async () => {
    const { currentIntl, setCurrentIntl, makeIntl } = await import('../i18n/intl')
    const { loadMessages } = await import('../i18n/catalogue')
    const before = currentIntl()
    setCurrentIntl(makeIntl('et', await loadMessages('et')))
    try {
      const e = new RuumApiError(409, { code: 'name_taken', message: 'the folder already has a node named "Wrong"', details: { name: 'Plaan' }, hint: '' })
      expect(errorText(e)).toBe('Siin on juba fail või kaust nimega Plaan. Vali teine nimi.')
      expect(errorText(new RuumApiError(403, { code: 'permission_denied', message: 'no', hint: '' }), { space: 'Pärn' })).toBe(
        'Sul pole selleks ligipääsu. Küsi ruumi Pärn omanikult või administraatorilt.',
      )
    } finally {
      setCurrentIntl(before)
    }
  })

  // Card ERR-1: a server error names its reference in plain words, never its cause.
  it('says a server error is on our side and names its reference', () => {
    const e = new RuumApiError(500, { code: 'internal', message: 'database error: relation "nodes" broke', hint: 'retry later; if it happens again, report the reference 7K3QX9M2AB', reference: '7K3QX9M2AB' })
    expect(errorReference(e)).toBe('7K3QX9M2AB')
    expect(errorText(e)).toBe('Something went wrong on our side. Try again in a moment. If it keeps happening, send the reference to support. Reference: 7K3QX9M2AB')
    expect(errorText(e, {}, { withReference: false })).toBe('Something went wrong on our side. Try again in a moment. If it keeps happening, send the reference to support.')
    expect(errorDetails(e)).toBe('Code: internal (500)')
    expect(`${errorText(e)} ${errorDetails(e)}`).not.toMatch(/database|relation|nodes|retry later/)
  })

  it('adds the reference to the copy of another server error, and to an unknown code', () => {
    const e = new RuumApiError(503, { code: 'unavailable', message: 'spicedb is down', reference: 'ABCDEFGHJK' })
    expect(errorText(e)).toMatch(/ Reference: ABCDEFGHJK$/)
    expect(errorText(e)).not.toMatch(/spicedb/)
    const u = new RuumApiError(502, { code: 'upstream_broke' as never, message: 'the upstream at 10.0.0.1 broke', reference: 'ABCDEFGHJK' })
    expect(errorText(u)).toBe('Something went wrong on our side. Try again in a moment. If it keeps happening, send the reference to support. Reference: ABCDEFGHJK')
  })

  it('treats a code that is a name on the prototype of an object as unknown', () => {
    for (const code of ['constructor', 'toString', '__proto__']) {
      const e = new RuumApiError(500, { code: code as never, message: 'the upstream at 10.0.0.1 broke', reference: 'ABCDEFGHJK' })
      expect(errorText(e)).toBe('Something went wrong on our side. Try again in a moment. If it keeps happening, send the reference to support. Reference: ABCDEFGHJK')
      const c = new RuumApiError(400, { code: code as never, message: 'Not a Ruum code' })
      expect(errorText(c)).toBe("Ruum couldn't do this just now. Try again in a moment.")
    }
  })

  it('ignores a malformed reference', () => {
    const e = new RuumApiError(500, { code: 'internal', message: 'x', reference: '<img src=x>' })
    expect(errorReference(e)).toBeNull()
    expect(errorText(e)).not.toMatch(/Reference|img/)
    expect(errorReference(new RuumApiError(404, { code: 'not_found', message: 'x' }))).toBeNull()
    expect(errorReference(new RuumApiError(409, { code: 'conflict', message: 'x', reference: 'ABCDEFGHJK' }))).toBeNull()
  })

  it.each(codes)('never reads the message of a 500 with code %s', (code) => {
    const e = new RuumApiError(500, { code: code as never, message: 'the folder already has a node named "Kati Tamm" and a limit of 3 members', hint: 'x' })
    expect(errorText(e)).not.toMatch(/Kati|Tamm/)
    expect(errorDetails(e)).not.toMatch(/Kati|Tamm/)
  })

  it('never shows the message of a server error without a reference', () => {
    const e = new RuumApiError(500, { code: 'internal', message: 'database error at /srv/x', hint: 'see the pool' })
    expect(errorText(e)).toBe('Something went wrong on our side. Try again in a moment. If it keeps happening, send the reference to support.')
    expect(errorDetails(e)).toBe('Code: internal (500)')
    const u = new RuumApiError(502, { code: 'upstream_broke' as never, message: 'the upstream at 10.0.0.1 broke' })
    expect(errorText(u)).not.toMatch(/upstream|10\.0/)
    expect(errorDetails(u)).toBe('Code: upstream_broke (502)')
  })

  it("shows Ruum's own message as it is, with the space that groups digits", () => {
    const own = new Error('Kuni 10\u00A0000 faili')
    expect(errorText(own)).toBe(own.message)
    expect(errorDetails(own)).toBe(own.message)
  })

  it('marks hidden and direction characters in app error text, step errors and error details', () => {
    const raw = 'x\u202Egnp.exe'
    const shown = 'x⟨U+202E⟩gnp.exe'
    expect(appErrorText(new RuumApiError(403, { code: 'permission_denied', message: 'no', hint: 'public_apps_not_allowed' }), raw)).toContain(shown)
    expect(appErrorText(new RuumApiError(409, { code: 'conflict', message: 'no', hint: 'secret_missing', details: { secret: raw } }), '')).toContain(shown)
    expect(appErrorText(new RuumApiError(422, { code: 'validation_failed', message: 'no', hint: 'manifest_missing' }), '', true, raw)).toContain(shown)
    expect(
      stepProblem({
        name: 'start',
        state: 'failed',
        message: null,
        error: { code: 'conflict', hint: 'secret_missing', details: { secret: raw } },
        started_at: null,
        finished_at: null,
      }).text,
    ).toContain(shown)
    expect(errorDetails(new RuumApiError(400, { code: 'bad_request', message: `bad ${raw}`, hint: `try ${raw}` }))).toBe(
      `Code: bad_request (400)\nbad ${shown}\ntry ${shown}`,
    )
  })
})
