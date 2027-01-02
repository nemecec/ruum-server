// The Settings tab of an app (card UI-APPS; docs/ux/apps/screens.md A15 and A12): who can use it,
// its app roles and who holds them, its secrets (names and state; values are entered, replaced and
// deleted, never shown), and its address. Public apps need the
// approval of Ruum's team for the space (decision 22): the page says so instead of a raw error.

import { useState, type FormEvent } from 'react'
import { useApi } from '../../api/useApi'
import { RuumApiError, type Schemas } from '../../api/client'
import { useSession } from '../../app/useSession'
import { useTenant } from '../../app/tenant'
import {
  Actions,
  Badge,
  Button,
  Card,
  Checkbox,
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
  revealHidden,
  shownName,
} from '../../ui'
import { t } from '../../i18n'
import {
  addRoleGrant,
  deleteSecret,
  getTenant,
  listRoleGrants,
  listRoles,
  listRetiredAddresses,
  listSecrets,
  removeRoleGrant,
  rotateSecret,
  setMovedFrom,
  setSecret,
  updateSettings,
  type App,
  type AppRole,
  type AppSecret,
  type RetiredAddress,
  type RoleGrant,
} from './api'
import { LogFieldsCard } from './LogFieldsCard'
import { AppErrorNote } from './AppError'
import { PrivacyCard, PublicPrivacy, useLogDays } from './AppPrivacy'
import { RollbackCard } from './RollbackCard'

export function AppSettingsTab({ app, onChanged }: { app: App; onChanged: () => void }) {
  const { tenant } = useTenant()
  // The space as the server has it now: `app_approval` may be newer than the space list.
  const space = useApi(() => getTenant(tenant.id), [tenant.id])
  const approval = space.data?.app_approval
  return (
    <Stack gap={5}>
      <ManifestAccessNote app={app} publicApproved={approval?.public_apps} onChanged={onChanged} />
      <AccessCard
        key={`${app.node.id}:${app.settings.access ?? 'platform'}:${app.settings.public_role ?? ''}`}
        app={app}
        publicApproved={approval?.public_apps}
        onChanged={onChanged}
      />
      <PrivacyCard
        key={`privacy:${app.node.id}:${app.settings.telemetry_mode ?? ''}:${app.settings.raw_copy_days ?? 0}`}
        app={app}
        onChanged={onChanged}
      />
      {app.my_permissions?.read_telemetry && <LogFieldsCard key={app.node.id} app={app} />}
      <RolesCard app={app} />
      <SecretsCard app={app} />
      <RollbackCard key={`rollback:${app.node.id}:${app.settings.auto_rollback?.enabled ?? true}`} app={app} onChanged={onChanged} />
      <AddressCard app={app} domainsApproved={approval?.custom_domains} />
    </Stack>
  )
}

/**
 * The `public_role` declared in `manifest` when it is a string naming one of the manifest's
 * `roles`, or `null` (decision 0010, card PUBROLE-1).
 */
export function manifestPublicRole(manifest: Record<string, unknown> | null | undefined): string | null {
  if (!manifest || typeof manifest.public_role !== 'string') return null
  const roles = manifest.roles
  if (!roles || typeof roles !== 'object' || Array.isArray(roles)) return null
  return Object.hasOwn(roles, manifest.public_role) ? manifest.public_role : null
}

/**
 * The role names that the app's live version declares, read from the live manifest that came with
 * `app` (so never from an older role list; Kimi's review of PUBROLE-1, findings 2 and 3).
 */
function liveRoleNames(app: App): string[] {
  const roles = (app.live_deployment?.manifest as Record<string, unknown> | null | undefined)?.roles
  if (!roles || typeof roles !== 'object' || Array.isArray(roles)) return []
  return Object.keys(roles)
}

/**
 * The role that visitors without an account really get once the app is public with `stored` as
 * its `public_role` (the server gives a stored role only while the live version declares it).
 */
function activePublicRole(app: App, stored: string | null): string | null {
  return stored !== null && liveRoleNames(app).includes(stored) ? stored : null
}

/**
 * True when the live version's app.yaml asks for `access: public` and the app is not public (card
 * APP-1). The first publish applies it only when the publisher may make the app public (the
 * space's approval, an owner or admin); otherwise the app stays open to people it is shared with,
 * and this page says so.
 */
export function manifestAsksPublic(app: App): boolean {
  const manifest = app.live_deployment?.manifest as { access?: unknown } | null | undefined
  return manifest?.access === 'public' && (app.settings.access ?? 'platform') !== 'public'
}

/** The browser storage key of a dismissed access note (card LIM-1, backlog P-161). */
const ACCESS_NOTE_KEY = 'ruum.apps.manifestAccessNote'

/**
 * The live deployment whose app.yaml note the person dismissed for this app, in this browser, or
 * null. The note is per user and app; the server has no place for such a choice yet (its
 * preferences hold the language only), so the browser keeps it.
 */
function dismissedAccessNote(userId: string, appId: string): string | null {
  try {
    return localStorage.getItem(`${ACCESS_NOTE_KEY}.${userId}.${appId}`)
  } catch {
    return null
  }
}

/**
 * "app.yaml asks for anyone on the internet" (card APP-1), with a one-click switch for the people
 * who may make the app public, or the reason why it cannot be public yet. The server checks the
 * same rules again (`updateAppSettings`): the space's approval and an owner or admin.
 *
 * Only people who can change the app's settings (`configure`) see it, and each can dismiss it for
 * the app (card LIM-1, backlog P-161). A dismissal holds for the live version it was made on: a
 * new live version whose app.yaml asks for public access again shows it again.
 */
export function ManifestAccessNote({ app, publicApproved, onChanged }: { app: App; publicApproved: boolean | undefined; onChanged: () => void }) {
  const { tenant, isAdmin } = useTenant()
  const { me } = useSession()
  const { toast } = useToast()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const live = app.live_deployment?.id ?? ''
  const [dismissed, setDismissed] = useState(() => dismissedAccessNote(me.user.id, app.node.id))
  const log = useLogDays(tenant.id, manifestAsksPublic(app))
  if (!manifestAsksPublic(app) || !app.my_permissions?.configure) return null
  if (dismissed !== null && dismissed === live) return null

  function dismiss() {
    try {
      localStorage.setItem(`${ACCESS_NOTE_KEY}.${me.user.id}.${app.node.id}`, live)
    } catch {
      // Storage can be off; the note then comes back on the next visit.
    }
    setDismissed(live)
  }
  const notApproved = publicApproved === false
  // Every space kind: the server checks the tenant role (Kimi review of APP-1, finding 2).
  const notAdmin = !isAdmin
  // The switch only once the space's approval is known to be on (the server checks it again).
  const canSwitch = Boolean(app.my_permissions?.configure) && publicApproved === true && !notAdmin
  const manifestRole = manifestPublicRole(app.live_deployment?.manifest as Record<string, unknown> | null | undefined)
  // A stored role wins over app.yaml's (the switch then sends only `access`); it applies only while
  // the live version declares it.
  const wantedRole = app.settings.public_role != null ? activePublicRole(app, app.settings.public_role) : manifestRole

  async function open() {
    setBusy(true)
    setError(undefined)
    try {
      const body: Schemas['UpdateAppSettingsRequest'] =
        app.settings.public_role == null && manifestRole != null ? { access: 'public', public_role: manifestRole } : { access: 'public' }
      await updateSettings(app.node.id, body)
      toast(t('apps.manifestAccess.done', { app: shownName(app.node.name) }))
      onChanged()
    } catch (e) {
      setError(e)
    } finally {
      setBusy(false)
    }
  }

  return (
    <Note
      tone="warning"
      action={
        <Actions>
          {canSwitch && (
            <Button busy={busy} disabled={busy || log.days === undefined} onClick={() => void open()}>
              {t('apps.settings.public.confirm')}
            </Button>
          )}
          <Button variant="quiet" onClick={dismiss}>
            {t('apps.manifestAccess.dismiss')}
          </Button>
        </Actions>
      }
    >
      <Stack gap={2}>
        <Text>{t('apps.manifestAccess.asks', { app: shownName(app.node.name) })}</Text>
        {notApproved ? (
          <Text>{t('apps.error.publicNotApproved', { space: shownName(tenant.name) })}</Text>
        ) : notAdmin ? (
          <Text>{t('apps.error.publicNotOwner', { space: shownName(tenant.name) })}</Text>
        ) : canSwitch ? (
          <>
            <Text>{t('apps.settings.public.text')}</Text>
            <Text>{wantedRole ? t('apps.settings.publicRole.role', { role: shownName(wantedRole) }) : t('apps.settings.publicRole.none')}</Text>
            <PublicPrivacy app={app} log={log} />
          </>
        ) : null}
        <AppErrorNote error={error} space={tenant.name} />
      </Stack>
    </Note>
  )
}

/** [`ManifestAccessNote`] with the space's approval read here (the Overview tab). */
export function ManifestAccessOfSpace({ app, onChanged }: { app: App; onChanged: () => void }) {
  const { tenant } = useTenant()
  const asks = manifestAsksPublic(app)
  const space = useApi(() => (asks ? getTenant(tenant.id) : Promise.resolve(null)), [tenant.id, asks])
  if (!asks || space.loading) return null
  return <ManifestAccessNote app={app} publicApproved={space.data?.app_approval?.public_apps} onChanged={onChanged} />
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
  const current = app.settings.access ?? 'platform'
  const currentRole = app.settings.public_role ?? null
  const [access, setAccess] = useState(current)
  const [publicRole, setPublicRole] = useState<string | null>(currentRole)
  const [error, setError] = useState<unknown>()
  const [busy, setBusy] = useState(false)
  const [confirm, setConfirm] = useState(false)
  const log = useLogDays(tenant.id, confirm)
  const canChange = Boolean(app.my_permissions?.configure)
  const notApproved = publicApproved === false
  const notAdmin = tenant.kind === 'team' && !isAdmin
  const publicBlocked = notApproved || notAdmin
  const activeRoles = liveRoleNames(app)
  const roleInactive = publicRole !== null && !activeRoles.includes(publicRole)
  const effectivePublicRole = activePublicRole(app, publicRole)
  const dirty = access !== current || publicRole !== currentRole

  async function save() {
    setBusy(true)
    setError(undefined)
    try {
      const body: Schemas['UpdateAppSettingsRequest'] = {}
      if (access !== current) body.access = access
      if (publicRole !== currentRole) body.public_role = publicRole
      await updateSettings(app.node.id, body)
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
        {canChange && (
          <Field label={t('apps.settings.publicRole')} hint={t('apps.settings.publicRole.help')}>
            <Select
              value={publicRole ?? ''}
              disabled={busy || (!app.live_deployment && currentRole === null)}
              onChange={(e) => setPublicRole(e.target.value || null)}
              width="auto"
            >
              <option value="">{t('apps.settings.publicRole.noRole')}</option>
              {roleInactive && publicRole && (
                <option value={publicRole} disabled>
                  {t('apps.settings.publicRole.inactiveOption', { role: shownName(publicRole) })}
                </option>
              )}
              {activeRoles.map((r) => (
                <option key={r} value={r}>
                  {shownName(r)}
                </option>
              ))}
            </Select>
          </Field>
        )}
        <Text size="sm" tone={roleInactive ? 'warning' : 'muted'}>
          {roleInactive && publicRole
            ? t('apps.settings.publicRole.inactive', { role: shownName(publicRole) })
            : effectivePublicRole
              ? t('apps.settings.publicRole.role', { role: shownName(effectivePublicRole) })
              : t('apps.settings.publicRole.none')}
        </Text>
        {notApproved ? (
          <Note id="public-why">{t('apps.error.publicNotApproved', { space: shownName(tenant.name) })}</Note>
        ) : notAdmin ? (
          <Note id="public-why">{t('apps.error.publicNotOwner', { space: shownName(tenant.name) })}</Note>
        ) : null}
        {!canChange && <Text tone="muted" size="sm">{t('apps.settings.readOnly', { app: shownName(app.node.name) })}</Text>}
        <AppErrorNote error={error} space={tenant.name} />
        {canChange && (
          <Actions align="start">
            <Button type="submit" variant="primary" busy={busy} disabled={busy || !dirty}>
              {t('common.save')}
            </Button>
          </Actions>
        )}
      </Stack>
      {confirm && (
        <ConfirmDialog
          title={t('apps.settings.public.title', { app: shownName(app.node.name) })}
          message={
            <Stack gap={3}>
              <Text>
                {effectivePublicRole
                  ? t('apps.settings.public.textWithRole', { role: shownName(effectivePublicRole) })
                  : t('apps.settings.public.textNoRole')}
              </Text>
              <PublicPrivacy app={app} log={log} />
            </Stack>
          }
          confirmLabel={t('apps.settings.public.confirm')}
          confirmDisabled={log.days === undefined}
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

/** The grantee of an app role in words, as shown (hidden characters are marked). */
function granteeName(g: RoleGrant, space: string): string {
  switch (g.grantee.type) {
    case 'user':
      return shownName(g.grantee.display_name || g.grantee.email || t('apps.roles.someone'))
    case 'email':
      // The server leaves the address out for a caller who may not see it.
      return shownName(g.grantee.email || t('apps.roles.someone'))
    case 'tenant_members':
      return t('apps.roles.everyone', { space: shownName(space) })
  }
}

/**
 * True when the person may give and take app roles: computed by the server (`manage_roles`:
 * `share` on the app, or an active holder of the live manifest's `grants_roles` role, backlog
 * P-133), falling back to `share` on an older server. The server checks it again on each change.
 */
function canManageRoles(app: App): boolean {
  return Boolean(app.my_permissions?.manage_roles ?? app.my_permissions?.share)
}

/**
 * App roles (design 9.3): the roles of the live version, with their holders (every page of them).
 * Names and descriptions come from the app (untrusted text, shown as plain text with hidden
 * characters marked; the requests send the names as they are); whether a role
 * may give every app role is said by Ruum, not by the app's words, and a grant of that role asks
 * once more. People with `share`, and holders of that role, give and take them.
 */
function RolesCard({ app }: { app: App }) {
  const { tenant } = useTenant()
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
      toast(t('apps.roles.given', { role: shownName(r), who: whoText }))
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
    const whoText = who === 'everyone' ? t('apps.roles.everyone', { space: shownName(tenant.name) }) : shownName(email.trim())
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
            const canShare = canManageRoles(app)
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
                          <Code>{shownName(r.name)}</Code>
                          {r.default && <Badge>{t('apps.roles.default')}</Badge>}
                          {r.active && app.settings.public_role === r.name && <Badge>{t('apps.roles.publicRole')}</Badge>}
                          {r.grants_roles && <Badge tone="warning">{t('apps.roles.grantsRoles')}</Badge>}
                          {!r.active && <Badge tone="warning">{t('apps.roles.inactive')}</Badge>}
                        </Row>
                        {/* The app's own text: plain text, marked as the app's. */}
                        <Text size="sm" title={t('apps.roles.fromApp')}>
                          {r.description && revealHidden(r.description)}
                        </Text>
                        {r.default && (
                          <Text size="sm" tone="muted">
                            {t('apps.roles.defaultHelp', { app: shownName(app.node.name) })}
                          </Text>
                        )}
                        {r.grants_roles && (
                          <Text size="sm" tone="muted">
                            {t('apps.roles.grantsRolesHelp')}
                          </Text>
                        )}
                        {holders.length > 0 && (
                          <List aria-label={t('apps.roles.holders', { role: shownName(r.name) })}>
                            {holders.map((g) => (
                              <ListRow key={g.id}>
                                <Text as="span">{granteeName(g, tenant.name)}</Text>
                                {canShare && (
                                  <Button
                                    size="sm"
                                    aria-label={t('apps.roles.remove.named', { role: shownName(r.name), who: granteeName(g, tenant.name) })}
                                    onClick={async () => {
                                      setError(undefined)
                                      try {
                                        await removeRoleGrant(app.node.id, g.id)
                                        const whoText = granteeName(g, tenant.name)
                                        const back = g.grantee
                                        // Without the address (the server hides it from some callers) there is
                                        // nobody to give the role back to.
                                        const undo =
                                          back.type === 'email' && !back.email
                                            ? undefined
                                            : async () => {
                                                // The space of the app: the person can be in another one by now.
                                                await addRoleGrant(app.node.id, r.name, back as Schemas['Grantee'], app.node.tenant_id)
                                                roles.reload()
                                                return t('apps.roles.given', { role: shownName(r.name), who: whoText })
                                              }
                                        toast(t('apps.roles.removed', { role: shownName(r.name), who: whoText }), undo && { undo })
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
                            {r.grants_roles ? t('apps.roles.option.grantsRoles', { role: shownName(r.name) }) : shownName(r.name)}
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
                        label={t('apps.roles.everyone', { space: shownName(tenant.name) })}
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
          title={t('apps.roles.grantsRoles.title', { role: shownName(asking.role) })}
          message={
            asking.grantee.type === 'tenant_members'
              ? t('apps.roles.grantsRoles.everyone', { role: shownName(asking.role), space: shownName(tenant.name) })
              : t('apps.roles.grantsRoles.person', { role: shownName(asking.role), who: asking.whoText })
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

/**
 * The secrets that the live version's app.yaml names (a list of names, or names with `generate`
 * or `entered`), as rows without state: what a person without edit sees.
 */
function manifestSecrets(app: App): AppSecret[] {
  const s = app.live_deployment?.manifest?.secrets as unknown
  const row = (name: string, generated: boolean): AppSecret => ({
    name,
    kind: generated ? 'generated' : 'entered',
    set: false,
    preview: false,
    rotate_days: null,
    set_at: null,
    rotated_at: null,
  })
  if (Array.isArray(s)) return s.filter((x): x is string => typeof x === 'string').map((name) => row(name, false))
  if (s && typeof s === 'object') {
    return Object.entries(s as Record<string, unknown>).map(([name, v]) => row(name, Boolean(v && typeof v === 'object' && 'generate' in (v as object))))
  }
  return []
}

/**
 * Secrets (card W-4; APP-8): names and state only, never a value, also not to the person who
 * entered it. People who manage the app enter a value (a password field, sent once), replace it,
 * delete it, choose whether previews get it, and make a new value for a secret Ruum generates.
 * Everyone else with edit sees the names.
 */
function SecretsCard({ app }: { app: App }) {
  const { tenant } = useTenant()
  const { toast } = useToast()
  // listAppSecrets needs edit (deploy); a person who only uses the app sees the names that the
  // live app.yaml declares, without their state.
  const canList = Boolean(app.my_permissions?.deploy)
  const secrets = useApi(
    () => (canList ? listSecrets(app.node.id) : Promise.resolve({ items: manifestSecrets(app) })),
    [app.node.id, canList],
  )
  const canChange = Boolean(app.my_permissions?.configure)
  const [editing, setEditing] = useState<string | null>(null)
  const [value, setValue] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const [asking, setAsking] = useState<{ kind: 'delete' | 'rotate'; name: string } | null>(null)

  async function run(work: () => Promise<unknown>, done: string) {
    setBusy(true)
    setError(undefined)
    try {
      await work()
      toast(done)
      secrets.reload()
    } catch (e) {
      setError(e)
    } finally {
      setBusy(false)
    }
  }

  async function save(e: FormEvent, name: string) {
    e.preventDefault()
    if (!value) return
    const sent = value
    // The value leaves the page's state and the input before the request goes out, so it is not
    // kept while the request waits (or forever, if it never answers); saved or not, the person
    // enters it again to change it (Kimi review of W-4, finding 3).
    setValue('')
    setEditing(null)
    await run(() => setSecret(app.node.id, name, { value: sent }), t('apps.secrets.saved', { name: shownName(name) }))
  }

  return (
    <Card aria-labelledby="secrets-title">
      <Stack gap={3}>
        <h2 id="secrets-title">{t('apps.secrets')}</h2>
        <Loaded state={secrets}>
          {({ items }) => (
            <List>
              {items.length === 0 && <ListEmpty>{app.live_deployment ? t('apps.secrets.none') : t('apps.secrets.noLive')}</ListEmpty>}
              {items.map((s: AppSecret) => {
                const entered = s.kind === 'entered'
                const secretLabel = shownName(s.name)
                return (
                  <ListRow key={s.name} block>
                    <Row gap={2}>
                      <Code>{secretLabel}</Code>
                      <Text as="span" tone="muted" size="sm">
                        {entered ? t('apps.secrets.entered') : t('apps.secrets.generated')}
                      </Text>
                      {canList && (s.set ? <Badge>{t('apps.secrets.set')}</Badge> : <Badge tone="warning">{t('apps.secrets.unset')}</Badge>)}
                    </Row>
                    {canList && entered && !s.set && <Note tone="warning">{t('apps.secrets.missing', { name: secretLabel })}</Note>}
                    {canChange && entered && (
                      <Checkbox
                        checked={s.preview}
                        disabled={busy}
                        onChange={(e) => {
                          const on = e.target.checked
                          void run(() => setSecret(app.node.id, s.name, { preview: on }), t('apps.secrets.saved.preview', { name: secretLabel }))
                        }}
                        label={t('apps.secrets.preview')}
                        aria-describedby={`secret-preview-${s.name}`}
                      />
                    )}
                    {canChange && entered && (
                      <Text id={`secret-preview-${s.name}`} tone="muted" size="sm">
                        {t('apps.secrets.previewHelp')}
                      </Text>
                    )}
                    {canChange && editing === s.name && (
                      <Stack as="form" gap={2} onSubmit={(e: FormEvent) => void save(e, s.name)}>
                        <Field label={t('apps.secrets.value', { name: secretLabel })}>
                          <TextInput
                            type="password"
                            autoComplete="off"
                            spellCheck={false}
                            required
                            maxLength={8192}
                            value={value}
                            onChange={(e) => setValue(e.target.value)}
                          />
                        </Field>
                        <Actions align="start">
                          <Button type="submit" variant="primary" busy={busy} disabled={busy || !value}>
                            {t('apps.secrets.save')}
                          </Button>
                          <Button
                            type="button"
                            onClick={() => {
                              setValue('')
                              setEditing(null)
                            }}
                          >
                            {t('common.cancel')}
                          </Button>
                        </Actions>
                      </Stack>
                    )}
                    {canChange && editing !== s.name && (
                      <Actions align="start">
                        {entered ? (
                          <Button
                            size="sm"
                            disabled={busy}
                            onClick={() => {
                              setValue('')
                              setEditing(s.name)
                            }}
                          >
                            {s.set ? t('apps.secrets.replace') : t('apps.secrets.enter')}
                          </Button>
                        ) : (
                          <Button size="sm" disabled={busy || !s.set} onClick={() => setAsking({ kind: 'rotate', name: s.name })}>
                            {t('apps.secrets.rotate')}
                          </Button>
                        )}
                        {entered && s.set && (
                          <Button
                            size="sm"
                            disabled={busy}
                            aria-label={t('apps.secrets.delete.named', { name: secretLabel })}
                            onClick={() => setAsking({ kind: 'delete', name: s.name })}
                          >
                            {t('apps.secrets.delete')}
                          </Button>
                        )}
                      </Actions>
                    )}
                  </ListRow>
                )
              })}
            </List>
          )}
        </Loaded>
        <AppErrorNote error={error} space={tenant.name} />
        <Text tone="muted" size="sm">
          {t('apps.secrets.namesOnly')}
        </Text>
        {!canChange && <Text tone="muted" size="sm">{t('apps.secrets.readOnly', { app: shownName(app.node.name) })}</Text>}
      </Stack>
      {asking && (
        <ConfirmDialog
          title={asking.kind === 'delete' ? t('apps.secrets.delete.title', { name: shownName(asking.name) }) : t('apps.secrets.rotate.title', { name: shownName(asking.name) })}
          message={asking.kind === 'delete' ? t('apps.secrets.delete.text') : t('apps.secrets.rotate.text')}
          confirmLabel={asking.kind === 'delete' ? t('apps.secrets.delete') : t('apps.secrets.rotate')}
          danger={asking.kind === 'delete'}
          onClose={() => setAsking(null)}
          onConfirm={async () => {
            const a = asking
            setAsking(null)
            if (a.kind === 'delete') await run(() => deleteSecret(app.node.id, a.name), t('apps.secrets.deleted', { name: shownName(a.name) }))
            else await run(() => rotateSecret(app.node.id, a.name), t('apps.secrets.rotated', { name: shownName(a.name) }))
          }}
        />
      )}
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
        {app.my_permissions?.configure && <MovedFromSection app={app} />}
        <h3>{t('apps.domains')}</h3>
        <Text tone="muted" size="sm">
          {domainsApproved ? t('apps.domains.later') : t('apps.domains.notApproved', { space: shownName(tenant.name) })}
        </Text>
      </Stack>
    </Card>
  )
}

/**
 * Old addresses of the space that show a small "moved" page linking to this app (card ADDR-1; the
 * space's choice). Only for people who manage the app and are members of the space: the list of
 * old addresses answers 403 to others, and then this part stays hidden.
 */
function MovedFromSection({ app }: { app: App }) {
  const { tenant } = useTenant()
  const { toast } = useToast()
  const former = useApi(() => listRetiredAddresses().catch((e: unknown) => (forbidden(e) ? null : Promise.reject(e))), [app.node.id])
  const [pick, setPick] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  // The list read again after a change, before the controls open again, so the page shows what
  // the server has (a change is one address at a time, never a whole list).
  const [fresh, setFresh] = useState<RetiredAddress[] | null>(null)
  if (former.data === null) return null
  const items = fresh ?? former.data ?? []
  const mine = items.filter((a) => a.moved_to?.app_id === app.node.id)
  const free = items.filter((a) => !a.moved_to)
  const locked = busy || former.loading || (fresh === null && former.error !== undefined)

  async function change(delta: { add?: string[]; remove?: string[] }, done: string) {
    setBusy(true)
    setError(undefined)
    let failed: unknown
    try {
      await setMovedFrom(app.node.id, delta)
      toast(done)
      setPick('')
    } catch (e) {
      // A failed answer does not prove that nothing changed (a lost answer, a 5xx after the
      // commit): the list is read again below either way (Kimi re-check 3 of ADDR-1).
      failed = e
    }
    try {
      setFresh(await listRetiredAddresses())
    } catch (e) {
      // The controls stay locked until the page's own read of the list succeeds again.
      setFresh(null)
      former.reload()
      failed = failed ?? e
    }
    if (failed) setError(failed)
    setBusy(false)
  }

  return (
    <Stack gap={2}>
      <h3>{t('apps.moved')}</h3>
      <Text tone="muted" size="sm">
        {t('apps.moved.help', { app: shownName(app.node.name) })}
      </Text>
      <Loaded state={former}>
        {() => (
          <Stack gap={2}>
            {mine.length > 0 && (
              <List aria-label={t('apps.moved.list', { app: shownName(app.node.name) })}>
                {mine.map((a) => (
                  <ListRow key={a.slug}>
                    <Row gap={2}>
                      <Code>{shownName(a.url)}</Code>
                      <Button
                        size="sm"
                        disabled={locked}
                        aria-label={t('apps.moved.remove.named', { address: shownName(a.url) })}
                        onClick={() => void change({ remove: [a.slug] }, t('apps.moved.removed', { address: shownName(a.url) }))}
                      >
                        {t('apps.moved.remove')}
                      </Button>
                    </Row>
                  </ListRow>
                ))}
              </List>
            )}
            {free.length > 0 ? (
              <Row gap={2}>
                <Field label={t('apps.moved.pick')}>
                  <Select value={pick} disabled={locked} onChange={(e) => setPick(e.target.value)}>
                    <option value="">{t('apps.moved.pick.none')}</option>
                    {free.map((a) => (
                      <option key={a.slug} value={a.slug}>
                        {a.used_by_name ? t('apps.moved.option', { address: shownName(a.url), app: shownName(a.used_by_name) }) : shownName(a.url)}
                      </option>
                    ))}
                  </Select>
                </Field>
                <Button
                  disabled={locked || !pick}
                  busy={busy}
                  onClick={() => {
                    const address = free.find((a) => a.slug === pick)?.url ?? pick
                    void change({ add: [pick] }, t('apps.moved.added', { address: shownName(address) }))
                  }}
                >
                  {t('apps.moved.add')}
                </Button>
              </Row>
            ) : (
              mine.length === 0 && <Text tone="muted" size="sm">{t('apps.moved.none')}</Text>
            )}
          </Stack>
        )}
      </Loaded>
      <AppErrorNote error={error} space={tenant.name} />
    </Stack>
  )
}

/** A refusal that means "not for you" (a guest, an agent): the part stays hidden. */
function forbidden(e: unknown): boolean {
  return e instanceof RuumApiError && e.status === 403
}
