// Access tab of an app (P-132, U-4c; docs/ux/apps/screens.md A9, A10):
// lists what the live app can reach (databases, files/folders, and other apps' APIs), flags
// when a ready preview changes those bindings, and offers a "Give access" helper that generates
// the exact `app.yaml` binding lines to add and deploy (since bindings are declared in app.yaml).

import { useState } from 'react'
import { Link } from 'react-router'
import { useApi } from '../../api/useApi'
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
  shownName,
  Stack,
  Text,
  TextInput,
  Toolbar,
} from '../../ui'
import { getDeploymentChanges, type App, type AppBinding, type Deployment } from './api'
import { versionNumbers } from './status'
import { deploymentTitle } from './useAppData'

/** How many of the newest ready previews the tab asks the server about, one after the other. */
const CHECKED_PREVIEWS = 5

function changesBindings(c: { bindings_added: unknown[]; bindings_removed: unknown[]; hidden?: { kind: string }[] }): boolean {
  return (
    c.bindings_added.length > 0 ||
    c.bindings_removed.length > 0 ||
    Boolean(c.hidden?.some((h) => h.kind === 'binding' || h.kind === 'api_binding' || h.kind === 'binding_removed'))
  )
}

export function AppAccessTab({ app, deployments, tenantId }: { app: App; deployments: Deployment[] ; tenantId: string }) {
  const [giving, setGiving] = useState(false)
  const live = app.live_deployment
  const bindings: AppBinding[] = live?.bindings ?? []
  const nodeBindings = bindings.filter((b) => b.kind !== 'api')
  const apiBindings = bindings.filter((b) => b.kind === 'api')
  const canDeploy = Boolean(app.my_permissions?.deploy)
  const readyIds = deployments
    .filter((d) => d.environment === 'preview' && d.state === 'ready')
    .slice(0, CHECKED_PREVIEWS)
    .map((d) => d.id)
  const readyKey = readyIds.join(',')
  const changing = useApi(async () => {
    if (!canDeploy || readyIds.length === 0) return null
    for (const id of readyIds) {
      try {
        const s = await getDeploymentChanges(app.node.id, id, true)
        if (changesBindings(s.changes)) return deployments.find((d) => d.id === id) ?? null
      } catch {
        // Ignore previews whose summary cannot be read here; the publish dialog shows the error.
      }
    }
    return null
  }, [app.node.id, canDeploy, readyKey, live?.id])
  const changingPreview = changing.data ?? null
  const numbers = versionNumbers(deployments)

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
            {t('apps.access.intro', { app: shownName(app.node.name) })}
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
            <Text tone="muted">{t('apps.access.empty', { app: shownName(app.node.name) })}</Text>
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
                            <Code>{shownName(b.name)}</Code>
                            {b.target_name ? (
                              <Link to={tenantPath(tenantId, 'item', b.target_node_id)}>{shownName(b.target_name)}</Link>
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
                            <Code>{shownName(b.name)}</Code>
                            <Text as="span" weight="strong">
                              {b.target_name ? shownName(b.target_name) : t('apps.access.hiddenTarget')}
                            </Text>
                            {b.api && <Badge name>{shownName(b.api)}</Badge>}
                          </Row>
                          <Text as="span" tone="muted" size="sm" block>
                            {t('apps.access.scopesLine', { scopes: b.scopes.map(shownName).join(', ') })}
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

/** The name of a binding and of an API (`propertyNames` and `api` of app.schema.json). */
const BINDING_NAME = /^[a-z][a-z0-9_]{0,31}$/
/** One API scope (`$defs.scope` of app.schema.json). */
const SCOPE = /^[a-z][a-z0-9_.]{0,63}$/

/**
 * The `app.yaml` lines of one binding. Names are checked against the manifest patterns before;
 * the path is the person's text, so it is written as a quoted string (JSON is valid YAML): a `#`
 * or `: ` in it stays part of the path.
 */
function bindingYaml(b: { name: string; node: string; role: 'view' | 'edit' } | { name: string; node: string; api: string; scopes: string[] }): string {
  const lines = ['bindings:', `  ${b.name}:`, `    node: ${JSON.stringify(b.node)}`]
  if ('api' in b) {
    lines.push(`    api: ${b.api}`, `    scopes: [${b.scopes.map((x) => JSON.stringify(x)).join(', ')}]`)
  } else {
    lines.push(`    role: ${b.role}`)
  }
  return lines.join('\n')
}

function GiveAppAccessDialog({ app, onClose }: { app: App; onClose: () => void }) {
  const [kind, setKind] = useState<'database' | 'file' | 'api'>('database')
  const [name, setName] = useState('db')
  const [target, setTarget] = useState('../database')
  const [role, setRole] = useState<'view' | 'edit'>('view')
  const [apiName, setApiName] = useState('orders')
  const [scopes, setScopes] = useState('orders.read')

  const cleanName = name.trim()
  const cleanTarget = target.trim()
  const cleanApi = apiName.trim()
  const scopeList = [...new Set(scopes.split(',').map((x) => x.trim()).filter(Boolean))]
  const nameError = BINDING_NAME.test(cleanName) ? undefined : t('apps.access.nameInvalid')
  const apiError = kind === 'api' && !BINDING_NAME.test(cleanApi) ? t('apps.access.nameInvalid') : undefined
  const scopesError = kind === 'api' && (scopeList.length === 0 || !scopeList.every((x) => SCOPE.test(x))) ? t('apps.access.scopesInvalid') : undefined
  const valid = !nameError && !apiError && !scopesError && cleanTarget.length > 0
  const effectiveRole = kind === 'file' ? 'view' : role
  const yamlSnippet = !valid
    ? null
    : kind === 'api'
      ? bindingYaml({ name: cleanName, node: cleanTarget, api: cleanApi, scopes: scopeList })
      : bindingYaml({ name: cleanName, node: cleanTarget, role: effectiveRole })

  return (
    <Dialog title={t('apps.access.dialogTitle', { app: shownName(app.node.name) })} open size="md" onClose={onClose}>
      <Stack gap={4}>
        <Text tone="muted" size="sm">
          {t('apps.access.dialogIntro')}
        </Text>
        <Fieldset legend={t('apps.access.kindLegend')}>
          <Radio name="kind" checked={kind === 'database'} onChange={() => setKind('database')} label={t('apps.access.kind.database')} />
          <Radio name="kind" checked={kind === 'file'} onChange={() => setKind('file')} label={t('apps.access.kind.file')} />
          <Radio name="kind" checked={kind === 'api'} onChange={() => setKind('api')} label={t('apps.access.kind.api')} />
        </Fieldset>
        <Field label={t('apps.access.bindingName')} error={nameError}>
          <TextInput mono maxLength={32} value={name} aria-invalid={nameError ? true : undefined} onChange={(e) => setName(e.target.value)} />
        </Field>
        <Field label={t('apps.access.targetPath')}>
          <TextInput mono required maxLength={1000} value={target} onChange={(e) => setTarget(e.target.value)} />
        </Field>
        {kind === 'database' && (
          <Fieldset legend={t('apps.access.roleLegend')}>
            <Radio name="role" checked={role === 'view'} onChange={() => setRole('view')} label={t('apps.changes.access.read')} />
            <Radio name="role" checked={role === 'edit'} onChange={() => setRole('edit')} label={t('apps.changes.access.edit')} />
          </Fieldset>
        )}
        {kind === 'api' && (
          <>
            <Field label={t('apps.apiKeys.apiLabel')} error={apiError}>
              <TextInput mono maxLength={32} value={apiName} aria-invalid={apiError ? true : undefined} onChange={(e) => setApiName(e.target.value)} />
            </Field>
            <Field label={t('apps.apiKeys.scopesLabel')} error={scopesError}>
              <TextInput mono value={scopes} aria-invalid={scopesError ? true : undefined} onChange={(e) => setScopes(e.target.value)} />
            </Field>
          </>
        )}
        {yamlSnippet && <CopyField label={t('apps.access.yamlLabel')} value={yamlSnippet} wrap />}
        <Actions>
          <Button variant="primary" onClick={onClose}>
            {t('ui.close')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}
