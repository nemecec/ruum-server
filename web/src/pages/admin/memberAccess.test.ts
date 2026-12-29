import { describe, expect, it } from 'vitest'
import { grantsMore, invitationAddress } from './memberAccess'

describe('invitation access after a member change', () => {
  it('compares space roles before content roles and includes guests on removal', () => {
    expect(grantsMore({ role: 'guest' }, null)).toBe(true)
    expect(grantsMore({ role: 'admin' }, { role: 'owner' })).toBe(false)
    expect(grantsMore({ role: 'member', content_role: 'view' }, { role: 'guest' })).toBe(true)
    expect(grantsMore({ role: 'admin' }, { role: 'member', content_role: 'manage' })).toBe(true)
    expect(grantsMore({ role: 'member' }, { role: 'member', content_role: 'manage' })).toBe(false)
    expect(grantsMore({ role: 'member', content_role: 'comment' }, { role: 'member', content_role: 'view' })).toBe(true)
  })

  it('folds only ASCII letters when matching invitations to the member email', () => {
    expect(invitationAddress(' Grace@Example.com ')).toBe('grace@example.com')
    expect(invitationAddress('K@example.com')).not.toBe(invitationAddress('k@example.com'))
  })
})
