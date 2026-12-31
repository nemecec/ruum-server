// Privacy-safe rendering of issue values, sources, assignees and status badges (card U-4a).
// Untrusted text renders as plain text only (never HTML or markdown). Masked/hidden fields
// (decision 0004/0005, design 9.6/9.7) render with the hidden/stand-in Chip markers and never
// attempt to reveal values.

import { Actor } from '../../app/names'
import { actorLabel, useNames } from '../../app/useNames'
import { formatDay } from '../../components/format'
import { t, tr } from '../../i18n'
import { AgentName, Badge, Chip, Code, revealHidden, Row, shownName, Text } from '../../ui'
import type { Issue } from './api'
import {
  fieldOptionLabel,
  hiddenClassKey,
  isHiddenMarker,
  isLiteralMarker,
  isMuted,
  isPseudonymMarker,
  shortPseudonym,
  statusLabel,
  statusTone,
} from './helpers'

/** Renders a single issue field value safely, handling `$ruum` privacy markers without revealing. */
export function IssueFieldValue({ value, fieldKey, unwrapped }: { value: unknown; fieldKey?: string; unwrapped?: boolean }) {
  if (!unwrapped && isHiddenMarker(value)) {
    return <Chip kind="hidden">{t('issues.privacy.hidden', { cls: hiddenClassKey(value) })}</Chip>
  }
  if (!unwrapped && isPseudonymMarker(value)) {
    return <PseudonymChip pseudonym={value} />
  }
  if (!unwrapped && isLiteralMarker(value)) {
    return <IssueFieldValue value={value.value} fieldKey={fieldKey} unwrapped />
  }
  if (value === null || value === undefined || value === '') {
    return (
      <Text as="span" tone="muted">
        -
      </Text>
    )
  }
  if (typeof value === 'string') {
    return <span>{(fieldKey && fieldOptionLabel(fieldKey, value)) || revealHidden(value)}</span>
  }
  if (typeof value === 'number' || typeof value === 'boolean') {
    return <span>{String(value)}</span>
  }
  return <Code>{revealHidden(JSON.stringify(value))}</Code>
}

/** Renders a pseudonym object (`{ $ruum: "pseudonym", id }`) as a stand-in chip. */
export function PseudonymChip({ pseudonym }: { pseudonym: { $ruum: 'pseudonym'; id: string } }) {
  return (
    <Chip kind="standin" title={t('issues.privacy.standinTitle', { id: shownName(pseudonym.id) })}>
      {t('issues.privacy.standin', { id: shownName(shortPseudonym(pseudonym.id)) })}
    </Chip>
  )
}

/** Renders the status badge and, when actively muted, the muted-until badge (4.35). */
export function IssueStatusBadges({ issue }: { issue: Issue }) {
  const { status, muted_until } = issue.content
  return (
    <Row as="span" gap={1}>
      <Badge tone={statusTone(status)}>{statusLabel(status)}</Badge>
      {isMuted(muted_until) && muted_until && (
        <Badge tone="neutral">{t('issues.mutedUntil', { date: formatDay(muted_until) })}</Badge>
      )}
    </Row>
  )
}

/** Who created the issue in plain words (copy.md 3.9, "Sources"). */
export function IssueSourceText({ issue, appName }: { issue: Issue; appName?: string }) {
  const { source } = issue.content
  if (source === 'monitoring') return <span>{t('issues.source.monitoring')}</span>
  if (source === 'report') {
    return <span>{appName ? t('issues.source.reportApp', { app: shownName(appName) }) : t('issues.source.report')}</span>
  }
  return <span>{tr('issues.source.filedBy', { who: <Actor pair={issue.node.created_by} /> })}</span>
}

/** The assignee of an issue (person name, or agent name with agent mark; never a raw ID). */
export function IssueAssigneeText({ assignee }: { assignee: Issue['content']['assignee'] }) {
  const names = useNames()
  if (!assignee) {
    return (
      <Text as="span" tone="muted">
        {t('issues.assignee.none')}
      </Text>
    )
  }
  const { text, agent } = actorLabel(names, assignee)
  if (agent) return <AgentName srText={t('actor.agentSr')}>{text}</AgentName>
  return <span>{text}</span>
}
