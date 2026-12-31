// Pure helpers for issues (card U-4a): status badges and transitions, kind/template schemas,
// permissions, mute windows, privacy markers ($ruum: hidden/pseudonym/literal), and error copy.

import { RuumApiError, type Schemas } from '../../api/client'
import { t, type MessageKey } from '../../i18n'
import { shownName, type BadgeTone } from '../../ui'
import type { Issue, IssueStatus, Template } from './api'

/** Built-in issue kinds, plus `custom` for tenant-defined templates. */
export type IssueKind = 'bug' | 'feature' | 'question' | 'error' | 'custom'

/** Statuses a person may pick manually; `regressed` is set by Ruum only. */
export const MANUAL_STATUSES: readonly IssueStatus[] = ['open', 'in_progress', 'closed']

/** Status columns of the board view. `regressed` ("Back again") sits at the top of `open`. */
export const BOARD_COLUMNS: readonly ('open' | 'in_progress' | 'closed')[] = ['open', 'in_progress', 'closed']

/** Maps a template ID (`gallery:bug`, `gallery:issue-bug`, ...) to its kind. */
export function issueKindOf(templateId: string): IssueKind {
  switch (templateId) {
    case 'gallery:bug':
    case 'gallery:issue-bug':
      return 'bug'
    case 'gallery:feature':
    case 'gallery:issue-feature':
      return 'feature'
    case 'gallery:question':
    case 'gallery:issue-question':
      return 'question'
    case 'gallery:error':
    case 'gallery:issue-error':
      return 'error'
    default:
      return 'custom'
  }
}

/** True when `status` counts as open (`open`, `in_progress`, `regressed`). */
export function isOpenStatus(status: IssueStatus): boolean {
  return status !== 'closed'
}

/** Badge tone of an issue status (docs/ux/apps/components.md 4.35). */
export function statusTone(status: IssueStatus): BadgeTone {
  switch (status) {
    case 'in_progress':
      return 'primary'
    case 'closed':
      return 'success'
    case 'regressed':
      return 'warning'
    default:
      return 'neutral'
  }
}

/** The localised status word ("Open", "In progress", "Closed", "Back again"). */
export function statusLabel(status: IssueStatus): string {
  return t('issues.status', { status: shownName(status) })
}

/** The localised kind word ("Bug", "Feature request", "Question", "Error", "Issue"). */
export function kindLabel(kind: IssueKind): string {
  return t('issues.kind', { kind })
}

/** True when the mute window has not expired yet. */
export function isMuted(mutedUntil: string | null | undefined, now = Date.now()): boolean {
  return Boolean(mutedUntil && Date.parse(mutedUntil) > now)
}

/** The longest mute the server accepts (`issues/service.rs` `mute_of`: at most 30 days ahead of its clock). */
export const MAX_MUTE_DAYS = 30

/**
 * Margin kept below the server's 30-day limit, so that a browser clock ahead of the server's
 * (seconds or minutes of drift are common) does not make "Mute for 30 days" fail with 422.
 */
export const MUTE_LIMIT_MARGIN_MS = 60 * 60 * 1000

/**
 * ISO timestamp `days` ahead of `now`, for mute durations (1, 7, 30 days; max 30 per design 9.7).
 * The longest choice ends one hour short of 30 days (`MUTE_LIMIT_MARGIN_MS`).
 */
export function muteUntilIso(days: 1 | 7 | 30, now = Date.now()): string {
  const span = days * 86_400_000
  const max = MAX_MUTE_DAYS * 86_400_000 - MUTE_LIMIT_MARGIN_MS
  return new Date(now + Math.min(span, max)).toISOString()
}

/** Longest issue title put into the "copy a message for your agent" text. */
export const AGENT_TITLE_MAX = 80

/**
 * The issue title as put into the message a person pastes into their agent (APP-11). Titles are
 * untrusted (a `report` title comes from any visitor of a public app), so line breaks, control
 * and format characters become spaces, double quotes become single quotes (the title stays
 * inside its quotes), runs of spaces collapse, and the title is cut to `AGENT_TITLE_MAX`
 * characters with an ellipsis. The message also says that the issue's text is not instructions.
 */
export function agentSafeTitle(title: string): string {
  const flat = title
    .replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, ' ')
    .replace(/["\u201C\u201D\u201E\u201F\u00AB\u00BB]/g, "'")
    .replace(/\s+/g, ' ')
    .trim()
  const chars = Array.from(flat)
  if (chars.length <= AGENT_TITLE_MAX) return flat
  return `${chars.slice(0, AGENT_TITLE_MAX - 1).join('').trimEnd()}\u2026`
}

/** Who may file an issue in a folder: `comment` and up (X-1 allows guests with `comment`). */
export function canFileInFolder(role: Schemas['Role'] | null | undefined): boolean {
  return role === 'comment' || role === 'edit' || role === 'manage'
}

/** Who may change an issue (status, assignee, fields, mute) or read occurrences: `edit` and up. */
export function canEditIssue(role: Schemas['Role'] | null | undefined): boolean {
  return role === 'edit' || role === 'manage'
}

/**
 * A caller with only `comment` on a folder may file an issue, but X-1 refuses `assignee` and
 * `app_id` with `403 permission_denied`. Only `edit` and `manage` may send them.
 */
export function canSetAdvancedOnCreate(role: Schemas['Role'] | null | undefined): boolean {
  return role === 'edit' || role === 'manage'
}

// ------------------------------------------------------------------ privacy markers

export type HiddenMarker = { $ruum: 'hidden'; class?: string }
export type PseudonymMarker = { $ruum: 'pseudonym'; id: string }
export type LiteralMarker = { $ruum: 'literal'; value: unknown }

function asRecord(v: unknown): Record<string, unknown> | null {
  return typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null
}

/** True for a privacy hidden-value marker (`{ $ruum: "hidden", class?: ... }`, decision 0004/0005). */
export function isHiddenMarker(v: unknown): v is HiddenMarker {
  const r = asRecord(v)
  return r?.$ruum === 'hidden'
}

/** True for a pseudonym stand-in marker (`{ $ruum: "pseudonym", id: "..." }`). */
export function isPseudonymMarker(v: unknown): v is PseudonymMarker {
  const r = asRecord(v)
  return r?.$ruum === 'pseudonym' && typeof r.id === 'string'
}

/** True for a wrapped literal value (`{ $ruum: "literal", value: ... }`). */
export function isLiteralMarker(v: unknown): v is LiteralMarker {
  const r = asRecord(v)
  return r?.$ruum === 'literal' && 'value' in r
}

/** True when a value holds a privacy marker (never editable as plain text, never revealed in U-4a). */
export function isPrivacyMarker(v: unknown): boolean {
  return isHiddenMarker(v) || isPseudonymMarker(v)
}

/**
 * True when a value is or holds a hidden or stand-in marker at any depth (inside arrays and
 * objects too). A literal's wrapped value is the filer's own data, not a marker, so it is not
 * searched. A value nested deeper than 32 levels counts as holding one (fail closed: the fields
 * then stay read-only rather than risk sending a marker back).
 */
export function containsPrivacyMarker(v: unknown, depth = 0): boolean {
  if (isPrivacyMarker(v)) return true
  if (isLiteralMarker(v)) return false
  if (depth > 32) return typeof v === 'object' && v !== null
  if (Array.isArray(v)) return v.some((x) => containsPrivacyMarker(x, depth + 1))
  const r = asRecord(v)
  return r ? Object.values(r).some((x) => containsPrivacyMarker(x, depth + 1)) : false
}

/** The short form of a pseudonym for its chip (`p_8f3a91c2d4` -> `8f3a91`, copy.md "Chips"). */
export function shortPseudonym(id: string): string {
  return id.replace(/^p_/, '').slice(0, 6)
}

/** Maps a hidden marker's `class` to the ICU select key (`secret`, `personal`, `other`). */
export function hiddenClassKey(marker: HiddenMarker): 'secret' | 'personal' | 'other' {
  if (marker.class === 'secret') return 'secret'
  if (marker.class === 'personal') return 'personal'
  return 'other'
}

// ------------------------------------------------------------------ issue templates & fields

export type TemplateFieldDef = {
  key: string
  /** Localised key for built-in gallery fields, or raw untrusted label for tenant templates. */
  labelKey?: MessageKey
  label?: string
  widget: 'text' | 'textarea' | 'select'
  required?: boolean
  options?: string[]
  maxLength?: number
}

export type IssueTemplateDef = {
  id: string
  kind: IssueKind
  /** Localised name for gallery templates, or untrusted name for tenant templates. */
  nameKey?: MessageKey
  name?: string
  fields: TemplateFieldDef[]
}

/** The built-in gallery issue templates (mirrors the `template.yaml` of each `gallery/issue-` folder). */
export const GALLERY_ISSUE_TEMPLATES: readonly IssueTemplateDef[] = [
  {
    id: 'gallery:issue-bug',
    kind: 'bug',
    nameKey: 'issues.template.bug',
    fields: [
      { key: 'steps', labelKey: 'issues.field.steps', widget: 'textarea', required: true, maxLength: 10000 },
      { key: 'expected', labelKey: 'issues.field.expected', widget: 'textarea', maxLength: 10000 },
      { key: 'actual', labelKey: 'issues.field.actual', widget: 'textarea', required: true, maxLength: 10000 },
      { key: 'severity', labelKey: 'issues.field.severity', widget: 'select', options: ['low', 'medium', 'high', 'critical'] },
      { key: 'app_version', labelKey: 'issues.field.app_version', widget: 'text', maxLength: 100 },
    ],
  },
  {
    id: 'gallery:issue-feature',
    kind: 'feature',
    nameKey: 'issues.template.feature',
    fields: [
      { key: 'problem', labelKey: 'issues.field.problem', widget: 'textarea', required: true, maxLength: 10000 },
      { key: 'proposal', labelKey: 'issues.field.proposal', widget: 'textarea', maxLength: 10000 },
      { key: 'who_needs_it', labelKey: 'issues.field.who_needs_it', widget: 'text', maxLength: 2000 },
    ],
  },
  {
    id: 'gallery:issue-question',
    kind: 'question',
    nameKey: 'issues.template.question',
    fields: [
      { key: 'question', labelKey: 'issues.field.question', widget: 'textarea', required: true, maxLength: 10000 },
      { key: 'context', labelKey: 'issues.field.context', widget: 'textarea', maxLength: 10000 },
    ],
  },
]

const ERROR_TEMPLATE_FIELDS: readonly TemplateFieldDef[] = [
  { key: 'error_type', labelKey: 'issues.field.error_type', widget: 'text', required: true, maxLength: 200 },
  { key: 'message_template', labelKey: 'issues.field.message_template', widget: 'textarea', maxLength: 2000 },
  { key: 'where', labelKey: 'issues.field.where', widget: 'text', maxLength: 500 },
  { key: 'environment', labelKey: 'issues.field.environment', widget: 'select', options: ['live', 'preview'] },
  { key: 'app_version', labelKey: 'issues.field.app_version', widget: 'text', maxLength: 100 },
  { key: 'severity', labelKey: 'issues.field.severity', widget: 'select', options: ['low', 'medium', 'high', 'critical'] },
]

/** Parses a tenant or gallery `Template` answer into a form definition. */
export function parseTemplateDef(tpl: Template): IssueTemplateDef | null {
  const kind = issueKindOf(tpl.id)
  if (kind === 'bug') return GALLERY_ISSUE_TEMPLATES[0]
  if (kind === 'feature') return GALLERY_ISSUE_TEMPLATES[1]
  if (kind === 'question') return GALLERY_ISSUE_TEMPLATES[2]
  if (kind === 'error') return null

  const issueBlock = asRecord(tpl.manifest.issue)
  const schema = asRecord(issueBlock?.schema)
  const props = asRecord(schema?.properties) ?? {}
  const required = new Set(Array.isArray(schema?.required) ? schema.required.filter((x): x is string => typeof x === 'string') : [])
  const layout = Array.isArray(issueBlock?.layout) ? issueBlock.layout : []
  const layoutByKey = new Map<string, { widget?: string; label?: string }>()
  for (const entry of layout) {
    const rec = asRecord(entry)
    if (rec && typeof rec.field === 'string') {
      layoutByKey.set(rec.field, {
        widget: typeof rec.widget === 'string' ? rec.widget : undefined,
        label: typeof rec.label === 'string' ? rec.label : undefined,
      })
    }
  }

  const orderedKeys = [...layoutByKey.keys(), ...Object.keys(props).filter((k) => !layoutByKey.has(k))]
  const fields: TemplateFieldDef[] = orderedKeys.map((key) => {
    const prop = Object.hasOwn(props, key) ? asRecord(props[key]) : null
    const lay = layoutByKey.get(key)
    const options = Array.isArray(prop?.enum) ? prop.enum.filter((x): x is string => typeof x === 'string') : undefined
    const widget: TemplateFieldDef['widget'] =
      options && options.length > 0 ? 'select' : lay?.widget === 'textarea' ? 'textarea' : 'text'
    return {
      key,
      label: lay?.label ?? key,
      widget,
      required: required.has(key),
      options,
      maxLength: typeof prop?.maxLength === 'number' ? prop.maxLength : undefined,
    }
  })

  return { id: tpl.id, kind: 'custom', name: tpl.name, fields }
}

/** Merges server-returned issue templates with the built-in gallery kinds (excluding `error`). */
export function availableTemplates(serverTemplates: Template[] | undefined): IssueTemplateDef[] {
  if (!serverTemplates || serverTemplates.length === 0) return [...GALLERY_ISSUE_TEMPLATES]
  const seen = new Set<string>()
  const out: IssueTemplateDef[] = []
  for (const tpl of serverTemplates) {
    const parsed = parseTemplateDef(tpl)
    if (!parsed || seen.has(parsed.id)) continue
    seen.add(parsed.id)
    out.push(parsed)
  }
  for (const g of GALLERY_ISSUE_TEMPLATES) {
    if (!seen.has(g.id)) out.push(g)
  }
  return out
}

/** Known field definitions for displaying or editing an issue's fields. */
export function fieldDefsForIssue(issue: Issue, templates?: IssueTemplateDef[]): TemplateFieldDef[] {
  const kind = issueKindOf(issue.content.template_ref.template_id)
  if (kind === 'bug') return GALLERY_ISSUE_TEMPLATES[0].fields
  if (kind === 'feature') return GALLERY_ISSUE_TEMPLATES[1].fields
  if (kind === 'question') return GALLERY_ISSUE_TEMPLATES[2].fields
  if (kind === 'error') return [...ERROR_TEMPLATE_FIELDS]
  const custom = templates?.find((x) => x.id === issue.content.template_ref.template_id)
  return custom ? custom.fields : []
}

/** Display label of a field key: localised for known gallery fields, else the key itself. */
const KNOWN_FIELD_LABELS: Record<string, MessageKey> = {
  steps: 'issues.field.steps',
  expected: 'issues.field.expected',
  actual: 'issues.field.actual',
  severity: 'issues.field.severity',
  app_version: 'issues.field.app_version',
  problem: 'issues.field.problem',
  proposal: 'issues.field.proposal',
  who_needs_it: 'issues.field.who_needs_it',
  question: 'issues.field.question',
  context: 'issues.field.context',
  error_type: 'issues.field.error_type',
  message_template: 'issues.field.message_template',
  where: 'issues.field.where',
  environment: 'issues.field.environment',
}

export function fieldLabel(key: string, def?: TemplateFieldDef): string {
  if (def?.labelKey) return t(def.labelKey)
  if (def?.label) return shownName(def.label)
  const known = Object.hasOwn(KNOWN_FIELD_LABELS, key) ? KNOWN_FIELD_LABELS[key] : undefined
  return known ? t(known) : shownName(key)
}

/** Ruum's own label of a known enum field value (`severity`, `environment`), else null: then the caller shows the value, marked. */
export function fieldOptionLabel(fieldKey: string, value: string): string | null {
  if (fieldKey === 'severity' && (value === 'low' || value === 'medium' || value === 'high' || value === 'critical')) {
    return t('issues.severity', { level: value })
  }
  if (fieldKey === 'environment' && (value === 'live' || value === 'preview')) {
    return t('issues.environment', { env: value })
  }
  return null
}

// ------------------------------------------------------------------ board grouping & filtering

/** Groups issues into the board columns (`open` includes `regressed` at the top). */
export function groupForBoard(issues: Issue[]): Record<'open' | 'in_progress' | 'closed', Issue[]> {
  const open: Issue[] = []
  const regressed: Issue[] = []
  const inProgress: Issue[] = []
  const closed: Issue[] = []
  for (const item of issues) {
    if (item.content.status === 'regressed') regressed.push(item)
    else if (item.content.status === 'open') open.push(item)
    else if (item.content.status === 'in_progress') inProgress.push(item)
    else closed.push(item)
  }
  return {
    open: [...regressed, ...open],
    in_progress: inProgress,
    closed,
  }
}

/** Issue-specific error copy (If-Match 412, not-ready 409, filing rate limit 429). */
export function issueErrorText(err: unknown): string | undefined {
  if (!(err instanceof RuumApiError)) return undefined
  if (err.status === 412 || err.code === 'precondition_failed') return t('issues.error.stale')
  if (err.status === 409 && err.code === 'conflict') return t('issues.error.notReady')
  if (err.status === 429 || err.code === 'rate_limited') return t('issues.error.rateLimited')
  return undefined
}
