// Unified change summary for both a person's publish / Go back dialog and an approval of an
// agent's publish (backlog S-107; docs/ux/apps/components.md 4.31). Renders the server's
// `AppPublishChanges` answer: each change line with its sign in words (never colour alone),
// missing secrets, source folder change, rollback across migrations, hidden changes (with whom
// to ask), optional telemetry count, and an error with "Try again" whenever the summary could
// not be worked out (never an empty list).

import { useId } from 'react'
import { currentIntl, t, tr, type MessageKey } from '../../i18n'
import { Actions, Button, Code, ErrorNote, List, ListRow, Note, shownName, Skeleton, Stack, Text, UntrustedNote, VisuallyHidden } from '../../ui'
import { OlderServerError, type AppHiddenChange, type AppPublishChanges, type Deployment } from './api'
import { changesFromServer, type Change, type ChangeSign } from './changes'
import { SourceFolder } from './DeploymentPage'

const signKeys: Record<ChangeSign, MessageKey> = {
  added: 'apps.changes.sign.added',
  removed: 'apps.changes.sign.removed',
  changed: 'apps.changes.sign.changed',
}

const signMarks: Record<ChangeSign, string> = { added: '+', removed: '−', changed: '~' }

const hiddenKeys: Record<AppHiddenChange['kind'], MessageKey> = {
  binding: 'apps.changes.hidden.binding',
  api_binding: 'apps.changes.hidden.api_binding',
  binding_removed: 'apps.changes.hidden.binding_removed',
  migrations: 'apps.changes.hidden.migrations',
  rollback_migrations: 'apps.changes.hidden.rollback_migrations',
  source: 'apps.changes.hidden.source',
}

const askKeys: Record<AppHiddenChange['ask'], MessageKey> = {
  target_owner: 'apps.changes.ask.target_owner',
  database_manager: 'apps.changes.ask.database_manager',
  app_manager: 'apps.changes.ask.app_manager',
}

function list(items: string[]): string {
  return currentIntl().formatList(items, { type: 'unit' })
}

/** One change in words. Names from app.yaml or nodes are shown with hidden characters marked. */
export function changeText(c: Change): string {
  switch (c.kind) {
    case 'access.new':
      return t('apps.changes.access.new', { target: shownName(c.target), access: t(c.edit ? 'apps.changes.access.edit' : 'apps.changes.access.read') })
    case 'access.changed':
      return t('apps.changes.access.changed', { target: shownName(c.target), access: t(c.edit ? 'apps.changes.access.edit' : 'apps.changes.access.read') })
    case 'access.removed':
      return t('apps.changes.access.removed', { target: shownName(c.target) })
    case 'api.new':
      return t('apps.changes.api.new', { api: shownName(c.api), target: shownName(c.target), scopes: list(c.scopes.map(shownName)) })
    case 'api.changed':
      return t('apps.changes.api.changed', { api: shownName(c.api), target: shownName(c.target), scopes: list(c.scopes.map(shownName)) })
    case 'api.removed':
      return t('apps.changes.api.removed', { api: shownName(c.api), target: shownName(c.target) })
    case 'offeredApi.new':
    case 'offeredApi.changed': {
      const { visibility, protocol, audience, scopes, preview_scopes, granted_by } = c.terms
      const isNew = c.kind === 'offeredApi.new'
      const values = { api: shownName(c.api), scopes: list(scopes.map(shownName)) }
      let text =
        visibility === 'external'
          ? t(isNew ? 'apps.changes.offeredApi.external.new' : 'apps.changes.offeredApi.external.changed', {
              ...values,
              audience: audience.length
                ? list(audience.map((who) => t('apps.changes.offeredApi.audience', { who: shownName(who) })))
                : t('apps.changes.offeredApi.noAudience'),
            })
          : t(isNew ? 'apps.changes.offeredApi.internal.new' : 'apps.changes.offeredApi.internal.changed', values)
      if (protocol === 'events') text = t('apps.changes.offeredApi.events', { text })
      if (granted_by) text = t('apps.changes.offeredApi.granter', { text, role: shownName(granted_by) })
      if (preview_scopes.length) text = t('apps.changes.offeredApi.previews', { text, scopes: list(preview_scopes.map(shownName)) })
      return text
    }
    case 'offeredApi.removed':
      return t('apps.changes.offeredApi.removed', { api: shownName(c.api) })
    case 'role.new':
      return t('apps.changes.role.new', { role: shownName(c.role) })
    case 'role.removed':
      return t('apps.changes.role.removed', { role: shownName(c.role) })
    case 'role.grantsOn':
      return t('apps.changes.role.grantsOn', { role: shownName(c.role) })
    case 'role.grantsOff':
      return t('apps.changes.role.grantsOff', { role: shownName(c.role) })
    case 'role.defaultOn':
      return t('apps.changes.role.defaultOn', { role: shownName(c.role) })
    case 'role.defaultOff':
      return t('apps.changes.role.defaultOff', { role: shownName(c.role) })
    case 'tables':
      return t('apps.changes.tables', { binding: shownName(c.binding), names: list(c.names.map(shownName)) })
    case 'secret.new':
      return t('apps.changes.secret.new', { name: shownName(c.name) })
    case 'secret.removed':
      return t('apps.changes.secret.removed', { name: shownName(c.name) })
    case 'runtime':
      return t('apps.changes.runtime', { from: shownName(c.from), to: shownName(c.to) })
    case 'egress.only':
      return t('apps.changes.egress.only', { hosts: list(c.hosts.map(shownName)) })
    case 'egress.any':
      return t('apps.changes.egress.any')
    case 'egress.none':
      return t('apps.changes.egress.none')
    case 'job.new':
      return t('apps.changes.job.new', { job: shownName(c.job), path: shownName(c.path), schedule: shownName(c.schedule), seconds: c.seconds })
    case 'job.changed':
      return t('apps.changes.job.changed', { job: shownName(c.job), path: shownName(c.path), schedule: shownName(c.schedule), seconds: c.seconds })
    case 'job.removed':
      return t('apps.changes.job.removed', { job: shownName(c.job) })
  }
}

/** The browser check of the deployment that goes live, in one line (4.30). */
function CheckLine({ d }: { d: Deployment }) {
  const c = d.check
  if (!c) return null
  if (c.passed && !c.console_errors && !c.failed_requests && !c.server_errors) {
    return <Note tone="success">{t('apps.check.passed', { n: c.routes })}</Note>
  }
  return (
    <Note tone={c.passed ? 'warning' : 'danger'}>
      {t('apps.check.problems', { n: c.routes, console: c.console_errors, requests: c.failed_requests, server: c.server_errors })}
    </Note>
  )
}

/**
 * Renders the server's `AppPublishChanges` answer for both `PublishDialog` and `AppApprovalDialog`.
 * Never shows an empty list or "Nothing changes" while loading or after an error: a failure shows
 * an error with "Try again".
 */
export function ChangeSummary({
  d,
  changes,
  loading,
  error,
  onRetry,
  tenantId,
  unknownNote,
  showTelemetryCount = false,
}: {
  d?: Deployment
  changes: AppPublishChanges | null
  loading?: boolean
  error?: unknown
  onRetry?: () => void
  tenantId: string
  unknownNote?: string
  showTelemetryCount?: boolean
}) {
  const titleId = useId()
  const mapped = changes ? changesFromServer(changes) : null
  const lines = mapped?.lines ?? []
  const complete = mapped?.complete ?? false
  // An approval names both folders by ID; that line itself says when one cannot be seen.
  const hidden = (changes?.hidden ?? []).filter((h) => !(h.kind === 'source' && changes?.source))
  const forceAcross = changes?.force_across ?? []
  const showForceNote = Boolean(changes && (changes.force || changes.force_required))
  // The first publish opens the app to everyone: app.yaml asks for it, or its setting says so already.
  const pa = changes?.public_access
  const opensToEveryone = Boolean(pa && (pa.opens_public || (pa.first_publish && pa.app_is_public)))
  const hasAnything = Boolean(
    changes &&
      (lines.length > 0 ||
        hidden.length > 0 ||
        changes.source ||
        changes.secrets_missing.length > 0 ||
        showForceNote ||
        opensToEveryone ||
        pa?.public_role_added),
  )

  return (
    <Stack gap={2}>
      {d && <CheckLine d={d} />}
      <h3 id={titleId}>{t('apps.changes.title')}</h3>
      {error ? (
        <Stack gap={2}>
          <ErrorNote error={error} text={t(error instanceof OlderServerError ? 'apps.changes.serverOld' : 'apps.changes.loadFailed')} />
          {/* The note offers a retry only for some errors; without the summary nothing can be published. */}
          {onRetry && (
            <Actions>
              <Button size="sm" icon="refresh" onClick={onRetry} busy={loading}>
                {t('ui.error.retry')}
              </Button>
            </Actions>
          )}
        </Stack>
      ) : loading ? (
        <Skeleton lines={3} />
      ) : !changes ? (
        <Note tone="warning">{unknownNote ?? t('apps.changes.unknown')}</Note>
      ) : (
        <Stack gap={2}>
          <UntrustedNote>{t('apps.changes.untrustedMark')}</UntrustedNote>
          {!complete && <Note tone="warning">{unknownNote ?? t('apps.changes.unknown')}</Note>}
          {showForceNote && (
            <Note tone="warning">
              <Stack gap={2}>
                <Text weight="strong">{t('apps.approvals.forceTitle')}</Text>
                <Text size="sm">{t('apps.approvals.forceBody')}</Text>
                {forceAcross.length > 0 && (
                  <List aria-label={t('apps.approvals.forceList')}>
                    {forceAcross.map((m, idx) => (
                      <ListRow key={`${m.deployment_id}-${m.database_id}-${m.name}-${idx}`}>
                        <Code>{shownName(m.name)}</Code>
                      </ListRow>
                    ))}
                  </List>
                )}
              </Stack>
            </Note>
          )}
          {opensToEveryone && (
            <Note tone="warning">
              <Stack gap={1}>
                <Text weight="strong">{t('apps.changes.publicAfter')}</Text>
                <Text size="sm">
                  {pa?.public_role ? t('apps.settings.publicRole.role', { role: shownName(pa.public_role) }) : t('apps.settings.publicRole.none')}
                </Text>
              </Stack>
            </Note>
          )}
          {changes.secrets_missing.length > 0 && (
            <Note tone="danger">
              {t('apps.approvals.secretsMissing', { names: changes.secrets_missing.map(shownName).join(', ') })}
            </Note>
          )}
          {changes.source && (
            <Note tone="warning">
              {tr('apps.publish.otherFolder', {
                folder: <SourceFolder tenantId={tenantId} folderId={changes.source.to} explainHidden />,
                live: <SourceFolder tenantId={tenantId} folderId={changes.source.from} explainHidden />,
              })}
            </Note>
          )}
          {hidden.map((h) => (
            <Note key={`${h.kind}-${h.ask}`} tone="warning">
              <Stack gap={1}>
                <Text>{t(hiddenKeys[h.kind], { n: h.count })}</Text>
                <Text size="sm">{t(askKeys[h.ask])}</Text>
              </Stack>
            </Note>
          ))}
          {showTelemetryCount && changes.unconfirmed_telemetry_fields > 0 && (
            <Note>{t('apps.changes.telemetryFields', { n: changes.unconfirmed_telemetry_fields })}</Note>
          )}
          {complete && !hasAnything ? (
            <Text>{t('apps.changes.nothing')}</Text>
          ) : lines.length > 0 ? (
            <List aria-labelledby={titleId}>
              {lines.map((c, i) => (
                <ListRow key={i}>
                  <Text as="span" tone={c.warn ? 'warning' : 'default'}>
                    <VisuallyHidden>{t(signKeys[c.sign])} </VisuallyHidden>
                    <span aria-hidden="true">{signMarks[c.sign]} </span>
                    <span>{changeText(c)}</span>
                  </Text>
                </ListRow>
              ))}
            </List>
          ) : null}
        </Stack>
      )}
    </Stack>
  )
}
