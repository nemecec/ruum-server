// Access tab of an app (P-132, U-4c; docs/ux/apps/screens.md A9, A10):
// lists what the live app can reach (databases, files/folders, and other apps' APIs), flags
// when a ready preview changes those bindings, and offers a "Give access" helper that generates
// the exact `app.yaml` binding lines to add and deploy (since bindings are declared in app.yaml).

import { useState } from 'react'
import { Link } from 'react-router'
import { Actor } from '../../app/names'
import { tenantPath } from '../../app/tenant'
import { t } from '../../i18n'
import {
  Actions,
  Badge,
  Button,
  Card,
  Code,
  CopyField,
  Dialog,
  Field,
  Fieldset,
  Grow,
  List,
  ListRow,
  Note,
  Radio,
  Row,
  Stack,
  Text,
  TextInput,
  Toolbar,
} from '../../ui'
import type { App, AppBinding, Deployment } from './api'
import { deploymentChanges } from './changes'
import { versionNumbers } from './status'
import { deploymentTitle } from './useAppData'

function previewChangingAccess(app: App, deployments: Deployment[]): Deployment | null {
  const live = app.live_deployment
  const ready = deployments.filter((d) => d.environment === 'preview' && d.state === 'ready')
  for (const p of ready) {
    const diff = deploymentChanges(p, live)
    if (diff?.some((c) => c.kind.startsWith('access.') || c.kind.startsWith('api.'))) return p
  }
  return null
}

export function AppAccessTab({ app, deployments, tenantId }: { app: App; deployments: Deployment[] ; tenantId: string }) {
  const [giving, setGiving] = useState(false)
  const live = app.live_deployment
  const bindings: AppBinding[] = live?.bindings ?? []
  const nodeBindings = bindings.filter((b) => b.kind !== 'api')
  const apiBindings = bindings.filter((b) => b.kind === 'api')
  const changingPreview = previewChangingAccess(app, deployments)
  const numbers = versionNumbers(deployments)
  const canDeploy = Boolean(app.my_permissions?.deploy)

  return (
    <Stack gap={4}>
      <Card aria-labelledby="app-access-title">
        <Stack gap={4}>
          <Toolbar>
            <h2 id="app-access-title">{t('apps.tab.access')}</h2>
            {canDeploy && (
              <Actions>
                <Button variant="primary" onClick={() => setGiving(true)}>
                  {t('apps.access.give')}
                </Button>
              </Actions>
            )}
          </Toolbar>

          <Text tone="muted" size="sm">
            {t('apps.access.intro', { app: app.node.name })}
          </Text>

          {changingPreview && (
            <Note>
              {t('apps.access.previewChanges', { name: deploymentTitle(changingPreview, numbers) })}{' '}
              <Link to={tenantPath(tenantId, 'apps', app.node.id, 'versions', changingPreview.id)}>
                {t('apps.access.seePreview')}
              </Link>
            </Note>
          )}

          {bindings.length === 0 ? (
            <Text tone="muted">{t('apps.access.empty', { app: app.node.name })}</Text>
          ) : (
            <Stack gap={4}>
              {nodeBindings.length > 0 && (
                <Stack gap={2}>
                  <h3>{t('apps.access.nodesHeading')}</h3>
                  <List aria-label={t('apps.access.nodesHeading')}>
                    {nodeBindings.map((b) => (
                      <ListRow key={b.name}>
                        <Grow>
                          <Row gap={2}>
                            <Code>{b.name}</Code>
                            {b.target_name ? (
                              <Link to={tenantPath(tenantId, 'item', b.target_node_id)}>{b.target_name}</Link>
                            ) : (
                              <Text as="span" tone="muted">
                                {t('apps.access.hiddenTarget')}
                              </Text>
                            )}
                            <Badge>{t(b.role === 'edit' ? 'apps.changes.access.edit' : 'apps.changes.access.read')}</Badge>
                          </Row>
                          <Text as="span" tone="muted" size="sm" block>
                            {t('apps.access.givenBy')}{' '}
                            <Actor pair={b.granted_by} />
                          </Text>
                        </Grow>
                      </ListRow>
                    ))}
                  </List>
                </Stack>
              )}

              {apiBindings.length > 0 && (
                <Stack gap={2}>
                  <h3>{t('apps.access.apisHeading')}</h3>
                  <List aria-label={t('apps.access.apisHeading')}>
                    {apiBindings.map((b) => (
                      <ListRow key={b.name}>
                        <Grow>
                          <Row gap={2}>
                            <Code>{b.name}</Code>
                            <Text as="span" weight="strong">
                              {b.target_name ?? t('apps.access.hiddenTarget')}
                            </Text>
                            {b.api && <Badge>{b.api}</Badge>}
                          </Row>
                          <Text as="span" tone="muted" size="sm" block>
                            {t('apps.access.scopesLine', { scopes: b.scopes.join(', ') })}
                            {' · '}
                            {t('apps.access.givenBy')}{' '}
                            <Actor pair={b.granted_by} />
                          </Text>
                        </Grow>
                      </ListRow>
                    ))}
                  </List>
                </Stack>
              )}
            </Stack>
          )}

          <Text tone="muted" size="sm">
            {t('apps.access.previewNote')}
          </Text>
        </Stack>
      </Card>

      {giving && <GiveAppAccessDialog app={app} onClose={() => setGiving(false)} />}
    </Stack>
  )
}

function GiveAppAccessDialog({ app, onClose }: { app: App; onClose: () => void }) {
  const [kind, setKind] = useState<'database' | 'file' | 'api'>('database')
  const [name, setName] = useState('db')
  const [target, setTarget] = useState('../database')
  const [role, setRole] = useState<'view' | 'edit'>('view')
  const [apiName, setApiName] = useState('orders')
  const [scopes, setScopes] = useState('orders.read')

  const cleanName = name.trim() || 'binding'
  const cleanTarget = target.trim() || '../target'
  const effectiveRole = kind === 'file' ? 'view' : role
  // i18n-ignore: YAML manifest snippet for app.yaml
  const yamlSnippet =
    kind === 'api'
      ? `bindings:\n  ${cleanName}:\n    node: ${cleanTarget}\n    api: ${apiName.trim() || 'api'}\n    scopes: [${scopes
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean)
          .join(', ')}]`
      : `bindings:\n  ${cleanName}:\n    node: ${cleanTarget}\n    role: ${effectiveRole}`

  return (
    <Dialog title={t('apps.access.dialogTitle', { app: app.node.name })} open size="md" onClose={onClose}>
      <Stack gap={4}>
        <Text tone="muted" size="sm">
          {t('apps.access.dialogIntro')}
        </Text>
        <Fieldset legend={t('apps.access.kindLegend')}>
          <Radio name="kind" checked={kind === 'database'} onChange={() => setKind('database')} label={t('apps.access.kind.database')} />
          <Radio name="kind" checked={kind === 'file'} onChange={() => setKind('file')} label={t('apps.access.kind.file')} />
          <Radio name="kind" checked={kind === 'api'} onChange={() => setKind('api')} label={t('apps.access.kind.api')} />
        </Fieldset>
        <Field label={t('apps.access.bindingName')}>
          <TextInput mono value={name} onChange={(e) => setName(e.target.value)} />
        </Field>
        <Field label={t('apps.access.targetPath')}>
          <TextInput mono value={target} onChange={(e) => setTarget(e.target.value)} />
        </Field>
        {kind === 'database' && (
          <Fieldset legend={t('apps.access.roleLegend')}>
            <Radio name="role" checked={role === 'view'} onChange={() => setRole('view')} label={t('apps.changes.access.read')} />
            <Radio name="role" checked={role === 'edit'} onChange={() => setRole('edit')} label={t('apps.changes.access.edit')} />
          </Fieldset>
        )}
        {kind === 'api' && (
          <>
            <Field label={t('apps.apiKeys.apiLabel')}>
              <TextInput mono value={apiName} onChange={(e) => setApiName(e.target.value)} />
            </Field>
            <Field label={t('apps.apiKeys.scopesLabel')}>
              <TextInput mono value={scopes} onChange={(e) => setScopes(e.target.value)} />
            </Field>
          </>
        )}
        <CopyField label={t('apps.access.yamlLabel')} value={yamlSnippet} wrap />
        <Actions>
          <Button variant="primary" onClick={onClose}>
            {t('ui.close')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}
