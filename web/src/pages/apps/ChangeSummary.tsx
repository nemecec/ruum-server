// The change summary of the publish and Go back dialogs (card UI-APPS; docs/ux/apps/components.md
// 4.31): each change as a line with its sign in words, never a colour alone. Names come from the
// app's app.yaml (untrusted): plain text only.

import { useId } from 'react'
import { currentIntl, t, type MessageKey } from '../../i18n'
import { List, ListRow, Note, Stack, Text, VisuallyHidden } from '../../ui'
import type { Deployment } from './api'
import type { Change, ChangeSign } from './changes'

const signKeys: Record<ChangeSign, MessageKey> = {
  added: 'apps.changes.sign.added',
  removed: 'apps.changes.sign.removed',
  changed: 'apps.changes.sign.changed',
}

const signMarks: Record<ChangeSign, string> = { added: '+', removed: '−', changed: '~' }

function list(items: string[]): string {
  return currentIntl().formatList(items, { type: 'unit' })
}

/** One change in words. */
export function changeText(c: Change): string {
  switch (c.kind) {
    case 'access.new':
      return t('apps.changes.access.new', { target: c.target, access: t(c.edit ? 'apps.changes.access.edit' : 'apps.changes.access.read') })
    case 'access.changed':
      return t('apps.changes.access.changed', { target: c.target, access: t(c.edit ? 'apps.changes.access.edit' : 'apps.changes.access.read') })
    case 'access.removed':
      return t('apps.changes.access.removed', { target: c.target })
    case 'api.new':
      return t('apps.changes.api.new', { api: c.api, target: c.target, scopes: list(c.scopes) })
    case 'api.changed':
      return t('apps.changes.api.changed', { api: c.api, target: c.target, scopes: list(c.scopes) })
    case 'api.removed':
      return t('apps.changes.api.removed', { api: c.api, target: c.target })
    case 'role.new':
      return t('apps.changes.role.new', { role: c.role })
    case 'role.removed':
      return t('apps.changes.role.removed', { role: c.role })
    case 'role.grantsOn':
      return t('apps.changes.role.grantsOn', { role: c.role })
    case 'role.grantsOff':
      return t('apps.changes.role.grantsOff', { role: c.role })
    case 'role.defaultOn':
      return t('apps.changes.role.defaultOn', { role: c.role })
    case 'role.defaultOff':
      return t('apps.changes.role.defaultOff', { role: c.role })
    case 'tables':
      return t('apps.changes.tables', { binding: c.binding, names: list(c.names) })
    case 'secret.new':
      return t('apps.changes.secret.new', { name: c.name })
    case 'secret.removed':
      return t('apps.changes.secret.removed', { name: c.name })
    case 'runtime':
      return t('apps.changes.runtime', { from: c.from, to: c.to })
    case 'egress.only':
      return t('apps.changes.egress.only', { hosts: list(c.hosts) })
    case 'egress.any':
      return t('apps.changes.egress.any')
    case 'egress.none':
      return t('apps.changes.egress.none')
    case 'job.new':
      return t('apps.changes.job.new', { job: c.job, path: c.path, schedule: c.schedule, seconds: c.seconds })
    case 'job.changed':
      return t('apps.changes.job.changed', { job: c.job, path: c.path, schedule: c.schedule, seconds: c.seconds })
    case 'job.removed':
      return t('apps.changes.job.removed', { job: c.job })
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
 * What changes when `d` goes live. `changes` is `null` while the app.yaml of `d` is not read: the
 * dialog then says so and keeps its button off.
 */
export function ChangeSummary({ d, changes }: { d: Deployment; changes: Change[] | null }) {
  const titleId = useId()
  return (
    <Stack gap={2}>
      <CheckLine d={d} />
      <h3 id={titleId}>{t('apps.changes.title')}</h3>
      {changes === null ? (
        <Text tone="muted">{t('apps.changes.unknown')}</Text>
      ) : changes.length === 0 ? (
        <Text>{t('apps.changes.nothing')}</Text>
      ) : (
        <List aria-labelledby={titleId}>
          {changes.map((c, i) => (
            <ListRow key={i}>
              <Text as="span" tone={c.warn ? 'warning' : 'default'}>
                <VisuallyHidden>{t(signKeys[c.sign])} </VisuallyHidden>
                <span aria-hidden="true">{signMarks[c.sign]} </span>
                {changeText(c)}
              </Text>
            </ListRow>
          ))}
        </List>
      )}
    </Stack>
  )
}
