// Custom domains tab of an app (card W-5, U-4c; docs/ux/apps/screens.md A15):
// lists the default address and custom domains with their verification/certificate state and DNS
// records to create, allows adding a new domain (when approved for the space and permitted), and
// removing an existing domain with confirmation.

import { useState, type FormEvent } from 'react'
import { useApi } from '../../api/useApi'
import { useTenant } from '../../app/tenant'
import { formatDate, formatWhen } from '../../components/format'
import { t } from '../../i18n'
import {
  Actions,
  Badge,
  Button,
  Card,
  Code,
  ConfirmButton,
  CopyField,
  ErrorNote,
  Field,
  Grow,
  List,
  ListEmpty,
  ListRow,
  Loaded,
  Note,
  Row,
  Stack,
  Text,
  TextInput,
  Toolbar,
  useToast,
  type BadgeTone,
} from '../../ui'
import { addAppDomain, getTenant, listAppDomains, removeAppDomain, type App, type AppDomain } from './api'
import { AppErrorNote } from './AppError'

/** OpenAPI pattern for `AddAppDomainRequest.host`. */
const HOST_RE = /^(?=.{4,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/

const stateTone: Record<AppDomain['state'], BadgeTone> = {
  pending_dns: 'warning',
  pending_certificate: 'primary',
  active: 'success',
  failed: 'danger',
}

function normalizeHost(raw: string): string {
  // i18n-ignore: DNS host name normalization (ASCII host labels, never displayed as prose)
  return raw.trim().toLowerCase().replace(/^https?:\/\//, '').replace(/\/.*$/, '').replace(/\.$/, '')
}

export function AppDomainsTab({ app }: { app: App }) {
  const { tenant, isAdmin } = useTenant()
  const { toast } = useToast()
  const domains = useApi(() => listAppDomains(app.node.id), [app.node.id])
  const space = useApi(() => getTenant(tenant.id), [tenant.id])

  const [host, setHost] = useState('')
  const [hostError, setHostError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()

  const canConfigure = Boolean(app.my_permissions?.configure)
  const notAdmin = tenant.kind === 'team' && !isAdmin
  const approved = space.data?.app_approval?.custom_domains
  const notApproved = approved === false
  const canAdd = canConfigure && !notAdmin && !notApproved

  async function onAdd(e: FormEvent) {
    e.preventDefault()
    const normalized = normalizeHost(host)
    if (!HOST_RE.test(normalized)) {
      setHostError(t('apps.domains.invalidHost'))
      return
    }
    setHostError(null)
    setBusy(true)
    setError(undefined)
    try {
      const added = await addAppDomain(app.node.id, normalized)
      setHost('')
      toast(t('apps.domains.added', { host: added.host }))
      domains.reload()
    } catch (err) {
      setError(err)
    } finally {
      setBusy(false)
    }
  }

  return (
    <Stack gap={5}>
      <Card aria-labelledby="domains-default-title">
        <Stack gap={3}>
          <h2 id="domains-default-title">{t('apps.domains.defaultTitle')}</h2>
          {app.live_deployment ? (
            <CopyField label={t('apps.address')} value={domains.data?.default_url ?? app.url} />
          ) : (
            <Text tone="muted">{t('apps.address.later')}</Text>
          )}
        </Stack>
      </Card>

      <Card aria-labelledby="domains-custom-title">
        <Stack gap={4}>
          <Toolbar>
            <h2 id="domains-custom-title">{t('apps.domains')}</h2>
            <Actions>
              <Button size="sm" icon="refresh" onClick={domains.reload}>
                {t('apps.domains.refresh')}
              </Button>
            </Actions>
          </Toolbar>

          {notApproved && <Note>{t('apps.domains.notApproved', { space: tenant.name })}</Note>}
          {!notApproved && canConfigure && notAdmin && <Note>{t('apps.domains.notOwner', { space: tenant.name })}</Note>}
          {!canConfigure && <Text tone="muted" size="sm">{t('apps.domains.readOnly', { app: app.node.name })}</Text>}

          {canAdd && (
            <Stack as="form" gap={3} onSubmit={onAdd} aria-label={t('apps.domains.add')}>
              <Field label={t('apps.domains.hostLabel')} hint={t('apps.domains.hostHint')} error={hostError ?? undefined}>
                <TextInput
                  mono
                  value={host}
                  onChange={(e) => {
                    setHost(e.target.value)
                    if (hostError) setHostError(null)
                  }}
                  placeholder={t('apps.domains.hostPlaceholder')}
                  disabled={busy}
                />
              </Field>
              <AppErrorNote error={error} space={tenant.name} />
              <Actions align="start">
                <Button type="submit" variant="primary" busy={busy} disabled={busy || !host.trim()}>
                  {t('apps.domains.add')}
                </Button>
              </Actions>
            </Stack>
          )}

          {!canAdd && Boolean(error) && <AppErrorNote error={error} space={tenant.name} />}

          <Loaded state={domains} skeleton={2}>
            {({ items }) => (
              <List aria-label={t('apps.domains')}>
                {items.length === 0 && <ListEmpty>{t('apps.domains.empty')}</ListEmpty>}
                {items.map((d) => (
                  <DomainRow
                    key={d.id}
                    domain={d}
                    canRemove={canConfigure}
                    onRemove={async () => {
                      await removeAppDomain(app.node.id, d.id)
                      toast(t('apps.domains.removed', { host: d.host }))
                      domains.reload()
                    }}
                  />
                ))}
              </List>
            )}
          </Loaded>
          {Boolean(domains.staleError) && <ErrorNote error={domains.staleError} onRetry={domains.reload} />}
        </Stack>
      </Card>
    </Stack>
  )
}

function DomainRow({ domain, canRemove, onRemove }: { domain: AppDomain; canRemove: boolean; onRemove: () => Promise<void> }) {
  return (
    <ListRow block>
      <Row justify="between">
        <Row gap={2}>
          <Code>{domain.host}</Code>
          <Badge tone={stateTone[domain.state]}>{t('apps.domains.state', { state: domain.state })}</Badge>
        </Row>
        {canRemove && (
          <ConfirmButton
            size="sm"
            label={t('apps.domains.remove')}
            ariaLabel={t('apps.domains.remove.named', { host: domain.host })}
            title={t('apps.domains.remove.title', { host: domain.host })}
            message={t('apps.domains.remove.text', { host: domain.host })}
            confirmLabel={t('apps.domains.remove')}
            danger
            onConfirm={onRemove}
          />
        )}
      </Row>
      <Text tone="muted" size="sm" title={formatDate(domain.created_at)}>
        {t('apps.domains.addedWhen', { when: formatWhen(domain.created_at) })}
      </Text>
      {domain.error && <Note tone="danger">{domain.error}</Note>}
      {domain.dns_records.length > 0 && (
        <Stack gap={2}>
          <Text size="sm" weight="strong">
            {t('apps.domains.dnsIntro')}
          </Text>
          <List aria-label={t('apps.domains.dnsList', { host: domain.host })}>
            {domain.dns_records.map((rec, idx) => (
              <ListRow key={`${rec.type}-${rec.name}-${idx}`} block>
                <Row gap={2}>
                  <Badge>{rec.type}</Badge>
                  <Grow>
                    <CopyField label={t('apps.domains.dnsName', { type: rec.type })} value={rec.name} />
                  </Grow>
                </Row>
                <CopyField label={t('apps.domains.dnsValue', { type: rec.type })} value={rec.value} />
              </ListRow>
            ))}
          </List>
        </Stack>
      )}
    </ListRow>
  )
}
