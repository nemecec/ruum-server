// Error copy for people (docs/ux/copy.md section 4, design 12.4). The API's `message` and `hint`
// are written for agents and developers, in English; the UI shows them only in the "Details"
// disclosure of an error note. The copy is in the catalogue, one message per error code.

import { t, type ItemKind, type MessageKey } from '../i18n'
import { revealHidden, shownName } from '../ui/untrusted/hidden'
import { RuumApiError, type ApiError } from './client'

/** What the UI knows about the place of the error, to fill in the copy. Names as the server sent them: the copy marks hidden characters. */
export type ErrorContext = {
  /** The name of the item the person worked on, for `name_taken` and `version_mismatch`. */
  name?: string
  /**
   * The kind of the item the person worked on, for `not_found` and `version_mismatch` ("This
   * folder isn't here any more"). Unset: the copy says "item" (card ET-KIND).
   */
  kind?: ItemKind
  /**
   * The kind of the item that already has the name, for `name_taken`, when the screen knows it.
   * It is another item than `kind`: a folder can be renamed to the name of a file.
   */
  takenKind?: ItemKind
  /** The space, for `permission_denied` and `quota_exceeded`. */
  space?: string
  /** The person shared an item (`addGrant`): `rate_limited` then has the sharing copy. */
  share?: boolean
  /** What the person tried to add, for `plan_limit_reached`: the server does not name the limit yet. */
  limit?: 'members' | 'agents'
}

type Code = ApiError['code']

type ErrorFields = Pick<RuumApiError, 'details'>

/** The same storage refusals can arrive directly or on a failed build step. */
export function imageErrorKey(code: string, scope: unknown, reason: unknown): MessageKey | null {
  if (code === 'quota_exceeded' && scope === 'app_images') return 'error.imageQuota'
  if (code !== 'conflict') return null
  switch (reason) {
    case 'registry_full': return 'error.registryFull'
    case 'registry_unavailable': return 'error.registryUnavailable'
    case 'version_reclaimed': return 'error.versionReclaimed'
    case 'version_files_gone': return 'error.versionFilesGone'
    case 'image_gone': return 'error.imageGone'
    default: return null
  }
}

/**
 * Whether the server refused the name that the person gave (`details` of `validate_name` in ruum-core).
 * A form then shows {@link errorText} at its name field, not as a note.
 */
export function isNameRefusal(e: unknown): boolean {
  return e instanceof RuumApiError && e.code === 'validation_failed' && e.details?.field === 'name' && typeof e.details.reason === 'string'
}

/** The limits of a plan that the copy names. Another limit gets the copy without a name. */
const knownLimits = new Set(['members', 'agents'])

/** The copy of an error code that needs only the context. */
const simple = (key: MessageKey) => (_e: ErrorFields, ctx: ErrorContext) =>
  t(key, {
    name: shownName(ctx.name ?? ''),
    space: shownName(ctx.space ?? ''),
    hasName: ctx.name ? 'yes' : 'no',
    hasSpace: ctx.space ? 'yes' : 'no',
    itemKind: ctx.kind ?? 'other',
  })

/**
 * The copy of each error code, from the catalogue (`error.<code>`). Codes marked "agents only"
 * never reach people in the web UI; the entry is a safe fallback all the same. A code that the UI
 * does not know (a newer server) gets localised retry copy.
 */
export const errorCopy: Record<Code, (e: ErrorFields, ctx: ErrorContext) => string> = {
  bad_request: simple('error.bad_request'),
  validation_failed: (e, ctx) =>
    e.details?.field === 'name' && typeof e.details.reason === 'string'
      ? t('error.name_refused', { reason: e.details.reason })
      : simple('error.validation_failed')(e, ctx),
  unauthenticated: simple('error.unauthenticated'),
  token_expired: simple('error.unauthenticated'),
  permission_denied: simple('error.permission_denied'),
  scope_exceeded: simple('error.scope_exceeded'),
  user_required: simple('error.user_required'),
  not_found: simple('error.not_found'),
  conflict: simple('error.conflict'),
  name_taken: (e, ctx) => {
    const name = ctx.name ?? (typeof e.details?.name === 'string' ? e.details.name : undefined)
    const itemKind = ctx.takenKind ?? 'other'
    return name ? t('error.name_taken.named', { name: shownName(name), itemKind }) : t('error.name_taken', { itemKind })
  },
  version_mismatch: simple('error.version_mismatch'),
  precondition_failed: simple('error.version_mismatch'),
  idempotency_key_reused: simple('error.idempotency_key_reused'),
  payload_too_large: simple('error.payload_too_large'),
  range_not_satisfiable: simple('error.try_again'),
  cursor_expired: simple('error.try_again'),
  quota_exceeded: simple('error.quota_exceeded'),
  plan_limit_reached: (e, ctx) => {
    // The server names the limit in `details.limit`, or names none; then the screen may know it.
    const what = typeof e.details?.limit === 'string' ? e.details.limit : ctx.limit
    return t('error.plan_limit_reached', { limit: what && knownLimits.has(what) ? what : 'other' })
  },
  rate_limited: (e, ctx) => (ctx.share ? t('share.rateLimited') : simple('error.rate_limited')(e, ctx)),
  agent_disabled: simple('error.agent_disabled'),
  chunk_missing: simple('error.upload_incomplete'),
  hash_mismatch: simple('error.upload_incomplete'),
  // Step 2 (databases). The database pages (card U-2) may refine this copy.
  database_not_ready: simple('error.database_not_ready'),
  query_failed: simple('error.query_failed'),
  read_only_query: simple('error.read_only_query'),
  statement_timeout: simple('error.statement_timeout'),
  write_grant_required: simple('error.write_grant_required'),
  migration_failed: simple('error.migration_failed'),
  database_too_large: simple('error.database_too_large'),
  statement_not_allowed: simple('error.statement_not_allowed'),
  class_read_required: simple('error.class_read_required'),
  // Step 3 (card LIM-1): only a publish answers it (its start needs a build slot of the space).
  workspace_limit_reached: simple('error.workspace_limit_reached'),
  not_implemented: simple('error.not_implemented'),
  internal: simple('error.internal'),
  unavailable: simple('error.internal'),
}

/**
 * The reference of a server error (card ERR-1), when the answer has a well-formed one. People
 * give it to the team; the server's log line has the same reference and the cause.
 */
export function errorReference(e: unknown): string | null {
  if (e instanceof RuumApiError && e.status >= 500 && typeof e.reference === 'string' && /^[0-9A-HJKMNP-TV-Z]{10}$/.test(e.reference)) {
    return e.reference
  }
  return null
}

/** Options of {@link errorText}. */
export type ErrorTextOptions = {
  /**
   * Add "Reference: ..." to the text of a server error (default). The error note shows the
   * reference on its own line with a copy button, so it passes `false`.
   */
  withReference?: boolean
}

/**
 * The text of an error for people: the localised copy of its code. Never the API's message or
 * hint. Unknown codes use the generic retry message.
 * A server error with a reference (card ERR-1) says in plain words that the fault is on Ruum's
 * side, and names the reference (unless `withReference` is false); never the cause.
 */
export function errorText(e: unknown, ctx: ErrorContext = {}, opts: ErrorTextOptions = {}): string {
  if (e instanceof RuumApiError) {
    const reference = errorReference(e)
    // A server error never shows the server's message, with or without a reference.
    if (e.status >= 500 && (e.code === 'internal' || !Object.hasOwn(errorCopy, e.code))) {
      const text = t('error.serverSide')
      return reference && opts.withReference !== false ? `${text} ${t('ui.error.reference', { reference })}` : text
    }
    const copy = Object.hasOwn(errorCopy, e.code)
      ? (errorCopy as Partial<Record<string, (typeof errorCopy)[Code]>>)[e.code]
      : undefined
    const fields: ErrorFields = e.status >= 500 ? {} : e
    const imageKey = imageErrorKey(e.code, fields.details?.scope, fields.details?.reason)
    const text = imageKey ? t(imageKey) : copy ? copy(fields, ctx) : t('error.try_again')
    return reference && opts.withReference !== false ? `${text} ${t('ui.error.reference', { reference })}` : text
  }
  if (e instanceof DOMException && e.name === 'AbortError') return t('error.cancelled')
  if (e instanceof TypeError) return t('error.network')
  if (e instanceof Error && e.message) return e.message
  return t('error.network')
}

/** The facts for the "Details" disclosure: code, the API's message and hint. */
export function errorDetails(e: unknown): string | null {
  if (e instanceof RuumApiError) {
    // A server error's message and hint say nothing that helps a person (and may say too
    // much), and the hint repeats the reference: only the code line, for every 5xx.
    if (e.status >= 500) return t('error.details.code', { code: shownName(e.code), status: e.status })
    return [t('error.details.code', { code: shownName(e.code), status: e.status }), e.message && revealHidden(e.message), e.hint && revealHidden(e.hint)]
      .filter(Boolean)
      .join('\n')
  }
  // Not the API's words: Ruum's own localised text (it may group digits with U+00A0) or the browser's.
  if (e instanceof Error) return e.message
  return null
}

/** A new try can help: no answer (offline), a timeout, a limit or a server error. */
export function retryable(error: unknown): boolean {
  const status = (error as { status?: unknown } | null)?.status
  if (typeof status !== 'number') return true
  return status === 0 || status === 408 || status === 429 || status >= 500
}
