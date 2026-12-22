// Mock API handlers for the gateway's report origin (`/.ruum-report/v1/*`, cards G-4 and U-4b):
// createReportSession, previewAppReport, and createAppReport.
// State is keyed off `db` via WeakMap so `resetDb()` starts fresh for every test.

import { http, HttpResponse, type HttpHandler } from 'msw'
import {
  ERROR_REFERENCE_RE,
  HANDOFF_STATE_RE,
  REPORT_CSRF_HEADER,
  REPORT_STATE_COOKIE,
  type ReportPreview,
} from '../pages/report/api'
import { appIds } from './apps'
import { db, ids } from './db'
import { newId, now } from './handlers'
import { addMockIssue, issueIds } from './issues'

export const DEMO_REPORT_CODE = 'demo-report-handoff-code-0123456789'
export const DEMO_APP_HOST = 'garden.acme.ruumapps.net'
export const DEMO_REPORT_STATE = 'demo_report_state_0123456789abcdef01'

export type FiledMockReport = {
  description: string
  attachLogs: boolean
  choices: Record<string, string>
  /** The IDs of the preview records that the page sent. */
  records: string[] | null
  context: Record<string, unknown> | null
  email: string | null
  errorReference: string | null
  issueId: string
  receiptToken: string | null
}

export type MockReportState = {
  appName: string
  canSeeIssue: boolean
  preview: ReportPreview
  codes: Map<string, { state: string; appName: string; canSeeIssue: boolean }>
  sessions: Map<string, { appName: string; canSeeIssue: boolean }>
  filed: FiledMockReport[]
}

function seedState(): MockReportState {
  return {
    appName: 'Garden planner',
    canSeeIssue: false,
    preview: {
      raw_copy: true,
      records_without_personal_fields: 11,
      records: [
        {
          id: 'rec-1',
          at: '2026-12-12T10:15:00Z',
          level: 'error',
          template: 'Cannot save plant notes for {email} (order {order_id})',
          personal_fields: [
            { field: 'email', value: 'helena@example.com' },
            { field: 'order_id', value: 'ORD-42' },
          ],
        },
        {
          id: 'rec-2',
          at: '2026-12-12T10:14:52Z',
          level: 'warn',
          template: 'Retry request for {phone}',
          personal_fields: [{ field: 'phone', value: null }],
        },
      ],
    },
    codes: new Map([
      [
        DEMO_REPORT_CODE,
        {
          state: DEMO_REPORT_STATE,
          appName: 'Garden planner',
          canSeeIssue: false,
        },
      ],
    ]),
    sessions: new Map(),
    filed: [],
  }
}

const stores = new WeakMap<object, MockReportState>()

/** Test helper: inspect or customise the mock report origin state (reset automatically by `resetDb()`). */
export function mockReportState(): MockReportState {
  let s = stores.get(db)
  if (!s) {
    s = seedState()
    stores.set(db, s)
  }
  return s
}

function readStateCookie(request: Request): string | undefined {
  const header = request.headers.get('Cookie') ?? (typeof document !== 'undefined' ? document.cookie : '')
  return header
    .split(/;\s*/)
    .find((c) => c.startsWith(`${REPORT_STATE_COOKIE}=`))
    ?.slice(REPORT_STATE_COOKIE.length + 1)
}

function errJson(status: number, code: string, message: string) {
  return HttpResponse.json(
    { error: { code, message } },
    { status, headers: { 'Cache-Control': 'no-store', 'Referrer-Policy': 'no-referrer' } },
  )
}

function requireSession(request: Request) {
  const st = mockReportState()
  const csrf = request.headers.get(REPORT_CSRF_HEADER)
  if (st.sessions.size === 0) return { error: errJson(401, 'unauthenticated', 'There is no report session.') }
  if (!csrf) return { error: errJson(403, 'permission_denied', 'The CSRF token is missing or wrong.') }
  const session = st.sessions.get(csrf)
  if (!session) return { error: errJson(403, 'permission_denied', 'The CSRF token is missing or wrong.') }
  return { csrf, session }
}

const VALID_CHOICES = new Set(['include', 'pseudonymise', 'remove'])

export const reportHandlers: HttpHandler[] = [
  // ------------------------------------------------------------------ createReportSession
  http.post('/.ruum-report/v1/session', async ({ request }) => {
    const st = mockReportState()
    let body: { code?: unknown; state?: unknown }
    try {
      body = (await request.json()) as { code?: unknown; state?: unknown }
    } catch {
      return errJson(400, 'validation_failed', 'The code is bad, used or expired, or the state does not match.')
    }
    const code = typeof body.code === 'string' ? body.code : ''
    const state = typeof body.state === 'string' ? body.state : ''
    // One-time code: spent on any attempt, matching `crates/ruum-gateway/src/reports.rs`.
    const grant = st.codes.get(code)
    st.codes.delete(code)
    const cookieState = readStateCookie(request)
    if (!grant || !HANDOFF_STATE_RE.test(state) || grant.state !== state || cookieState !== state) {
      return errJson(400, 'validation_failed', 'The code is bad, used or expired, or the state does not match.')
    }
    const csrf = `mock-report-csrf-${newId()}`
    st.sessions.set(csrf, { appName: grant.appName, canSeeIssue: grant.canSeeIssue })
    const expires = new Date(Date.now() + 15 * 60_000).toISOString()
    return HttpResponse.json(
      { csrf_token: csrf, app_name: grant.appName, app_host: DEMO_APP_HOST, expires_at: expires },
      { status: 201, headers: { 'Cache-Control': 'no-store', 'Referrer-Policy': 'no-referrer' } },
    )
  }),

  // ------------------------------------------------------------------ previewAppReport
  http.get('/.ruum-report/v1/preview', ({ request }) => {
    const checked = requireSession(request)
    if ('error' in checked) return checked.error
    const st = mockReportState()
    return HttpResponse.json(st.preview, {
      status: 200,
      headers: { 'Cache-Control': 'no-store', 'Referrer-Policy': 'no-referrer' },
    })
  }),

  // ------------------------------------------------------------------ createAppReport
  http.post('/.ruum-report/v1/reports', async ({ request }) => {
    const checked = requireSession(request)
    if ('error' in checked) return checked.error
    const ct = request.headers.get('Content-Type') ?? ''
    if (!ct.toLowerCase().includes('multipart/form-data')) {
      return errJson(422, 'validation_failed', 'The report is multipart/form-data.')
    }
    let form: FormData
    try {
      form = await request.formData()
    } catch {
      return errJson(422, 'validation_failed', 'The report is not well formed.')
    }
    // Mirror G-4: refuse non-empty screenshot or drawing with 422.
    for (const partName of ['screenshot', 'drawing']) {
      const part = form.get(partName)
      if (typeof part === 'string' && part.length > 0) {
        return errJson(422, 'validation_failed', 'Screenshots and drawings are not stored yet. Send the report without them.')
      }
      if (part instanceof Blob && part.size > 0) {
        return errJson(422, 'validation_failed', 'Screenshots and drawings are not stored yet. Send the report without them.')
      }
    }

    const description = form.get('description')
    if (typeof description !== 'string' || !description.trim()) {
      return errJson(422, 'validation_failed', 'The description is required.')
    }
    if (description.length > 5000) {
      return errJson(422, 'validation_failed', 'The description has at most 5000 characters.')
    }

    const attachRaw = form.get('attach_logs')
    let attachLogs = true
    if (attachRaw !== null) {
      if (attachRaw === 'true') attachLogs = true
      else if (attachRaw === 'false') attachLogs = false
      else return errJson(422, 'validation_failed', 'attach_logs is true or false.')
    }

    let choices: Record<string, string> = {}
    const choicesRaw = form.get('choices')
    if (typeof choicesRaw === 'string' && choicesRaw.length > 0) {
      try {
        const parsed = JSON.parse(choicesRaw) as unknown
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
          return errJson(422, 'validation_failed', 'The choices are a JSON object of strings.')
        }
        for (const [k, v] of Object.entries(parsed)) {
          if (typeof v !== 'string' || !VALID_CHOICES.has(v)) {
            return errJson(422, 'validation_failed', 'A choice is include, pseudonymise or remove.')
          }
          choices[k] = v
        }
      } catch {
        return errJson(422, 'validation_failed', 'The choices are a JSON object of strings.')
      }
    }

    const recordsRaw = form.get('records')
    const records = typeof recordsRaw === 'string' ? (JSON.parse(recordsRaw) as string[]) : null

    let context: Record<string, unknown> | null = null
    const contextRaw = form.get('context')
    if (typeof contextRaw === 'string' && contextRaw.length > 0) {
      try {
        const parsed = JSON.parse(contextRaw) as unknown
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
          return errJson(422, 'validation_failed', 'The context is JSON.')
        }
        context = parsed as Record<string, unknown>
      } catch {
        return errJson(422, 'validation_failed', 'The context is JSON.')
      }
    }

    const emailRaw = form.get('email')
    const email = typeof emailRaw === 'string' && emailRaw.trim() ? emailRaw.trim() : null

    const refRaw = form.get('error_reference')
    const errorReference = typeof refRaw === 'string' && refRaw.trim() ? refRaw.trim() : null
    if (errorReference && !ERROR_REFERENCE_RE.test(errorReference)) {
      return errJson(422, 'validation_failed', 'The error reference is not valid.')
    }

    const st = mockReportState()
    // End the report session once filed (mirrors `reports.rs`).
    st.sessions.delete(checked.csrf)

    const title = description.trim().split('\n')[0].slice(0, 120) || 'Report'
    const receiptToken = checked.session.canSeeIssue ? null : `ruum_rcpt_${newId().replace(/-/g, '')}`

    // Record the filed report as a real mock issue (so opening the receipt or issue link works).
    const choiceList = Object.entries(choices).map(([field, choice]) => ({
      field,
      choice: choice as 'include' | 'pseudonymise' | 'remove',
    }))
    const rawValues: Record<string, string[]> = {}
    for (const rec of st.preview.records) {
      for (const pf of rec.personal_fields) {
        if (pf.value !== null) {
          rawValues[pf.field] = [...(rawValues[pf.field] ?? []), pf.value]
        }
      }
    }
    const revealed = choiceList
      .filter((c) => c.choice === 'include' && rawValues[c.field]?.length)
      .map((c) => ({ field: c.field, values: rawValues[c.field] }))

    const parentFolder =
      db.nodes.find((n) => n.id === issueIds.folder) ?? db.nodes.find((n) => n.tenant_id === ids.team && !n.parent_id)!

    const created = addMockIssue({
      parentId: parentFolder.id,
      tenant: ids.team,
      content: {
        title,
        status: 'open',
        source: 'report',
        template_ref: { template_id: 'gallery:issue-bug', version: '1.0.0' },
        fields: { steps: description.trim(), actual: description.trim() },
        body: description.trim(),
        assignee: null,
        links: {
          app_id: appIds.app,
          ...(errorReference ? { error_reference: errorReference } : {}),
        },
        muted_until: null,
      },
      report: {
        reporter: {
          pseudonym: { $ruum: 'pseudonym', id: 'p_rep101' },
          email_given: Boolean(email),
          member: checked.session.canSeeIssue,
        },
        route: typeof context?.route === 'string' ? context.route : null,
        browser: typeof context?.browser === 'string' ? context.browser : null,
        screen: typeof context?.screen === 'string' ? context.screen : null,
        app_version: typeof context?.app_version === 'string' ? context.app_version : null,
        screenshot_node_id: null,
        records: attachLogs ? st.preview.records.length + st.preview.records_without_personal_fields : 0,
        choices: attachLogs ? choiceList : [],
        raw_copy_until: st.preview.raw_copy ? new Date(Date.now() + 30 * 86_400_000).toISOString() : null,
        ...(revealed.length > 0 ? { revealed } : {}),
      },
      reportTitle: title,
      receiptToken,
      rawValues,
    })

    st.filed.push({
      description: description.trim(),
      attachLogs,
      choices,
      records,
      context,
      email,
      errorReference,
      issueId: created.nodeId,
      receiptToken,
    })

    // Mirror G-4's exact response shapes (backlog P-201, P-203):
    // - reporter sees the issue -> `{ issue_id, receipt_token: null }`
    // - reporter cannot see the issue -> `{ receipt_token }` (no `issue_id` key!)
    const body = checked.session.canSeeIssue
      ? { issue_id: created.nodeId, receipt_token: null }
      : { receipt_token: receiptToken }

    return HttpResponse.json(body, {
      status: 201,
      headers: { 'Cache-Control': 'no-store', 'Referrer-Policy': 'no-referrer', 'X-Mock-At': now() },
    })
  }),
]
