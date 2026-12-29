import { describe, expect, it } from 'vitest'
import { migrationResult } from './migrationResult'

describe('migration result', () => {
  it('names the objects in the run response and marks hidden characters', () => {
    expect(migrationResult({ name: 'add_beds', closed_to_public: ['table public.be\u200Bds'] }))
      .toBe('add_beds removed PUBLIC access to table public.be⟨U+200B⟩ds.')
  })

  it('omits the line for history, dry runs and redacted results', () => {
    expect(migrationResult({ name: 'add_beds' })).toBeNull()
    expect(migrationResult({ name: 'add_beds', closed_to_public: [] })).toBeNull()
  })
})
