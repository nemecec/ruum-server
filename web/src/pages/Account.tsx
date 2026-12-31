import { useEffect, useRef, useState, type FormEvent } from 'react'
import { useSearchParams } from 'react-router'
import { client, RuumApiError, unwrap, type Schemas } from '../api/client'
import { useApi, type ApiState } from '../api/useApi'
import { loginLanguage, loginUrl, type Idp } from '../app/auth'
import { browser } from '../app/browser'
import { useSession } from '../app/useSession'
import { StartTeamDialog } from '../app/Shell'
import { useTenant } from '../app/tenant'
import { formatDate, formatDay, formatExactDate } from '../components/format'
import {
  Actions,
  Badge,
  Button,
  ButtonAnchor,
  Card,
  Code,
  ConfirmButton,
  Dialog,
  ErrorNote,
  Fact,
  Facts,
  Field,
  List,
  ListEmpty,
  ListRow,
  ListRowMain,
  Loaded,
  Note,
  Notice,
  PageBody,
  Row,
  Select,
  SecretBox,
  shownName,
  Stack,
  Text,
  TextInput,
  Toolbar,
} from '../ui'
import { browserLanguages, catalogueFor } from '../i18n/config'
import { LANGUAGES, PSEUDO_LOCALE, t, useLocale, type MessageKey } from '../i18n'

const providerNames: Record<string, MessageKey> = { google: 'account.provider.google', microsoft: 'account.provider.microsoft', passkey: 'account.provider.passkey' }

const addProviders: { idp: Idp; label: MessageKey }[] = [
  { idp: 'passkey', label: 'account.identities.add.passkey' },
  { idp: 'google', label: 'account.identities.add.google' },
  { idp: 'microsoft', label: 'account.identities.add.microsoft' },
]

/** The provider when the server names one, else the address: the issuer is one URL for all of them. */
function identityLabel(i: Schemas['Identity']): string {
  const known = providerNames[i.provider ?? '']
  return known ? t(known) : shownName(i.provider ?? i.email ?? i.issuer)
}

/** Two addresses are one when only the case of A to Z differs (`same_email` of the server). */
function sameAddress(a: string, b: string): boolean {
  const lower = (s: string) => s.replace(/[A-Z]/g, (c) => c.toLowerCase()) // i18n-ignore
  return lower(a) === lower(b)
}

/** Whether another method in the list has the same label: two methods can have one address. */
function sharesLabel(identity: Schemas['Identity'], items: Schemas['Identity'][]): boolean {
  const label = identityLabel(identity)
  return items.some((i) => i.id !== identity.id && sameAddress(identityLabel(i), label))
}

/** The account's address, when `identity` is the only way to sign in that still proves it. */
function addressLostWith(identity: Schemas['Identity'], items: Schemas['Identity'][], account: string): string | null {
  const proves = (i: Schemas['Identity']) => Boolean(i.email && i.email_verified && sameAddress(i.email, account))
  return proves(identity) && !items.some((i) => i.id !== identity.id && proves(i)) ? account : null
}

/** The account page: profile, sign-in methods, sessions, app passwords and new team tenants. */
export function AccountPage() {
  const { me } = useSession()
  const [searchParams, setSearchParams] = useSearchParams()
  const identities = useApi(() => unwrap(client.GET('/v1/me/identities')), [])
  const sessions = useApi(() => unwrap(client.GET('/v1/me/sessions')), [])
  const [notice, setNotice] = useState<string | null>(null)

  useEffect(() => {
    const linked = searchParams.get('linked')
    if (linked !== 'added' && linked !== 'already_linked') return
    setNotice(t(linked === 'added' ? 'account.identity.added' : 'account.identity.alreadyLinked'))
    const next = new URLSearchParams(searchParams)
    next.delete('linked')
    setSearchParams(next, { replace: true })
  }, [searchParams, setSearchParams])

  return (
    <PageBody>
      <h1>{t('account.title')}</h1>
      <Notice text={notice} />
      <Card aria-labelledby="profile-title">
        <h2 id="profile-title">{t('account.profile')}</h2>
        <Facts>
          <Fact label={t('account.name')}>{shownName(me.user.display_name)}</Fact>
          <Fact label={t('account.email')}>
            {shownName(me.user.email)}{' '}
            {me.user.email_verified ? (
              <Badge tone="success">{t('account.verified')}</Badge>
            ) : (
              <Badge tone="warning">{t('account.notVerified')}</Badge>
            )}
          </Fact>
          <Fact label={t('account.memberSince')}>{formatDay(me.user.created_at)}</Fact>
        </Facts>
      </Card>

      <LanguageCard />

      <IdentitiesCard
        identities={identities}
        account={me.user.email}
        onRemoved={() => {
          setNotice(t('account.identity.removed'))
          sessions.reload()
        }}
      />

      <Card aria-labelledby="sessions-title">
        <h2 id="sessions-title">{t('account.sessions')}</h2>
        <Loaded state={sessions}>
          {({ items }) => (
            <List>
              {items.map((s) => (
                <ListRow key={s.id}>
                  <ListRowMain>
                    {s.user_agent ? shownName(s.user_agent) : t('account.session.unknown')} {s.current && <Badge tone="primary">{t('account.session.current')}</Badge>}
                    <Text as="span" tone="muted" size="sm">
                      {' '}
                      {t('account.session.lastSeen', { when: formatDate(s.last_seen_at) })}
                    </Text>
                  </ListRowMain>
                  {!s.current && (
                    <ConfirmButton
                      label={t('account.session.signOut')}
                      ariaLabel={s.user_agent ? t('account.session.signOut.named', { name: shownName(s.user_agent) }) : t('account.session.signOut.session')}
                      title={t('account.session.end.title')}
                      message={t('account.session.end.message')}
                      confirmLabel={t('account.session.end.confirm')}
                      danger
                      onConfirm={async () => {
                        await unwrap(client.DELETE('/v1/me/sessions/{session_id}', { params: { path: { session_id: s.id } } }))
                        setNotice(t('account.session.ended'))
                        sessions.reload()
                      }}
                    />
                  )}
                </ListRow>
              ))}
            </List>
          )}
        </Loaded>
      </Card>

      <AppPasswords />
      <NewTeam />
    </PageBody>
  )
}

function FreshSignInNote() {
  const { language, preference } = useLocale()
  const href = loginUrl('/account', undefined, loginLanguage(language, preference))
  return (
    <Note
      role="alert"
      tone="warning"
      action={<ButtonAnchor href={href}>{t('account.identities.signInAgain.button')}</ButtonAnchor>}
    >
      {t('account.identities.signInAgain')}
    </Note>
  )
}

function IdentitiesCard({
  identities,
  account,
  onRemoved,
}: {
  identities: ApiState<{ items: Schemas['Identity'][] }>
  account: string
  onRemoved: () => void
}) {
  const [adding, setAdding] = useState(false)
  const [removing, setRemoving] = useState<{ identity: Schemas['Identity']; name: string; lost: string | null } | null>(null)

  return (
    <Card aria-labelledby="identities-title">
      <Toolbar>
        <h2 id="identities-title">{t('account.identities')}</h2>
        <Button onClick={() => setAdding(true)}>{t('account.identities.add')}</Button>
      </Toolbar>
      <Loaded state={identities}>
        {({ items }) => (
          <>
            <List>
              {items.map((i) => {
                const label = identityLabel(i)
                const shared = sharesLabel(i, items)
                const when = shared ? formatExactDate(i.linked_at) : formatDay(i.linked_at)
                const name = shared ? t('account.identity.nameLinked', { name: label, when }) : label
                return (
                  <ListRow key={i.id}>
                    <ListRowMain>
                      {label}
                      {i.email && shownName(i.email) !== label && (
                        <Text as="span" tone="muted">
                          {' '}
                          {t('account.identity.email', { email: shownName(i.email) })}
                        </Text>
                      )}
                      {i.email && !i.email_verified && (
                        <>
                          {' '}
                          <Badge tone="warning">{t('account.notVerified')}</Badge>
                        </>
                      )}
                      {i.current_session && (
                        <Text tone="muted" size="sm">
                          {t('account.identity.current')}
                        </Text>
                      )}
                    </ListRowMain>
                    <Row gap={3} align="center">
                      <Text as="span" tone="muted" size="sm">
                        {t('account.identity.linked', { when })}
                      </Text>
                      {items.length > 1 && (
                        <Button
                          size="sm"
                          aria-label={t('account.identity.remove.named', { name })}
                          onClick={() => setRemoving({ identity: i, name, lost: addressLostWith(i, items, account) })}
                        >
                          {t('account.identity.remove')}
                        </Button>
                      )}
                    </Row>
                  </ListRow>
                )
              })}
            </List>
            <Text tone="muted" size="sm">
              {items.length <= 1 ? t('account.identities.keepOne') : t('account.identities.note')}
            </Text>
          </>
        )}
      </Loaded>
      {adding && <AddIdentityDialog onClose={() => setAdding(false)} />}
      {removing && (
        <RemoveIdentityDialog
          identity={removing.identity}
          name={removing.name}
          lost={removing.lost}
          onClose={() => setRemoving(null)}
          onRemoved={() => {
            setRemoving(null)
            onRemoved()
            identities.reload()
          }}
        />
      )}
    </Card>
  )
}

function AddIdentityDialog({ onClose }: { onClose: () => void }) {
  const { language, preference } = useLocale()
  const [busy, setBusy] = useState<Idp | null>(null)
  const [error, setError] = useState<unknown>()

  async function start(idp: Idp) {
    setBusy(idp)
    setError(undefined)
    try {
      const lang = loginLanguage(language, preference)
      const res = await unwrap(
        client.POST('/v1/me/identities/link', {
          body: {
            idp,
            return_to: '/account',
            ...(lang ? { ui_locales: lang } : {}),
          },
        }),
      )
      browser.assign(res.authorize_url)
    } catch (err) {
      setError(err)
      setBusy(null)
    }
  }

  return (
    <Dialog title={t('account.identities.add.title')} open onClose={() => !busy && onClose()} closeDisabled={busy !== null}>
      <Stack gap={4}>
        <Text tone="muted">{t('account.identities.add.intro')}</Text>
        <Stack gap={2}>
          {addProviders.map((p, i) => (
            <Button
              key={p.idp}
              wide
              variant={i === 0 ? 'primary' : 'secondary'}
              busy={busy === p.idp}
              disabled={busy !== null}
              onClick={() => start(p.idp)}
            >
              {t(p.label)}
            </Button>
          ))}
        </Stack>
        {error instanceof RuumApiError && error.hint === 'fresh_sign_in_required' ? (
          <FreshSignInNote />
        ) : (
          <ErrorNote error={error} />
        )}
        <Actions>
          <Button disabled={busy !== null} onClick={onClose}>
            {t('common.cancel')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}

function RemoveIdentityDialog({
  identity,
  name,
  lost,
  onClose,
  onRemoved,
}: {
  identity: Schemas['Identity']
  /** The name of the method, different from the name of every other one in the list. */
  name: string
  /** The address that the account stops holding, if any. */
  lost: string | null
  onClose: () => void
  onRemoved: () => void
}) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()

  async function remove() {
    setBusy(true)
    setError(undefined)
    try {
      await unwrap(client.DELETE('/v1/me/identities/{identity_id}', { params: { path: { identity_id: identity.id } } }))
      onRemoved()
    } catch (err) {
      setError(err)
      setBusy(false)
    }
  }

  return (
    <Dialog title={t('account.identity.remove.title')} open onClose={() => !busy && onClose()} closeDisabled={busy}>
      <Stack gap={4}>
        <Text>{t('account.identity.remove.message', { name })}</Text>
        {identity.current_session && <Text>{t('account.identity.current')}</Text>}
        <Text>{t('account.identity.remove.sessions')}</Text>
        <Text>{t('account.identity.remove.access')}</Text>
        <Text>{t('account.identity.remove.later')}</Text>
        {lost && <Text>{t('account.identity.remove.address', { email: shownName(lost) })}</Text>}
        {error instanceof RuumApiError && error.hint === 'fresh_sign_in_required' ? (
          <FreshSignInNote />
        ) : error instanceof RuumApiError && error.hint === 'last_identity' ? (
          <ErrorNote error={error} text={t('account.identity.remove.last')} />
        ) : error instanceof RuumApiError && error.hint === 'other_sign_in_required' ? (
          <ErrorNote error={error} text={t('account.identity.remove.otherFirst')} />
        ) : (
          <ErrorNote error={error} />
        )}
        <Actions>
          <Button disabled={busy} onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button variant="danger" busy={busy} disabled={busy} onClick={remove}>
            {t('account.identity.remove.confirm')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}

function AppPasswords() {
  const { tenant } = useTenant()
  const passwords = useApi(() => unwrap(client.GET('/v1/me/app-passwords')), [])
  const [creating, setCreating] = useState(false)
  const [name, setName] = useState('')
  const [secret, setSecret] = useState<string | null>(null)
  const [davUrl, setDavUrl] = useState<string | null>(null)
  const [error, setError] = useState<unknown>()

  async function create(e: FormEvent) {
    e.preventDefault()
    setError(undefined)
    try {
      const res = await unwrap(client.POST('/v1/me/app-passwords', { body: { name: name.trim() } }))
      setSecret(res.secret)
      setDavUrl(res.dav_url ?? null)
      setName('')
      passwords.reload()
    } catch (err) {
      setError(err)
    }
  }

  return (
    <Card aria-labelledby="apppw-title">
      <Toolbar>
        <h2 id="apppw-title">{t('account.appPasswords')}</h2>
        <Button onClick={() => (setSecret(null), setCreating(true))}>{t('account.appPasswords.new')}</Button>
      </Toolbar>
      <Text tone="muted" size="sm">
        {t('account.appPasswords.intro', { space: shownName(tenant.name) })}
      </Text>
      <Loaded state={passwords}>
        {({ items }) => (
          <List>
            {items.length === 0 && <ListEmpty>{t('account.appPasswords.empty')}</ListEmpty>}
            {items.map((p) => (
              <ListRow key={p.id}>
                <ListRowMain>
                  {shownName(p.name)} <Code>{shownName(p.prefix)}...</Code>
                  <Text as="span" tone="muted" size="sm">
                    {' '}
                    {p.last_used_at ? t('account.appPassword.lastUsed', { when: formatDate(p.last_used_at) }) : t('account.appPassword.neverUsed')}
                  </Text>
                </ListRowMain>
                <ConfirmButton
                  label={t('account.appPassword.off')}
                  ariaLabel={t('account.appPassword.off.named', { name: shownName(p.name) })}
                  title={t('account.appPassword.off.title')}
                  message={t('account.appPassword.off.message')}
                  confirmLabel={t('account.appPassword.off.confirm')}
                  danger
                  onConfirm={async () => {
                    await unwrap(client.DELETE('/v1/me/app-passwords/{app_password_id}', { params: { path: { app_password_id: p.id } } }))
                    passwords.reload()
                  }}
                />
              </ListRow>
            ))}
          </List>
        )}
      </Loaded>
      {creating && (
        <Dialog title={t('account.appPasswords.new')} open onClose={() => setCreating(false)}>
          {secret ? (
            <Stack gap={4}>
              <SecretBox label={t('account.appPassword.secret')} secret={secret} />
              {davUrl && <SecretBox label={t('account.appPassword.server')} secret={davUrl} />}
              <Text tone="muted" size="sm">
                {t('account.appPassword.connect')}
              </Text>
              <Actions>
                <Button variant="primary" onClick={() => setCreating(false)}>
                  {t('common.done')}
                </Button>
              </Actions>
            </Stack>
          ) : (
            <Stack as="form" gap={4} onSubmit={create}>
              <Field label={t('account.name')}>
                <TextInput
                  required
                  autoFocus
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder={t('account.appPassword.placeholder')}
                />
              </Field>
              <ErrorNote error={error} />
              <Actions>
                <Button onClick={() => setCreating(false)}>{t('common.cancel')}</Button>
                <Button type="submit" variant="primary" disabled={!name.trim()}>
                  {t('common.create')}
                </Button>
              </Actions>
            </Stack>
          )}
        </Dialog>
      )}
    </Card>
  )
}

/** The value of "Same as the browser" in the language picker. */
const BROWSER = ''

// The page mounts again in the new language after a change (maybe more than once while the
// catalogue and the session load). This tells the new page, for a few seconds, to put the focus
// back on the language picker and to say that the language changed (WCAG 2.4.3, 4.1.3). It keeps
// the tag, not a name: the new page names the language in the new language, and "Same as the
// browser" is said as the language it gives ("Ruum now speaks English.").
let justChanged: { tag: string; until: number } | null = null

/**
 * The language of the UI (design 12.4): stored with the account (`updateMyPreferences`), so it
 * holds on every device; "Same as the browser" clears it. The choice applies with "Save", not on
 * input: an arrow key on a closed select fires `change` on some systems (WCAG 3.2.2).
 */
function LanguageCard() {
  const { preference, setPreference } = useLocale()
  const [choice, setChoice] = useState(preference ?? BROWSER)
  const [error, setError] = useState<unknown>()
  const [busy, setBusy] = useState(false)
  const [announce, setAnnounce] = useState<string | null>(null)
  const select = useRef<HTMLSelectElement>(null)
  const choices = import.meta.env.PROD ? LANGUAGES : [...LANGUAGES, { tag: PSEUDO_LOCALE, name: t('account.language.pseudo') }]
  const browserName = LANGUAGES.find((l) => l.tag === catalogueFor(browserLanguages()[0] ?? ''))?.name ?? LANGUAGES[0].name

  useEffect(() => {
    if (justChanged === null || justChanged.until < Date.now()) return
    const tag = justChanged.tag === BROWSER ? catalogueFor(browserLanguages()[0] ?? '') : justChanged.tag
    const name =
      tag === PSEUDO_LOCALE ? t('account.language.pseudo') : (LANGUAGES.find((l) => l.tag === tag)?.name ?? LANGUAGES[0].name)
    // After the paint, so nothing that mounts with the page takes the focus after it.
    const id = requestAnimationFrame(() => {
      select.current?.focus()
      setAnnounce(t('account.language.changed', { language: name }))
    })
    return () => cancelAnimationFrame(id)
  }, [])

  async function save(e: FormEvent) {
    e.preventDefault()
    setBusy(true)
    setError(undefined)
    try {
      const saved = await unwrap(client.PATCH('/v1/me/preferences', { body: { locale: choice === BROWSER ? null : choice } }))
      justChanged = { tag: saved.locale ?? BROWSER, until: Date.now() + 5000 }
      // The page renders again in the new language.
      setPreference(saved.locale)
      setBusy(false)
    } catch (err) {
      setError(err)
      setBusy(false)
    }
  }

  return (
    <Card aria-labelledby="language-title">
      <h2 id="language-title">{t('account.language')}</h2>
      <Stack as="form" gap={3} onSubmit={save}>
        <Row align="end">
          <Field label={t('account.language.label')} hint={t('account.language.hint')} hintId="language-hint">
            <Select ref={select} id="language-select" width="auto" value={choice} aria-describedby="language-hint" onChange={(e) => setChoice(e.target.value)}>
              <option value={BROWSER}>{t('account.language.browser', { language: browserName })}</option>
              {choices.map((l) => (
                <option key={l.tag} value={l.tag} lang={l.tag === PSEUDO_LOCALE ? undefined : l.tag}>
                  {l.name}
                </option>
              ))}
            </Select>
          </Field>
          <Button type="submit" busy={busy} disabled={choice === (preference ?? BROWSER)}>
            {t('common.save')}
          </Button>
        </Row>
        <Notice text={announce} />
        <ErrorNote error={error} />
      </Stack>
    </Card>
  )
}

function NewTeam() {
  const [open, setOpen] = useState(false)
  return (
    <Card aria-labelledby="team-title">
      <h2 id="team-title">{t('account.teams')}</h2>
      <Text tone="muted">{t('account.teams.intro')}</Text>
      <Actions align="start">
        <Button onClick={() => setOpen(true)}>{t('shell.startTeam.title')}</Button>
      </Actions>
      {open && <StartTeamDialog onClose={() => setOpen(false)} />}
    </Card>
  )
}
