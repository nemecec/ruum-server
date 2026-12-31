import { useState, type FormEvent } from 'react'
import { useSearchParams } from 'react-router'
import { client, unwrap, type Schemas } from '../api/client'
import { useApi } from '../api/useApi'
import { browser } from '../app/browser'
import { safeHref } from '../app/links'
import { clientIdOfRequest, redirectUriOfRequest } from '../app/oauth'
import { useSession } from '../app/useSession'
import { roleInline } from '../components/format'
import { accessSummary } from './agents/status'
import { ScopeFields } from './agents/ScopeFields'
import { Actions, Button, ErrorNote, Field, Fieldset, Indent, Loaded, Note, Page, Radio, Select, Stack, Text, TextInput, shownName } from '../ui'
import { currentIntl, t, tr } from '../i18n'

/** The host of a URL, or `null` for a malformed value (client metadata is not trusted). */
function hostOf(url: string | null | undefined): string | null {
  if (!url) return null
  try {
    return new URL(url).host
  } catch {
    return null
  }
}

/** The OAuth consent screen: `/oauth/consent?request=...`. Calls `oauthConsent`. */
export function OAuthConsentPage() {
  const [params] = useSearchParams()
  const request = params.get('request') ?? ''
  const { me, tenants } = useSession()
  const clientId = request ? clientIdOfRequest(request) : null
  const requestRedirect = request ? redirectUriOfRequest(request) : null
  const oauthClient = useApi(
    () =>
      clientId ? unwrap(client.GET('/v1/oauth/clients/{client_id}', { params: { path: { client_id: clientId } } })) : Promise.resolve(null),
    [clientId],
  )

  const [tenantId, setTenantId] = useState(me.user.home_tenant_id)
  const [mode, setMode] = useState<'new' | 'existing'>('new')
  const [agentId, setAgentId] = useState('')
  const [agentName, setAgentName] = useState('')
  // Defaults of journeys J5 step 3: only in a folder the person chooses, ending in 90 days.
  const [scope, setScope] = useState<Schemas['AgentScope']>(() => ({
    subtree: '',
    max_role: 'edit',
    expires_at: new Date(Date.now() + 90 * 86400_000).toISOString(),
  }))
  const [done, setDone] = useState(false)
  const [error, setError] = useState<unknown>()
  const [busy, setBusy] = useState(false)

  // The answer carries its space: while another space loads, or when that fails, no agent shows.
  const loadedAgents = useApi(
    async () => ({ tenantId, ...(await unwrap(client.GET('/v1/agents', { params: { header: { 'Ruum-Tenant': tenantId } } }))) }),
    [tenantId],
  )
  const agents = loadedAgents.data?.tenantId === tenantId ? loadedAgents.data.items : undefined

  if (!request) {
    return (
      <Page narrow id="main">
        <h1>{t('consent.ended.title')}</h1>
        <p>{t('consent.ended.text')}</p>
      </Page>
    )
  }

  // The app's own name goes back to the server as it is; the page shows it with hidden characters marked.
  const ownName = oauthClient.data?.client_name ?? t('actor.app')
  const appName = shownName(ownName)
  const rawSpaceName = tenants.find((m) => m.tenant.id === tenantId)?.tenant.name
  const folderMissing = mode === 'new' && scope.subtree === ''

  async function answer(approve: boolean) {
    setBusy(true)
    setError(undefined)
    try {
      const body: Schemas['OAuthConsentRequest'] = approve
        ? {
            request,
            approve: true,
            tenant_id: tenantId,
            ...(mode === 'existing' ? { agent_id: agentId } : { new_agent: { name: agentName.trim() || ownName, scope } }),
          }
        : { request, approve: false }
      const res = await unwrap(client.POST('/v1/oauth/consent', { body }))
      if (approve) setDone(true)
      browser.assign(res.redirect_to)
    } catch (e) {
      setError(e)
      setBusy(false)
    }
  }

  if (done) {
    return (
      <Page narrow id="main">
        <h1>{t('consent.done.title')}</h1>
        <p>{t('consent.done.text', { app: appName })}</p>
      </Page>
    )
  }

  function submit(e: FormEvent) {
    e.preventDefault()
    void answer(true)
  }

  return (
    <Page narrow id="main">
      <h1>{t('consent.title', { app: appName })}</h1>
      <Loaded state={oauthClient}>
        {(c) => {
          if (!c) {
            return (
              <Note tone="warning" role="note">
                {t('consent.noName')}
              </Note>
            )
          }
          const from = hostOf(c.client_uri)
          const shownFrom = from ? shownName(from) : null
          const href = c.client_uri ? safeHref(c.client_uri) : undefined
          // The redirect of this request when the UI can read it; otherwise the registered ones.
          const back = requestRedirect ? [hostOf(requestRedirect)] : c.redirect_uris.map((u) => hostOf(u))
          const good = back.filter((h): h is string => Boolean(h))
          const bad = good.length < back.length ? 'yes' : 'no'
          const backText = currentIntl().formatList(good.map(shownName), { type: 'unit' })
          return (
            <Stack>
              <Note tone="warning" role="note">
                {t('consent.unchecked')}
              </Note>
              <Text tone="muted">
                {shownFrom ? (
                  <>
                    {tr('consent.from', {
                      from: href ? (
                        <a href={href} rel="noreferrer noopener">
                          {shownFrom}
                        </a>
                      ) : (
                        shownFrom
                      ),
                    })}{' '}
                  </>
                ) : null}
                {requestRedirect
                  ? t('consent.back.will', { back: backText, hasGood: good.length ? 'yes' : 'no', bad })
                  : t('consent.back.can', { back: backText, many: good.length > 1 ? 'yes' : 'no', hasGood: good.length ? 'yes' : 'no', bad })}
              </Text>
            </Stack>
          )
        }}
      </Loaded>
      <p>{tr('consent.acts', { name: shownName(me.user.display_name), b: (chunks) => <strong>{chunks}</strong> })}</p>
      <Stack as="form" onSubmit={submit}>
        <Field label={t('shell.space')}>
          <Select
            value={tenantId}
            onChange={(e) => {
              setTenantId(e.target.value)
              setAgentId('')
              // A folder of one tenant is not valid in another.
              setScope((s) => ({ ...s, subtree: typeof s.subtree === 'string' ? '' : null }))
            }}
          >
            {tenants.map((m) => (
              <option key={m.tenant.id} value={m.tenant.id}>
                {shownName(m.tenant.name)}
              </option>
            ))}
          </Select>
        </Field>
        <Fieldset legend={t('consent.agent')}>
          <Radio name="mode" checked={mode === 'new'} onChange={() => setMode('new')} label={t('consent.agent.new')} />
          {mode === 'new' && (
            <Indent>
              <Field label={t('consent.agent.name')}>
                <TextInput value={agentName} placeholder={appName} onChange={(e) => setAgentName(e.target.value)} />
              </Field>
              <ScopeFields tenantId={tenantId} spaceName={rawSpaceName} scope={scope} onChange={setScope} idPrefix="consent" />
              {!folderMissing && <Note>{t('consent.summary', { summary: accessSummary(scope, null, rawSpaceName ?? null) })}</Note>}
            </Indent>
          )}
          <Radio
            name="mode"
            checked={mode === 'existing'}
            disabled={!agents?.length}
            onChange={() => setMode('existing')}
            label={t('consent.agent.existing')}
          />
          {mode === 'existing' && agents && (
            <Indent>
              <Field label={t('consent.agent.existing.label')}>
                <Select required value={agentId} onChange={(e) => setAgentId(e.target.value)}>
                  <option value="">{t('consent.agent.choose')}</option>
                  {agents
                    .filter((a) => !a.disabled_at)
                    .map((a) => (
                      <option key={a.id} value={a.id}>
                        {t('consent.agent.option', { name: shownName(a.name), role: roleInline[a.scope.max_role] })}
                      </option>
                    ))}
                </Select>
              </Field>
            </Indent>
          )}
        </Fieldset>
        <ErrorNote error={error} context={{ limit: 'agents' }} />
        <Actions>
          <Button disabled={busy} onClick={() => answer(false)}>
            {t('consent.deny')}
          </Button>
          <Button variant="primary" type="submit" disabled={busy || (mode === 'existing' && !agentId) || folderMissing}>
            {t('consent.allow')}
          </Button>
        </Actions>
        {folderMissing && (
          <Text tone="muted" size="sm">
            {t('consent.folderFirst')}
          </Text>
        )}
      </Stack>
    </Page>
  )
}
