import { describe, expect, it } from 'vitest'
import { RuumApiError } from '../../api/client'
import {
  availableTemplates,
  canEditIssue,
  canFileInFolder,
  canSetAdvancedOnCreate,
  GALLERY_ISSUE_TEMPLATES,
  groupForBoard,
  hiddenClassKey,
  isHiddenMarker,
  isLiteralMarker,
  isMuted,
  isOpenStatus,
  isPrivacyMarker,
  isPseudonymMarker,
  issueErrorText,
  issueKindOf,
  statusTone,
} from '../../pages/issues/helpers'
import type { Issue } from '../../pages/issues/api'

function stubIssue(id: string, status: Issue['content']['status']): Issue {
  return {
    node: {
      id,
      tenant_id: '0190a000-0000-7000-8000-000000000002',
      parent_id: null,
      name: id,
      kind: 'typed',
      type: 'issue',
      link_kind: null,
      link_target: null,
      head_version: null,
      owner_id: '0190a000-0000-7000-8000-00000000a0a0',
      size_bytes: 0,
      revision: 1,
      trashed_at: null,
      created_at: '2026-11-06T09:00:00Z',
      updated_at: '2026-11-06T09:00:00Z',
      created_by: { actor: { kind: 'user', id: '0190a000-0000-7000-8000-00000000a0a0' }, on_behalf_of: null },
      updated_by: { actor: { kind: 'user', id: '0190a000-0000-7000-8000-00000000a0a0' }, on_behalf_of: null },
      my_role: 'manage',
      my_can_share: true,
      editors_can_share: null,
      editors_can_share_effective: true,
    },
    content: {
      title: id,
      status,
      source: 'person',
      template_ref: { template_id: 'gallery:issue-bug', version: '1.0.0' },
      fields: {},
      body: '',
      assignee: null,
      links: {},
      muted_until: null,
    },
    counts: null,
    report: null,
  }
}

describe('issues helpers (card U-4a)', () => {
  it('maps gallery short and canonical template IDs to kinds', () => {
    expect(issueKindOf('gallery:bug')).toBe('bug')
    expect(issueKindOf('gallery:issue-bug')).toBe('bug')
    expect(issueKindOf('gallery:feature')).toBe('feature')
    expect(issueKindOf('gallery:issue-feature')).toBe('feature')
    expect(issueKindOf('gallery:question')).toBe('question')
    expect(issueKindOf('gallery:issue-question')).toBe('question')
    expect(issueKindOf('gallery:error')).toBe('error')
    expect(issueKindOf('gallery:issue-error')).toBe('error')
    expect(issueKindOf('0190a000-0000-7000-8000-000000000999')).toBe('custom')
  })

  it('classifies status openness and badge tones', () => {
    expect(isOpenStatus('open')).toBe(true)
    expect(isOpenStatus('in_progress')).toBe(true)
    expect(isOpenStatus('regressed')).toBe(true)
    expect(isOpenStatus('closed')).toBe(false)
    expect(statusTone('open')).toBe('neutral')
    expect(statusTone('in_progress')).toBe('primary')
    expect(statusTone('closed')).toBe('success')
    expect(statusTone('regressed')).toBe('warning')
  })

  it('enforces X-1 permission boundaries for filing vs editing', () => {
    expect(canFileInFolder('view')).toBe(false)
    expect(canFileInFolder('comment')).toBe(true)
    expect(canFileInFolder('edit')).toBe(true)
    expect(canFileInFolder('manage')).toBe(true)

    expect(canSetAdvancedOnCreate('view')).toBe(false)
    expect(canSetAdvancedOnCreate('comment')).toBe(false)
    expect(canSetAdvancedOnCreate('edit')).toBe(true)
    expect(canSetAdvancedOnCreate('manage')).toBe(true)

    expect(canEditIssue('view')).toBe(false)
    expect(canEditIssue('comment')).toBe(false)
    expect(canEditIssue('edit')).toBe(true)
    expect(canEditIssue('manage')).toBe(true)
  })

  it('recognizes privacy markers ($ruum hidden, pseudonym, literal)', () => {
    const secret = { $ruum: 'hidden' as const, class: 'secret' }
    const personal = { $ruum: 'hidden' as const, class: 'personal' }
    const other = { $ruum: 'hidden' as const }
    const pseudo = { $ruum: 'pseudonym' as const, id: 'p_8f3a91' }
    const literal = { $ruum: 'literal' as const, value: 'raw' }

    expect(isHiddenMarker(secret)).toBe(true)
    expect(hiddenClassKey(secret)).toBe('secret')
    expect(hiddenClassKey(personal)).toBe('personal')
    expect(hiddenClassKey(other)).toBe('other')
    expect(isPseudonymMarker(pseudo)).toBe(true)
    expect(isLiteralMarker(literal)).toBe(true)
    expect(isPrivacyMarker(secret)).toBe(true)
    expect(isPrivacyMarker(pseudo)).toBe(true)
    expect(isPrivacyMarker(literal)).toBe(false)
    expect(isPrivacyMarker('plain')).toBe(false)
  })

  it('places regressed issues at the top of the Open board column', () => {
    const grouped = groupForBoard([
      stubIssue('a', 'open'),
      stubIssue('b', 'in_progress'),
      stubIssue('c', 'regressed'),
      stubIssue('d', 'closed'),
    ])
    expect(grouped.open.map((x) => x.node.id)).toEqual(['c', 'a'])
    expect(grouped.in_progress.map((x) => x.node.id)).toEqual(['b'])
    expect(grouped.closed.map((x) => x.node.id)).toEqual(['d'])
  })

  it('checks mute expiry relative to now', () => {
    const now = Date.parse('2026-11-06T10:00:00Z')
    expect(isMuted(null, now)).toBe(false)
    expect(isMuted('2026-11-06T09:59:00Z', now)).toBe(false)
    expect(isMuted('2026-11-06T10:05:00Z', now)).toBe(true)
  })

  it('merges gallery templates cleanly and omits the monitoring error template from filing', () => {
    const merged = availableTemplates([
      {
        id: 'gallery:issue-error',
        kind: 'issue',
        source: 'gallery',
        name: 'Error',
        description: '',
        version: '1.0.0',
        node_id: null,
        manifest: {},
      },
    ])
    expect(merged.map((x) => x.id)).toEqual(GALLERY_ISSUE_TEMPLATES.map((x) => x.id))
  })

  it('maps 412, 409, and 429 API errors to calm issue-specific copy', () => {
    expect(issueErrorText(new RuumApiError(412, { code: 'precondition_failed', message: 'stale' }))).toMatch(/Reload/)
    expect(issueErrorText(new RuumApiError(409, { code: 'conflict', message: 'not ready' }))).toMatch(/still being set up/)
    expect(issueErrorText(new RuumApiError(429, { code: 'rate_limited', message: 'slow down' }))).toMatch(/short time/)
    expect(issueErrorText(new RuumApiError(500, { code: 'internal', message: 'boom' }))).toBeUndefined()
  })
})
