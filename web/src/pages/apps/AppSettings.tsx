// The Settings tab of an app (card UI-APPS; docs/ux/apps/screens.md A15 and A12): who can use it,
// its app roles and who holds them, the names of its secrets, and its address. Public apps need the
// approval of Ruum's team for the space (decision 22): the page says so instead of a raw error.

import { useState, type FormEvent } from 'react'
import { useApi } from '../../api/useApi'
import type { Schemas } from '../../api/client'
import { useSession } from '../../app/useSession'
import { useTenant } from '../../app/tenant'
import {
  Actions,
  Badge,
  Button,
  Card,
  Code,
  ConfirmDialog,
  CopyField,
  ErrorNote,
  Field,
  Fieldset,
  List,
  ListEmpty,
  ListRow,
  Loaded,
  Note,
  Radio,
  Row,
  Select,
  Stack,
  Text,
  TextInput,
  useToast,
} from '../../ui'
import { t } from '../../i18n'
import { addRoleGrant, getTenant, listRoleGrants, listRoles, removeRoleGrant, updateSettings, type App, type AppRole, type RoleGrant } from './api'
import { AppErrorNote } from './AppError'

export function AppSettingsTab({ app, onChanged }: { app: App; onChanged: () => void }) {
  const { tenant } = useTenant()
  // The space as the server has it now: `app_approval` may be newer than the space list.
  const space = useApi(() => getTenant(tenant.id), [tenant.id])
  const approval = space.data?.app_approval
  return (
    <Stack gap={5}>
      <AccessCard app={app} publicApproved={approval?.public_apps} onChanged={onChanged} />
      <RolesCard app={app} />
      <SecretsCard app={app} />
      <AddressCard app={app} domainsApproved={approval?.custom_domains} />
    </Stack>
  )
}

/**
 * Who can use it: people you share it with, or anyone on the internet. "Anyone on the internet"
 * needs Ruum's approval for the space (`Tenant.app_approval.public_apps`), and in a team space an
 * owner or admin. When the space's approval is not known, the server's answer says it
 * (`public_apps_not_allowed`), in the same words.
 */
function AccessCard({ app, publicApproved, onChanged }: { app: App; publicApproved: boolean | undefined; onChanged: () => void }) {
  const { tenant, isAdmin } = useTenant()
  const { toast } = useToast()
  const [access, setAccess] = useState(app.settings.access ?? 'platform')
  const [error, setError] = useState<unknown>()
  const [busy, setBusy] = useState(false)
  const [confirm, setConfirm] = useState(false)
  const canChange = Boolean(app.my_permissions?.configure)
  const notApproved = publicApproved === false
  const notAdmin = tenant.kind === 'team' && !isAdmin
  const publicBlocked = notApproved || notAdmin
  const current = app.settings.access ?? 'platform'

  async function save() {
    setBusy(true)
    setError(undefined)
    try {
      await updateSettings(app.node.id, { access })
      toast(t('apps.settings.saved'))
      onChanged()
    } catch (e) {
      setError(e)
    } finally {
      setBusy(false)
    }
  }

  function submit(e: FormEvent) {
    e.preventDefault()
    if (access === 'public' && current !== 'public') setConfirm(true)
    else void save()
  }

  return (
    <Card aria-labelledby="access-title">
      <Stack as="form" gap={3} onSubmit={submit}>
        <h2 id="access-title">{t('apps.settings.access')}</h2>
        <Fieldset legend={t('apps.settings.access.legend')} plain>
          <Radio
            name="access"
            checked={access === 'platform'}
            disabled={!canChange}
            onChange={() => setAccess('platform')}
            label={t('apps.settings.access.platform')}
          />
          <Radio
            name="access"
            checked={access === 'public'}
            disabled={!canChange || (publicBlocked && current !== 'public')}
            onChange={() => setAccess('public')}
            aria-describedby={publicBlocked ? 'public-why' : undefined}
            label={t('apps.settings.access.public')}
          />
        </Fieldset>
        {notApproved ? (
          <Note id="public-why">{t('apps.error.publicNotApproved', { space: tenant.name })}</Note>
        ) : notAdmin ? (
          <Note id="public-why">{t('apps.error.publicNotOwner', { space: tenant.name })}</Note>
        ) : null}
        {!canChange && <Text tone="muted" size="sm">{t('apps.settings.readOnly', { app: app.node.name })}</Text>}
        <AppErrorNote error={error} space={tenant.name} />
        {canChange && (
          <Actions align="start">
            <Button type="submit" variant="primary" busy={busy} disabled={busy || access === current}>
              {t('common.save')}
            </Button>
          </Actions>
        )}
      </Stack>
      {confirm && (
        <ConfirmDialog
          title={t('apps.settings.public.title', { app: app.node.name })}
          message={t('apps.settings.public.text')}
          confirmLabel={t('apps.settings.public.confirm')}
          onClose={() => setConfirm(false)}
          onConfirm={async () => {
            setConfirm(false)
            await save()
          }}
        />
      )}
    </Card>
  )
}

/** The grantee of an app role in words. */
function granteeName(g: RoleGrant, space: string): string {
  switch (g.grantee.type) {
    case 'user':
      return g.grantee.display_name || g.grantee.email || t('apps.roles.someone')
    case 'email':
      return g.grantee.email
    case 'tenant_members':
      return t('apps.roles.everyone', { space })
  }
}

/**
 * True when the person may give and take app roles: `share` on the app, or an active grant of the
 * role that app.yaml marks `grants_roles` (addAppRoleGrant: "a holder of the role that the manifest
 * marks `grants_roles`"), to them or to everyone in the space they are a member of. The server
 * checks it again on each change.
 */
function canManageRoles(app: App, roles: AppRole[], grants: RoleGrant[], me: { userId: string; member: boolean }): boolean {
  if (app.my_permissions?.share) return true
  const granting = new Set(roles.filter((r) => r.active && r.grants_roles).map((r) => r.name))
  return grants.some(
    (g) => granting.has(g.role) && ((g.grantee.type === 'user' && g.grantee.id === me.userId) || (g.grantee.type === 'tenant_members' && me.member)),
  )
}

/**
 * App roles (design 9.3): the roles of the live version, with their holders (every page of them).
 * Names and descriptions come from the app (untrusted text, shown as plain text); whether a role
 * may give every app role is said by Ruum, not by the app's words, and a grant of that role asks
 * once more. People with `share`, and holders of that role, give and take them.
 */
function RolesCard({ app }: { app: App }) {
  const { tenant, role: myRole } = useTenant()
  const { me } = useSession()
  const { toast } = useToast()
  const roles = useApi(async () => {
    const [r, g] = await Promise.all([listRoles(app.node.id), listRoleGrants(app.node.id)])
    return { roles: r.items, grants: g.items, complete: g.complete }
  }, [app.node.id])
  const [role, setRole] = useState('')
  const [who, setWho] = useState<'email' | 'everyone'>('email')
  const [email, setEmail] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const [asking, setAsking] = useState<{ role: string; grantee: Schemas['Grantee']; whoText: string } | null>(null)

  async function give(r: string, grantee: Schemas['Grantee'], whoText: string) {
    setBusy(true)
    setError(undefined)
    try {
      await addRoleGrant(app.node.id, r, grantee)
      toast(t('apps.roles.given', { role: r, who: whoText }))
      setEmail('')
      roles.reload()
    } catch (err) {
      setError(err)
    } finally {
      setBusy(false)
    }
  }

  function submit(e: FormEvent, list: AppRole[]) {
    e.preventDefault()
    const r = role || list[0].name
    const grantee: Schemas['Grantee'] = who === 'everyone' ? { type: 'tenant_members' } : { type: 'email', email: email.trim() }
    const whoText = who === 'everyone' ? t('apps.roles.everyone', { space: tenant.name }) : email.trim()
    // The power to give every app role comes from app.yaml: the person confirms it in Ruum's words.
    if (list.find((x) => x.name === r)?.grants_roles) setAsking({ role: r, grantee, whoText })
    else void give(r, grantee, whoText)
  }

  return (
    <Card aria-labelledby="roles-title">
      <Stack gap={3}>
        <h2 id="roles-title">{t('apps.roles')}</h2>
        <Text tone="muted" size="sm">
          {t('apps.roles.intro')}
        </Text>
        <Loaded state={roles}>
          {({ roles: list, grants, complete }) => {
            const active = list.filter((r) => r.active)
            const canShare = canManageRoles(app, list, grants, { userId: me.user.id, member: myRole !== 'guest' })
            if (list.length === 0) return <Text>{app.live_deployment ? t('apps.roles.none') : t('apps.roles.noLive')}</Text>
            return (
              <Stack gap={3}>
                <List>
                  {list.map((r) => {
                    const holders = grants.filter((g) => g.role === r.name)
                    const missing = Math.max(0, r.holders - holders.length)
                    return (
                      <ListRow key={r.name} block>
                        <Row gap={2}>
                          <Code>{r.name}</Code>
                          {r.default && <Badge>{t('apps.roles.default')}</Badge>}
                          {r.grants_roles && <Badge tone="warning">{t('apps.roles.grantsRoles')}</Badge>}
                          {!r.active && <Badge tone="warning">{t('apps.roles.inactive')}</Badge>}
                        </Row>
                        {/* The app's own text: plain text, marked as the app's. */}
                        <Text size="sm" title={t('apps.roles.fromApp')}>
                          {r.description}
                        </Text>
                        {r.default && (
                          <Text size="sm" tone="muted">
                            {t('apps.roles.defaultHelp', { app: app.node.name })}
                          </Text>
                        )}
                        {r.grants_roles && (
                          <Text size="sm" tone="muted">
                            {t('apps.roles.grantsRolesHelp')}
                          </Text>
                        )}
                        {holders.length > 0 && (
                          <List aria-label={t('apps.roles.holders', { role: r.name })}>
                            {holders.map((g) => (
                              <ListRow key={g.id}>
                                <Text as="span">{granteeName(g, tenant.name)}</Text>
                                {canShare && (
                                  <Button
                                    size="sm"
                                    aria-label={t('apps.roles.remove.named', { role: r.name, who: granteeName(g, tenant.name) })}
                                    onClick={async () => {
                                      setError(undefined)
                                      try {
                                        await removeRoleGrant(app.node.id, g.id)
                                        toast(t('apps.roles.removed', { role: r.name, who: granteeName(g, tenant.name) }))
                                        roles.reload()
                                      } catch (err) {
                                        setError(err)
                                      }
                                    }}
                                  >
                                    {t('apps.roles.remove')}
                                  </Button>
                                )}
                              </ListRow>
                            ))}
                          </List>
                        )}
                        {(missing > 0 || !complete) && (
                          <Note tone="warning">{t('apps.roles.holdersMissing', { n: missing })}</Note>
                        )}
                      </ListRow>
                    )
                  })}
                </List>
                {canShare && active.length > 0 && (
                  <Stack as="form" gap={3} onSubmit={(e: FormEvent) => submit(e, active)} aria-label={t('apps.roles.give')}>
                    <h3>{t('apps.roles.give')}</h3>
                    <Field label={t('apps.roles.role')}>
                      <Select value={role || active[0].name} onChange={(e) => setRole(e.target.value)} width="auto">
                        {active.map((r) => (
                          <option key={r.name} value={r.name}>
                            {r.grants_roles ? t('apps.roles.option.grantsRoles', { role: r.name }) : r.name}
                          </option>
                        ))}
                      </Select>
                    </Field>
                    <Fieldset legend={t('apps.roles.who')}>
                      <Radio name="who" checked={who === 'email'} onChange={() => setWho('email')} label={t('apps.roles.who.email')} />
                      <Radio
                        name="who"
                        checked={who === 'everyone'}
                        onChange={() => setWho('everyone')}
                        label={t('apps.roles.everyone', { space: tenant.name })}
                      />
                    </Fieldset>
                    {who === 'email' && (
                      <Field label={t('apps.roles.email')} hint={t('apps.roles.includesUse')}>
                        <TextInput type="email" required value={email} onChange={(e) => setEmail(e.target.value)} placeholder={t('apps.roles.emailPlaceholder')} />
                      </Field>
                    )}
                    <Actions align="start">
                      <Button type="submit" busy={busy} disabled={busy || (who === 'email' && !email.trim())}>
                        {t('apps.roles.giveButton')}
                      </Button>
                    </Actions>
                  </Stack>
                )}
              </Stack>
            )
          }}
        </Loaded>
        <ErrorNote error={error} />
      </Stack>
      {asking && (
        <ConfirmDialog
          title={t('apps.roles.grantsRoles.title', { role: asking.role })}
          message={
            asking.grantee.type === 'tenant_members'
              ? t('apps.roles.grantsRoles.everyone', { role: asking.role, space: tenant.name })
              : t('apps.roles.grantsRoles.person', { role: asking.role, who: asking.whoText })
          }
          confirmLabel={t('apps.roles.giveButton')}
          danger={asking.grantee.type === 'tenant_members'}
          onClose={() => setAsking(null)}
          onConfirm={async () => {
            const a = asking
            setAsking(null)
            await give(a.role, a.grantee, a.whoText)
          }}
        />
      )}
    </Card>
  )
}

type SecretInfo = { name: string; generated: boolean }

/** The secrets that the live version's app.yaml names: a list of names, or names with `generate` or `entered`. */
function manifestSecrets(app: App): SecretInfo[] {
  const s = app.live_deployment?.manifest?.secrets as unknown
  if (Array.isArray(s)) return s.filter((x): x is string => typeof x === 'string').map((name) => ({ name, generated: false }))
  if (s && typeof s === 'object') {
    return Object.entries(s as Record<string, unknown>).map(([name, v]) => ({
      name,
      generated: Boolean(v && typeof v === 'object' && 'generate' in (v as object)),
    }))
  }
  return []
}

/** Secrets, names only (APP-8): values are never shown. Entering a value is not in the API yet (planned). */
function SecretsCard({ app }: { app: App }) {
  const secrets = manifestSecrets(app)
  return (
    <Card aria-labelledby="secrets-title">
      <Stack gap={3}>
        <h2 id="secrets-title">{t('apps.secrets')}</h2>
        <List>
          {secrets.length === 0 && <ListEmpty>{app.live_deployment ? t('apps.secrets.none') : t('apps.secrets.noLive')}</ListEmpty>}
          {secrets.map((s) => (
            <ListRow key={s.name}>
              <Code>{s.name}</Code>
              <Text as="span" tone="muted" size="sm">
                {s.generated ? t('apps.secrets.generated') : t('apps.secrets.entered')}
              </Text>
            </ListRow>
          ))}
        </List>
        <Text tone="muted" size="sm">
          {t('apps.secrets.namesOnly')}
        </Text>
      </Stack>
    </Card>
  )
}

/** The address, and the space's approval for own domains (decision 22). */
function AddressCard({ app, domainsApproved }: { app: App; domainsApproved: boolean | undefined }) {
  const { tenant } = useTenant()
  return (
    <Card aria-labelledby="address-title">
      <Stack gap={3}>
        <h2 id="address-title">{t('apps.address')}</h2>
        {app.live_deployment ? <CopyField label={t('apps.address')} value={app.url} /> : <Text tone="muted">{t('apps.address.later')}</Text>}
        <h3>{t('apps.domains')}</h3>
        <Text tone="muted" size="sm">
          {domainsApproved ? t('apps.domains.later') : t('apps.domains.notApproved', { space: tenant.name })}
        </Text>
      </Stack>
    </Card>
  )
}
