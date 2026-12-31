// API client and privacy/handoff helpers for the report origin (`/report`, `/report/callback`,
// `/.ruum-report/v1/*`, card G-4) and the public receipt page (`/r#<token>`, card X-2).
//
// Security invariants (design 9.7, decision 0006-15, backlog P-201):
// - None of these calls use the signed-in platform session or trigger a redirect to `/signin`.
// - Every fetch sends `referrerPolicy: 'no-referrer'`.
// - The report session cookie (`__Host-ruum_report`) and `Ruum-Report-Csrf` stay on the platform
//   origin; the CSRF token stays in memory only.
// - Receipt tokens stay in the URL fragment (`#`) and request bodies, never in a URL path or
//   query string, never in `document.title`, and never logged.
// - Per-field choices are sent explicitly for the fields shown in the preview; `"*": "include"`
//   is never sent so records arriving after the preview are never silently revealed.

import { useEffect } from 'react'
import createClient from 'openapi-fetch'
import { RuumApiError, type ApiError, type paths, type Schemas } from '../../api/client'

export type ReportChoice = 'include' | 'pseudonymise' | 'remove'

export type ReportSession = {
  csrf_token: string
  /** Untrusted text: the app's name, rendered as plain text only. */
  app_name: string
  /** The host name the reporter used the app at, from the gateway and never from the link. Absent from an older gateway. */
  app_host?: string
  expires_at: string
}

export type ReportPreviewField = {
  field: string
  /** The reporter's own value from the raw copy, or `null` when no raw copy exists. */
  value: string | null
  /** Untrusted text: what the app's logs keep of free text or an address from this browser. */
  stored?: string
}

export type ReportPreviewRecord = {
  /** The record as this preview shows it; the report sends it back. Absent from an older gateway. */
  id?: string
  at: string
  level: string
  /** Untrusted text: the message template, or `null`. */
  template: string | null
  personal_fields: ReportPreviewField[]
}

export type ReportPreview = {
  /** True when the app keeps raw copies and this reporter is signed in (`include` is possible). */
  raw_copy: boolean
  records_without_personal_fields: number
  /** True when the visit can have more records than these. */
  may_have_more?: boolean
  records: ReportPreviewRecord[]
}

/**
 * Both receipt shapes returned by `POST /.ruum-report/v1/reports` (backlog P-201, P-203):
 * - A reporter who can see the issue in Ruum gets `issue_id` and `receipt_token: null`.
 * - A reporter who cannot see the issue gets `receipt_token` and no `issue_id`.
 */
export type AppReportReceipt = {
  issue_id?: string | null
  receipt_token?: string | null
}

export type ReportContext = {
  route?: string
  browser?: string
  screen?: string
  app_version?: string
}

export type CreateAppReportInput = {
  description: string
  attachLogs: boolean
  /** Explicit per-field choices for every personal field shown in the preview (never `"*"`). */
  choices?: Record<string, ReportChoice>
  /** The preview that the reporter saw: no other record with personal fields is attached. */
  preview?: ReportPreview | null
  context?: ReportContext | null
  email?: string
  errorReference?: string
}

export type PreviewFieldSummary = {
  field: string
  values: string[]
  canInclude: boolean
  recordCount: number
}

export type IssueReceipt = Schemas['IssueReceipt']
export type DecideIssueRevealRequest = Schemas['DecideIssueRevealRequest']

/** The cookie that the report page sets before navigating to `/.ruum/v1/reports/handoff`. */
export const REPORT_STATE_COOKIE = '__Host-ruum_report_state'
/** The CSRF header required on `previewAppReport` and `createAppReport`. */
export const REPORT_CSRF_HEADER = 'Ruum-Report-Csrf'
/** Crockford base32 reference of a `5xx` server error (card ERR-1). */
export const ERROR_REFERENCE_RE = /^[0-9A-HJKMNP-TV-Z]{10}$/
/** The wildcard key of the report choices object: never shown and never sent by this page. */
export const WILDCARD_FIELD = '*'
/** Handoff state format (`contracts/apps/gateway.openapi.yaml`). */
export const HANDOFF_STATE_RE = /^[A-Za-z0-9_-]{32,64}$/

/** A known Ruum apps subdomain (`<app>.<tenant>.ruumapps.net` or `.ruumapps.localhost`, never `content`). */
const RUUM_APPS_HOST_RE = /^[a-z0-9-]+(?:\.[a-z0-9-]+)+\.(?:ruumapps\.net|ruumapps\.localhost)$/i
/**
 * A content host under the Ruum apps domains: a `content` label at any position, so
 * `<tenant>.content.ruumapps.net` and staging's `content.staging.ruumapps.net` and
 * `<tenant>.content.staging.ruumapps.net` too. `content` is a reserved tenant and app slug
 * (`ruum-core` apps/slugs.rs), so no app host has that label.
 */
const CONTENT_HOST_RE = /(?:^|\.)content\.(?:[a-z0-9-]+\.)*ruumapps\.(?:net|localhost)$/i
const IPV4_RE = /^\d{1,3}(?:\.\d{1,3}){3}$/

export type AppOriginCheck =
  | { kind: 'invalid' }
  | { kind: 'trusted'; origin: string; host: string }
  | { kind: 'confirm'; origin: string; host: string }

/**
 * Validates `app_origin` from `?app_origin=...` before navigating the window to its handoff path.
 * Known Ruum app subdomains proceed automatically; custom domains require a user confirmation so
 * `/report?app_origin=https://evil.example` is never a silent open redirect.
 */
export function validateAppOrigin(raw: string | null): AppOriginCheck {
  if (!raw || raw.length > 300) return { kind: 'invalid' }
  let parsed: URL
  try {
    parsed = new URL(raw)
  } catch {
    return { kind: 'invalid' }
  }
  if (parsed.username || parsed.password) return { kind: 'invalid' }
  // Reject any path, query, fragment or trailing slash smuggling.
  if (parsed.origin !== raw) return { kind: 'invalid' }
  const currentProtocol = typeof window === 'undefined' ? 'https:' : window.location.protocol
  if (currentProtocol === 'https:') {
    if (parsed.protocol !== 'https:') return { kind: 'invalid' }
  } else if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') {
    return { kind: 'invalid' }
  }
  if (typeof window !== 'undefined' && parsed.origin === window.location.origin) {
    return { kind: 'invalid' }
  }
  const hostname = parsed.hostname
  if (!hostname || hostname.startsWith('[') || IPV4_RE.test(hostname)) {
    return { kind: 'invalid' }
  }
  if (CONTENT_HOST_RE.test(hostname)) {
    return { kind: 'invalid' }
  }
  if (RUUM_APPS_HOST_RE.test(hostname)) {
    return { kind: 'trusted', origin: parsed.origin, host: parsed.host }
  }
  if (!hostname.includes('.')) {
    return { kind: 'invalid' }
  }
  return { kind: 'confirm', origin: parsed.origin, host: parsed.host }
}

/** Generates a 256-bit base64url handoff state (43 characters, `[A-Za-z0-9_-]`). */
export function generateHandoffState(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(32))
  let bin = ''
  for (const b of bytes) bin += String.fromCharCode(b)
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
}

/**
 * Sets `__Host-ruum_report_state` before navigating to the app origin's handoff endpoint. A
 * `__Host-` cookie needs `Secure`; browsers accept that on `https:` and on `http://localhost`.
 */
export function setHandoffStateCookie(state: string): void {
  if (typeof document === 'undefined') return
  document.cookie = `${REPORT_STATE_COOKIE}=${state}; Path=/; Secure; SameSite=Strict; Max-Age=120`
}

/** Clears `__Host-ruum_report_state` (for example after an invalid or failed handoff). */
export function clearHandoffStateCookie(): void {
  if (typeof document === 'undefined') return
  document.cookie = `${REPORT_STATE_COOKIE}=; Path=/; Secure; SameSite=Strict; Max-Age=0`
}

/**
 * The gateway's sealed reference to the page whose button was pressed (`/report?...#page=<ref>`,
 * card CONSENT-1). Only the gateway reads it, and it holds for this visitor only, so a crafted link
 * names no page of somebody else. `undefined` for anything that does not look like one.
 */
export function readPageRef(hash: string): string | undefined {
  return /^#page=([A-Za-z0-9_-]{40,600})$/.exec(hash)?.[1]
}

/** The top-level handoff URL on the app origin (`GET /.ruum/v1/reports/handoff?state=...&page=...`). */
export function buildHandoffUrl(appOrigin: string, state: string, pageRef?: string): string {
  const page = pageRef ? `&page=${encodeURIComponent(pageRef)}` : ''
  return `${appOrigin}/.ruum/v1/reports/handoff?state=${encodeURIComponent(state)}${page}`
}

/** A short browser family and major version (avoids sending the full user-agent string). */
export function shortBrowserLabel(ua: string = typeof navigator === 'undefined' ? '' : navigator.userAgent): string | undefined {
  const edge = /Edg\/(\d+)/.exec(ua)
  if (edge) return `Edge ${edge[1]}`
  const firefox = /Firefox\/(\d+)/.exec(ua)
  if (firefox) return `Firefox ${firefox[1]}`
  const chrome = /Chrome\/(\d+)/.exec(ua)
  if (chrome) return `Chrome ${chrome[1]}`
  const safari = /Version\/(\d+).*Safari\//.exec(ua)
  if (safari) return `Safari ${safari[1]}`
  return undefined
}

/**
 * Collects the visible Details object that the reporter sees and may remove before sending: only
 * what this page measures itself (browser family and window size). The page takes no route,
 * version or error reference from its link: a crafted link could make them look like facts that
 * Ruum collected (review of U-4b).
 */
export function detectReportContext(): ReportContext {
  const out: ReportContext = {}
  const browser = shortBrowserLabel()
  if (browser) out.browser = browser
  if (typeof window !== 'undefined' && window.innerWidth > 0 && window.innerHeight > 0) {
    out.screen = `${Math.round(window.innerWidth)}x${Math.round(window.innerHeight)}`
  }
  return out
}

/**
 * Sets `<meta name="referrer" content="no-referrer">` while mounted so external links or sub-
 * resources on `/report`, `/report/callback` and `/r` never leak a handoff code or page URL.
 */
export function useNoReferrer(): void {
  useEffect(() => {
    if (typeof document === 'undefined' || !document.head) return
    const existing = document.head.querySelector<HTMLMetaElement>('meta[name="referrer"]')
    if (existing) {
      const prev = existing.getAttribute('content')
      existing.setAttribute('content', 'no-referrer')
      return () => {
        if (prev === null) existing.removeAttribute('content')
        else existing.setAttribute('content', prev)
      }
    }
    const meta = document.createElement('meta')
    meta.name = 'referrer'
    meta.content = 'no-referrer'
    document.head.appendChild(meta)
    return () => {
      meta.remove()
    }
  }, [])
}

/** Builds `/r#<token>` on the current platform origin. The token stays in the fragment only. */
export function receiptUrlForToken(token: string): string {
  const origin = typeof window === 'undefined' ? '' : window.location.origin
  return `${origin}/r#${encodeURIComponent(token)}`
}

/** Reads the receipt token from `location.hash` without throwing on malformed percent-encoding. */
export function readFragmentToken(hash: string): string {
  const raw = hash.replace(/^#/, '')
  if (!raw) return ''
  try {
    return decodeURIComponent(raw)
  } catch {
    return ''
  }
}

/** Summarises the distinct `personal` fields shown in a `ReportPreview` in order of appearance. */
export function summarizePreviewFields(preview: ReportPreview): PreviewFieldSummary[] {
  const map = new Map<string, { values: Set<string>; canInclude: boolean; recordCount: number }>()
  for (const rec of preview.records) {
    const seenInRecord = new Set<string>()
    for (const pf of rec.personal_fields) {
      // `"*"` is the wildcard of the choices object (P-201); the core never names a field so, and
      // a field with that name is never shown or sent.
      if (pf.field === WILDCARD_FIELD) continue
      let entry = map.get(pf.field)
      if (!entry) {
        entry = { values: new Set(), canInclude: false, recordCount: 0 }
        map.set(pf.field, entry)
      }
      if (!seenInRecord.has(pf.field)) {
        seenInRecord.add(pf.field)
        entry.recordCount += 1
      }
      if (preview.raw_copy && pf.value !== null) {
        entry.values.add(pf.value)
        entry.canInclude = true
      }
    }
  }
  return Array.from(map.entries(), ([field, info]) => ({
    field,
    values: [...info.values],
    canInclude: info.canInclude,
    recordCount: info.recordCount,
  }))
}

/**
 * Builds the explicit per-field choices object sent to `createAppReport` (backlog P-201).
 * Only fields shown to the reporter in the preview are included; `"*"` is never sent, and
 * `include` is downgraded to `pseudonymise` whenever no raw copy exists for that field.
 */
export function buildExplicitChoices(
  fields: PreviewFieldSummary[],
  chosen: ReadonlyMap<string, ReportChoice>,
): Record<string, ReportChoice> {
  const out = new Map<string, ReportChoice>()
  for (const f of fields) {
    if (f.field === WILDCARD_FIELD) continue
    const picked = chosen.get(f.field) ?? 'pseudonymise'
    out.set(f.field, picked === 'include' && !f.canInclude ? 'pseudonymise' : picked)
  }
  return Object.fromEntries(out)
}

async function parseError(res: Response): Promise<RuumApiError> {
  let body: ApiError | undefined
  try {
    const json = (await res.json()) as { error?: ApiError } | null
    body = json?.error
  } catch {
    // Non-JSON error body from an edge/gateway.
  }
  return new RuumApiError(
    res.status,
    body ?? {
      code:
        res.status === 401
          ? 'unauthenticated'
          : res.status === 403
            ? 'permission_denied'
            : res.status === 404
              ? 'not_found'
              : res.status === 429
                ? 'rate_limited'
                : 'internal',
      // i18n-ignore: HTTP status fallback for developer error details
      message: `HTTP ${res.status}`,
    },
  )
}

function reportUrl(path: string): string {
  const base = typeof window === 'undefined' ? 'https://ruum.localhost' : window.location.origin
  return new URL(path, base).toString()
}

/** Deduplicates in-flight code redemption so React StrictMode never redeems a one-time code twice. */
const inflightRedemptions = new Map<string, Promise<ReportSession>>()

/** Redeems a one-time handoff code (`POST /.ruum-report/v1/session`). */
export function createReportSession(code: string, state: string): Promise<ReportSession> {
  const existing = inflightRedemptions.get(code)
  if (existing) return existing
  const promise = (async () => {
    const res = await globalThis.fetch(reportUrl('/.ruum-report/v1/session'), {
      method: 'POST',
      credentials: 'same-origin',
      referrerPolicy: 'no-referrer',
      headers: {
        Accept: 'application/json',
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({ code, state }),
    })
    if (!res.ok) throw await parseError(res)
    return (await res.json()) as ReportSession
  })().finally(() => {
    inflightRedemptions.delete(code)
  })
  inflightRedemptions.set(code, promise)
  return promise
}

/** Fetches the candidate records and personal fields of this visit (`GET /.ruum-report/v1/preview`). */
export async function previewAppReport(csrfToken: string): Promise<ReportPreview> {
  const res = await globalThis.fetch(reportUrl('/.ruum-report/v1/preview'), {
    method: 'GET',
    credentials: 'same-origin',
    referrerPolicy: 'no-referrer',
    headers: {
      Accept: 'application/json',
      [REPORT_CSRF_HEADER]: csrfToken,
    },
  })
  if (!res.ok) throw await parseError(res)
  return (await res.json()) as ReportPreview
}

/**
 * Files the report (`POST /.ruum-report/v1/reports`) as `multipart/form-data`.
 * Screenshots and drawings are never attached (the gateway refuses them with `422` today).
 */
export async function createAppReport(csrfToken: string, input: CreateAppReportInput): Promise<AppReportReceipt> {
  const seen = input.attachLogs && input.preview ? input.preview.records.map((r) => r.id) : []
  // Without the IDs (an older server) nobody can tell which values the reporter saw, so none is
  // shared as it is; the reporter can allow it later.
  const complete = seen.every((id) => id !== undefined)
  const form = new FormData()
  form.append('description', input.description.trim())
  form.append('attach_logs', input.attachLogs ? 'true' : 'false')
  if (input.attachLogs && input.choices && Object.keys(input.choices).length > 0) {
    const choices = Object.entries(input.choices).map(([field, c]) => [
      field,
      c === 'include' && !complete ? 'pseudonymise' : c,
    ])
    form.append('choices', JSON.stringify(Object.fromEntries(choices)))
  }
  if (input.attachLogs && input.preview && complete) {
    form.append('records', JSON.stringify(seen))
  }
  if (input.context && Object.keys(input.context).length > 0) {
    form.append('context', JSON.stringify(input.context))
  }
  const email = input.email?.trim()
  if (email) {
    form.append('email', email)
  }
  const ref = input.errorReference?.trim()
  if (ref) {
    form.append('error_reference', ref)
  }
  const res = await globalThis.fetch(reportUrl('/.ruum-report/v1/reports'), {
    method: 'POST',
    credentials: 'same-origin',
    referrerPolicy: 'no-referrer',
    headers: {
      Accept: 'application/json',
      [REPORT_CSRF_HEADER]: csrfToken,
    },
    body: form,
  })
  if (!res.ok) throw await parseError(res)
  return (await res.json()) as AppReportReceipt
}

/**
 * Public client for `/v1/issue-receipts/*`: sends no cookies, no `Ruum-Tenant`, no `Ruum-Csrf`,
 * and `referrerPolicy: 'no-referrer'`. Never triggers a platform sign-in redirect.
 */
const receiptClient = createClient<paths>({
  baseUrl: typeof window === 'undefined' ? '' : window.location.origin,
  credentials: 'omit',
  referrerPolicy: 'no-referrer',
  fetch: (request: Request) => globalThis.fetch(request),
})

async function unwrapPublic<T>(call: Promise<{ data?: T; error?: unknown; response: Response }>): Promise<T> {
  const { data, error, response } = await call
  if (!response.ok) {
    const body = (error as Schemas['Error'] | undefined)?.error ?? {
      code:
        response.status === 404
          ? ('not_found' as const)
          : response.status === 429
            ? ('rate_limited' as const)
            : ('internal' as const),
      // i18n-ignore: HTTP status fallback for developer error details
      message: `HTTP ${response.status}`,
    }
    throw new RuumApiError(response.status, body)
  }
  return data as T
}

/** Reads a report's receipt (`resolveIssueReceipt`, card X-2). Token stays in the POST body. */
export function resolveIssueReceipt(token: string): Promise<IssueReceipt> {
  return unwrapPublic(receiptClient.POST('/v1/issue-receipts/resolve', { body: { token } }))
}

/** Allows or refuses personal fields on a report's receipt (`decideIssueReveal`, card X-2). */
export function decideIssueReveal(body: DecideIssueRevealRequest): Promise<IssueReceipt> {
  return unwrapPublic(receiptClient.POST('/v1/issue-receipts/decision', { body }))
}
