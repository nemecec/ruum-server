import { describe, expect, it } from 'vitest'
import {
  buildExplicitChoices,
  buildHandoffUrl,
  generateHandoffState,
  HANDOFF_STATE_RE,
  readFragmentToken,
  readPageRef,
  receiptUrlForToken,
  summarizePreviewFields,
  validateAppOrigin,
  type ReportPreview,
} from '../../pages/report/api'
import { isReportPagePath, REPORT_PAGE_HEADERS, reportPageHeaders } from '../../../report-headers'

describe('report origin helpers', () => {
  it('validates app origins and blocks open redirects and unsafe schemes', () => {
    expect(validateAppOrigin(null)).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('javascript:alert(1)')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('data:text/html,hi')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('https://user:pass@garden.acme.ruumapps.net')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('https://garden.acme.ruumapps.net/path')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('https://garden.acme.ruumapps.net?x=1')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('https://acme.content.ruumapps.net')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('https://acme.content.ruumapps.localhost')).toEqual({ kind: 'invalid' })
    // Staging's content domain sits under its own name (deploy/staging values.yaml hosts.content).
    expect(validateAppOrigin('https://content.staging.ruumapps.net')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('https://acme.content.staging.ruumapps.net')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('https://content.ruumapps.net')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin('https://127.0.0.1')).toEqual({ kind: 'invalid' })
    expect(validateAppOrigin(window.location.origin)).toEqual({ kind: 'invalid' })

    // Known Ruum app origins proceed automatically.
    expect(validateAppOrigin('https://garden.acme.ruumapps.net')).toEqual({
      kind: 'trusted',
      origin: 'https://garden.acme.ruumapps.net',
      host: 'garden.acme.ruumapps.net',
    })
    expect(validateAppOrigin('https://k3m9q2xa--garden.acme.ruumapps.localhost')).toEqual({
      kind: 'trusted',
      origin: 'https://k3m9q2xa--garden.acme.ruumapps.localhost',
      host: 'k3m9q2xa--garden.acme.ruumapps.localhost',
    })

    // Staging app hosts (`<app>.<tenant>.apps.staging.ruumapps.net`) stay trusted.
    expect(validateAppOrigin('https://garden.acme.apps.staging.ruumapps.net')).toMatchObject({ kind: 'trusted' })

    // Custom domains require an explicit user confirmation before navigating.
    expect(validateAppOrigin('https://tracker.studiolinn.example')).toEqual({
      kind: 'confirm',
      origin: 'https://tracker.studiolinn.example',
      host: 'tracker.studiolinn.example',
    })
  })

  it('generates contract-compliant handoff states and builds handoff URLs', () => {
    const state = generateHandoffState()
    expect(state).toMatch(HANDOFF_STATE_RE)
    expect(buildHandoffUrl('https://garden.acme.ruumapps.net', state)).toBe(
      `https://garden.acme.ruumapps.net/.ruum/v1/reports/handoff?state=${state}`,
    )
    // Card CONSENT-1: the gateway's reference to the page goes on, and nothing else does.
    const ref = 'Ab_-'.repeat(20)
    expect(readPageRef(`#page=${ref}`)).toBe(ref)
    for (const bad of ['', '#', '#page=', '#page=short', `#page=${ref}&state=x`, `#page=${ref}%26`, `#other=${ref}`]) {
      expect(readPageRef(bad)).toBeUndefined()
    }
    expect(buildHandoffUrl('https://garden.acme.ruumapps.net', state, ref)).toBe(
      `https://garden.acme.ruumapps.net/.ruum/v1/reports/handoff?state=${state}&page=${ref}`,
    )
  })

  it('summarises preview fields and builds explicit per-field choices without wildcard include', () => {
    const preview: ReportPreview = {
      raw_copy: true,
      records_without_personal_fields: 5,
      records: [
        {
          at: '2026-12-12T10:00:00Z',
          level: 'error',
          template: 'Order {order_id} for {email}',
          personal_fields: [
            { field: 'email', value: 'helena@example.com' },
            { field: 'order_id', value: 'ORD-1' },
          ],
        },
        {
          at: '2026-12-12T10:01:00Z',
          level: 'warn',
          template: 'Phone {phone}',
          personal_fields: [
            { field: 'email', value: null },
            { field: 'phone', value: null },
          ],
        },
      ],
    }

    const summary = summarizePreviewFields(preview)
    expect(summary).toEqual([
      { field: 'email', values: ['helena@example.com'], canInclude: true, recordCount: 2 },
      { field: 'order_id', values: ['ORD-1'], canInclude: true, recordCount: 1 },
      { field: 'phone', values: [], canInclude: false, recordCount: 1 },
    ])

    const chosen = new Map<string, 'include' | 'pseudonymise' | 'remove'>([
      ['email', 'include'],
      ['order_id', 'remove'],
      // Attempt to include a field without raw copy: must downgrade safely to pseudonymise.
      ['phone', 'include'],
    ])
    const explicit = buildExplicitChoices(summary, chosen)
    expect(explicit).toEqual({
      email: 'include',
      order_id: 'remove',
      phone: 'pseudonymise',
    })
    expect('*' in explicit).toBe(false)
  })

  it('never shows or sends a field named "*" (the wildcard of the choices)', () => {
    const preview: ReportPreview = {
      raw_copy: true,
      records_without_personal_fields: 0,
      records: [
        {
          at: '2026-12-12T10:00:00Z',
          level: 'error',
          template: null,
          personal_fields: [
            { field: '*', value: 'everything' },
            { field: 'email', value: 'helena@example.com' },
          ],
        },
      ],
    }
    const summary = summarizePreviewFields(preview)
    expect(summary.map((f) => f.field)).toEqual(['email'])
    const forged = [...summary, { field: '*', values: ['x'], canInclude: true, recordCount: 1 }]
    const explicit = buildExplicitChoices(forged, new Map([['*', 'include'], ['email', 'include']]))
    expect(explicit).toEqual({ email: 'include' })
  })

  it('keeps receipt tokens strictly in the URL fragment', () => {
    const token = 'test-receipt-token-in-the-fragment'
    const url = receiptUrlForToken(token)
    const parsed = new URL(url)
    expect(parsed.pathname).toBe('/r')
    expect(parsed.search).toBe('')
    expect(parsed.hash).toBe(`#${token}`)
    expect(readFragmentToken(parsed.hash)).toBe(token)
    expect(readFragmentToken('#%E0%A4%A')).toBe('')
  })
})

describe('report page headers on the Vite servers (report-headers.ts)', () => {
  it('sets no-referrer and frame-ancestors on /report, /report/* and /r only', () => {
    expect(isReportPagePath('/report')).toBe(true)
    expect(isReportPagePath('/report/callback?code=x&state=y')).toBe(true)
    expect(isReportPagePath('/r')).toBe(true)
    expect(isReportPagePath('/r?x=1')).toBe(true)
    expect(isReportPagePath('/reports')).toBe(false)
    expect(isReportPagePath('/rx')).toBe(false)
    expect(isReportPagePath('/assets/index.js')).toBe(false)
    expect(isReportPagePath(undefined)).toBe(false)

    const set = (url: string) => {
      const headers: Record<string, string> = {}
      let nextCalled = false
      reportPageHeaders({ url }, { setHeader: (n: string, v: string) => (headers[n] = v) }, () => {
        nextCalled = true
      })
      expect(nextCalled).toBe(true)
      return headers
    }
    expect(set('/report/callback?code=abc&state=def')).toEqual({
      'Referrer-Policy': 'no-referrer',
      'Content-Security-Policy': "frame-ancestors 'none'",
    })
    expect(set('/r')).toEqual(REPORT_PAGE_HEADERS)
    expect(set('/t/acme/issues')).toEqual({})
  })
})
