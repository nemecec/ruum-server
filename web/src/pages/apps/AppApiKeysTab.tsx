// Partner API keys tab of an app (card B-3a, U-4c; docs/ux/apps/screens.md A15):
// lists partner API keys, creates new keys for external partner APIs declared in the live
// manifest (showing the secret once in SecretBox and clearing it on dialog close), and revokes
// active keys with confirmation. The secret is never logged or stored outside the open dialog.

import { useState, type FormEvent } from 'react'
import { usePagedApi } from '../../api/usePagedApi'
import { useTenant } from '../../app/tenant'
import { formatDate, formatDay, formatNumber, formatWhenInline } from '../../components/format'
import { t } from '../../i18n'
import {
  Actions,
  Badge,
  Button,
  Card,
  Checkbox,
  Code,
  ConfirmButton,
  Dialog,
  Field,
  Fieldset,
  List,
  ListEmpty,
  ListRow,
  Loaded,
  LoadMore,
  Note,
  Row,
  SecretBox,
  Select,
  shownName,
  Stack,
  Text,
  TextInput,
  Toolbar,
  useToast,
} from '../../ui'
import { createAppApiKey, listAppApiKeys, revokeAppApiKey, type App, type AppApiKey } from './api'
import { AppErrorNote } from './AppError'

type ExternalApiSpec = { name: string; scopes: string[] }

/**
 * Extracts external HTTP APIs that accept partner keys (`visibility: external`, `audience`
 * includes `partners`) from the live deployment's `app.yaml`.
 */
function externalPartnerApis(app: App): ExternalApiSpec[] {
  const manifest = app.live_deployment?.manifest as { apis?: unknown } | null | undefined
  if (!manifest?.apis || typeof manifest.apis !== 'object' || Array.isArray(manifest.apis)) return []
  const out: ExternalApiSpec[] = []
  for (const [name, raw] of Object.entries(manifest.apis as Record<string, unknown>)) {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) continue
    const spec = raw as { visibility?: unknown; protocol?: unknown; audience?: unknown; scopes?: unknown }
    if (spec.visibility !== 'external') continue
    if (spec.protocol !== undefined && spec.protocol !== 'http') continue
    const audience = Array.isArray(spec.audience) ? spec.audience : ['users']
    if (!audience.includes('partners')) continue
    let scopes: string[] = []
    if (Array.isArray(spec.scopes)) {
      scopes = spec.scopes.filter((s): s is string => typeof s === 'string')
    } else if (spec.scopes && typeof spec.scopes === 'object') {
      scopes = Object.keys(spec.scopes as Record<string, unknown>)
    }
    out.push({ name, scopes })
  }
  return out
}

export function AppApiKeysTab({ app }: { app: App }) {
  const canManage = Boolean(app.my_permissions?.configure)
  if (!canManage) {
    return <Note>{t('apps.apiKeys.noPermission', { app: shownName(app.node.name) })}</Note>
  }
  return <ApiKeysManager app={app} />
}

function ApiKeysManager({ app }: { app: App }) {
  const { toast } = useToast()
  const keys = usePagedApi((cursor) => listAppApiKeys(app.node.id, cursor), [app.node.id])
  const [creating, setCreating] = useState(false)
  const apis = externalPartnerApis(app)

  return (
    <Stack gap={4}>
      <Card aria-labelledby="apikeys-title">
        <Stack gap={4}>
          <Toolbar>
            <h2 id="apikeys-title">{t('apps.apiKeys.title')}</h2>
            <Actions>
              <Button variant="primary" icon="plus" onClick={() => setCreating(true)}>
                {t('apps.apiKeys.new')}
              </Button>
            </Actions>
          </Toolbar>
          <Text tone="muted" size="sm">
            {t('apps.apiKeys.intro')}
          </Text>
          <Loaded state={keys} skeleton={2}>
            {({ items }) => (
              <List aria-label={t('apps.apiKeys.title')}>
                {items.length === 0 && <ListEmpty>{t('apps.apiKeys.empty')}</ListEmpty>}
                {items.map((k) => (
                  <ApiKeyRow
                    key={k.id}
                    apiKey={k}
                    onRevoke={async () => {
                      await revokeAppApiKey(app.node.id, k.id)
                      toast(t('apps.apiKeys.revoked', { name: shownName(k.name) }))
                      keys.reload()
                    }}
                  />
                ))}
              </List>
            )}
          </Loaded>
          <LoadMore state={keys} />
        </Stack>
      </Card>
      {creating && (
        <CreateApiKeyDialog
          app={app}
          apis={apis}
          onCreated={keys.reload}
          onClose={() => setCreating(false)}
        />
      )}
    </Stack>
  )
}

function ApiKeyRow({ apiKey, onRevoke }: { apiKey: AppApiKey; onRevoke: () => Promise<void> }) {
  const revoked = Boolean(apiKey.revoked_at)
  const expired = !revoked && Date.parse(apiKey.expires_at) <= Date.now()
  const keyName = shownName(apiKey.name)
  return (
    <ListRow block undone={revoked}>
      <Row justify="between">
        <Row gap={2}>
          <Text as="span" weight="strong">
            {keyName}
          </Text>
          <Code>{shownName(apiKey.prefix)}</Code>
          {revoked ? (
            <Badge tone="neutral">{t('apps.apiKeys.status.revoked')}</Badge>
          ) : expired ? (
            <Badge tone="warning">{t('apps.apiKeys.status.expired')}</Badge>
          ) : (
            <Badge tone="success">{t('apps.apiKeys.status.active')}</Badge>
          )}
        </Row>
        {!revoked && (
          <ConfirmButton
            size="sm"
            label={t('apps.apiKeys.revoke')}
            ariaLabel={t('apps.apiKeys.revoke.named', { name: keyName })}
            title={t('apps.apiKeys.revoke.title', { name: keyName })}
            message={t('apps.apiKeys.revoke.text')}
            confirmLabel={t('apps.apiKeys.revoke.confirm')}
            danger
            onConfirm={onRevoke}
          />
        )}
      </Row>
      <Text tone="muted" size="sm">
        {t('apps.apiKeys.meta', {
          api: shownName(apiKey.api),
          scopes: apiKey.scopes.map(shownName).join(', '),
          rate: formatNumber(apiKey.rate_limit_per_minute),
        })}
      </Text>
      <Text tone="muted" size="sm">
        <span title={formatDate(apiKey.expires_at)}>{t('apps.apiKeys.expires', { date: formatDay(apiKey.expires_at) })}</span>
        {' · '}
        {apiKey.last_used_at
          ? t('apps.apiKeys.lastUsed', { when: formatWhenInline(apiKey.last_used_at) })
          : t('apps.apiKeys.neverUsed')}
      </Text>
    </ListRow>
  )
}

/**
 * Dialog to create a partner API key. Holds the one-time secret in local state only while the
 * confirmation view is open, and clears it immediately on close or unmount.
 */
function CreateApiKeyDialog({
  app,
  apis,
  onCreated,
  onClose,
}: {
  app: App
  apis: ExternalApiSpec[]
  onCreated: () => void
  onClose: () => void
}) {
  const { tenant } = useTenant()
  const [name, setName] = useState('')
  const [apiName, setApiName] = useState(apis[0]?.name ?? '')
  const [selectedScopes, setSelectedScopes] = useState<string[]>(() => (apis[0]?.scopes.length ? [apis[0].scopes[0]] : []))
  const [rateLimit, setRateLimit] = useState('60')
  const [expiresDays, setExpiresDays] = useState('90')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  // The one-time secret lives only in this dialog's state: the dialog unmounts when it closes, so
  // the secret goes with it. It is never logged or written to storage.
  const [secret, setSecret] = useState<string | null>(null)

  function handleClose() {
    if (busy) return
    setSecret(null)
    onClose()
  }

  const currentApi = apis.find((a) => a.name === apiName) ?? apis[0]

  function onApiChange(next: string) {
    setApiName(next)
    const spec = apis.find((a) => a.name === next)
    setSelectedScopes(spec?.scopes.length ? [spec.scopes[0]] : [])
  }

  function toggleScope(scope: string, on: boolean) {
    setSelectedScopes((prev) => (on ? (prev.includes(scope) ? prev : [...prev, scope]) : prev.filter((s) => s !== scope)))
  }

  async function submit(e: FormEvent) {
    e.preventDefault()
    if (!currentApi || !name.trim() || selectedScopes.length === 0) return
    const rate = Math.min(6000, Math.max(1, Math.round(Number(rateLimit) || 60)))
    const days = Math.min(365, Math.max(1, Math.round(Number(expiresDays) || 90)))
    setBusy(true)
    setError(undefined)
    try {
      const created = await createAppApiKey(app.node.id, {
        name: name.trim(),
        api: currentApi.name,
        scopes: selectedScopes,
        rate_limit_per_minute: rate,
        expires_in_days: days,
      })
      setSecret(created.secret)
      onCreated()
    } catch (err) {
      setError(err)
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog title={t('apps.apiKeys.new')} open onClose={handleClose}>
      {secret !== null ? (
        <Stack gap={4}>
          <Note tone="success">{t('apps.apiKeys.createdNote')}</Note>
          <SecretBox label={t('apps.apiKeys.secretLabel')} secret={secret} note={t('apps.apiKeys.secretNote')} />
          <Actions>
            <Button variant="primary" onClick={handleClose}>
              {t('common.done')}
            </Button>
          </Actions>
        </Stack>
      ) : apis.length === 0 ? (
        <Stack gap={4}>
          <Note>{t('apps.apiKeys.noExternalApis')}</Note>
          <Actions>
            <Button onClick={handleClose}>{t('ui.close')}</Button>
          </Actions>
        </Stack>
      ) : (
        <Stack as="form" gap={4} onSubmit={submit}>
          <Field label={t('apps.apiKeys.nameLabel')}>
            <TextInput
              required
              maxLength={100}
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t('apps.apiKeys.namePlaceholder')}
            />
          </Field>
          <Field label={t('apps.apiKeys.apiLabel')}>
            <Select value={currentApi?.name ?? ''} onChange={(e) => onApiChange(e.target.value)}>
              {apis.map((a) => (
                <option key={a.name} value={a.name}>
                  {shownName(a.name)}
                </option>
              ))}
            </Select>
          </Field>
          <Fieldset legend={t('apps.apiKeys.scopesLabel')}>
            <Stack gap={2}>
              {(currentApi?.scopes ?? []).map((scope) => (
                <Checkbox
                  key={scope}
                  label={shownName(scope)}
                  checked={selectedScopes.includes(scope)}
                  onChange={(e) => toggleScope(scope, e.target.checked)}
                />
              ))}
            </Stack>
          </Fieldset>
          <Row gap={3}>
            <Field label={t('apps.apiKeys.rateLabel')} grow>
              <TextInput
                type="number"
                min={1}
                max={6000}
                value={rateLimit}
                onChange={(e) => setRateLimit(e.target.value)}
              />
            </Field>
            <Field label={t('apps.apiKeys.expiresLabel')} grow>
              <TextInput
                type="number"
                min={1}
                max={365}
                value={expiresDays}
                onChange={(e) => setExpiresDays(e.target.value)}
              />
            </Field>
          </Row>
          <AppErrorNote error={error} space={tenant.name} />
          <Actions>
            <Button onClick={handleClose} disabled={busy}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              variant="primary"
              busy={busy}
              disabled={busy || !name.trim() || selectedScopes.length === 0}
            >
              {t('apps.apiKeys.createButton')}
            </Button>
          </Actions>
        </Stack>
      )}
    </Dialog>
  )
}
