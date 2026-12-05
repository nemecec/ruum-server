import { describe, expect, it } from 'vitest'
import { parse } from 'yaml'
import spec from '../../../contracts/openapi.yaml?raw'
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
    expect(text).not.toMatch(/node|tenant|on_conflict|hint/i)
    expect(text[0]).toBe(text[0].toUpperCase())
    expect(text.endsWith('.')).toBe(true)
  })

  it('names the item of a name conflict, from the context or the message', () => {
    const e = new RuumApiError(409, { code: 'name_taken', message: 'the folder already has a node named "Pärna 12"', hint: 'pick another name, or send on_conflict: rename' })
    expect(errorText(e)).toBe("There's already an item called Pärna 12 here. Pick another name.")
    expect(errorText(e, { name: 'Plan' })).toBe("There's already an item called Plan here. Pick another name.")
  })

  it('names the limit of a plan', () => {
    const e = new RuumApiError(403, { code: 'plan_limit_reached', message: 'the tenant has reached its limit of 1 members', hint: 'invite the person as a guest, or move to a team plan' })
    expect(errorText(e)).toBe("You've reached the member limit of your plan. Remove a member, or an admin can change the plan.")
  })

  it('falls back to the server message for a code the UI does not know', () => {
    const e = new RuumApiError(409, { code: 'branch_locked' as never, message: 'the branch is locked by a migration', hint: 'wait' })
    expect(errorText(e)).toBe('The branch is locked by a migration.')
  })

  it('shows the copy in the language of the UI', async () => {
    const { currentIntl, setCurrentIntl, makeIntl } = await import('../i18n/intl')
    const { loadMessages } = await import('../i18n/catalogue')
    const before = currentIntl()
    setCurrentIntl(makeIntl('et', await loadMessages('et')))
    try {
      const e = new RuumApiError(409, { code: 'name_taken', message: 'the folder already has a node named "Plaan"', hint: '' })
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
      expect(errorText(c)).toBe('Not a Ruum code.')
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
})
