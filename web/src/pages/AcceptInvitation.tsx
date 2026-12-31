import { useEffect, useState, type ReactNode } from 'react'
import { Link, useLocation, useNavigate } from 'react-router'
import { client, RuumApiError, unwrap } from '../api/client'
import { forgetInvitationToken, keepInvitationToken, keptInvitationToken } from '../app/auth'
import { tenantPath } from '../app/tenant'
import { useSession } from '../app/useSession'
import { formatDay } from '../components/format'
import { Actions, Button, ButtonLink, ErrorNote, Loading, Note, Page, shownName, Stack, Text, useToast } from '../ui'
import { t, tr } from '../i18n'
import { addressToken, maskEmail, useInvitationPreview, type InvitationPreview } from './invitationPreview'

/**
 * `/invitations/accept#token=...` (card UX-02, decisions 0003-3 and 0003-6): the link of an
 * invitation email. The person signs in first (RequireSession keeps the page as `return_to`, the
 * token waits in session storage), sees what they join (`previewInvitation`: the space, who
 * invited them, the role and the end date), and joins with one click. Nothing happens without the
 * click. Old mails carry `?token=`.
 *
 * The page takes the token once: it then leaves the address and the storage, and lives only in this
 * page. A token in the address wins over the one kept over sign-in, and another link opened in the
 * same tab starts the page afresh.
 */
export function AcceptInvitationPage() {
  const location = useLocation()
  const navigate = useNavigate()
  const inAddress = addressToken(location)
  const [token, setToken] = useState(() => inAddress || addressToken(window.location) || keptInvitationToken())
  if (inAddress && inAddress !== token) setToken(inAddress)

  const { pathname, search } = location
  useEffect(() => {
    forgetInvitationToken()
    if (fragmentLeft()) window.history.replaceState(window.history.state, '', window.location.pathname + window.location.search)
    if (!inAddress) return
    const rest = new URLSearchParams(search)
    rest.delete('token')
    navigate({ pathname, search: rest.toString(), hash: '' }, { replace: true })
  }, [inAddress, pathname, search, navigate])

  if (!token) return <Ended title={t('invitation.noToken.title')} body={t('invitation.noToken.body')} />
  return <Invitation key={token} token={token} />
}

/** True while the browser's own address still has the token in its fragment. */
function fragmentLeft(): boolean {
  return addressToken({ search: '', hash: window.location.hash }) !== ''
}

function Invitation({ token }: { token: string }) {
  const preview = useInvitationPreview(token)
  const { me, reloadTenants } = useSession()
  const navigate = useNavigate()
  const { toast } = useToast()
  const [error, setError] = useState<unknown>()
  const [gone, setGone] = useState(false)
  const [busy, setBusy] = useState(false)

  async function join() {
    setBusy(true)
    setError(undefined)
    try {
      const member = await unwrap(client.POST('/v1/invitations/accept', { body: { token } }))
      const tenants = await reloadTenants()
      const joined = tenants.find((m) => m.tenant.id === member.tenant_id)?.tenant
      navigate(tenantPath(member.tenant_id, 'files'), { replace: true })
      toast(joined ? t('invitation.joined', { space: shownName(joined.name), personal: yesNo(joined.kind === 'personal') }) : t('invitation.joined.unnamed'))
    } catch (e) {
      // The session ended on this page: the token waits again while the person signs in.
      if (e instanceof RuumApiError && e.status === 401) keepInvitationToken(token)
      if (e instanceof RuumApiError && e.status === 404) setGone(true)
      else setError(e)
      setBusy(false)
    }
  }

  if (preview.kind === 'loading') {
    return (
      <Page narrow id="main">
        <Loading />
      </Page>
    )
  }
  if (gone || preview.kind === 'unknown') return <Ended title={t('invitation.ended.title')} body={t('invitation.ended.body')} />
  const p = preview.kind === 'found' ? preview.preview : null
  if (p?.state === 'expired') {
    return (
      <Ended
        title={p.tenant_name ? t('invitation.expired.title', { space: shownName(p.tenant_name), personal: personalOf(p) }) : t('invitation.ended.title')}
        body={
          p.inviter_display_name
            ? t('invitation.expired.body', { date: p.expires_at ? formatDay(p.expires_at) : '-', inviter: shownName(p.inviter_display_name) })
            : t('invitation.ended.body')
        }
      />
    )
  }
  if (p?.state === 'revoked') return <Ended title={t('invitation.ended.title')} body={t('invitation.revoked.body')} />
  if (p?.state === 'accepted') return <Ended title={t('invitation.ended.title')} body={t('invitation.accepted.body')} />

  // Pending, or the preview did not answer: the page still lets the person join.
  // Data, not text: emails compare without case.
  const otherAddress = p?.email_masked && p.email_masked.toLowerCase() !== maskEmail(me.user.email).toLowerCase() // i18n-ignore
  return (
    <Page narrow id="main">
      <h1>{p ? title(p) : t('invitation.title')}</h1>
      {p ? (
        <Stack gap={2}>
          <p>{roleText(p)}</p>
          {p.expires_at && <Text tone="muted">{t('invitation.preview.ends', { date: formatDay(p.expires_at) })}</Text>}
        </Stack>
      ) : null}
      <p>
        {p
          ? tr('invitation.preview.as', { name: shownName(me.user.display_name), email: shownName(me.user.email), b: (c) => <strong>{c}</strong> })
          : tr('invitation.body', { name: shownName(me.user.display_name), email: shownName(me.user.email), b: (c) => <strong>{c}</strong> })}
      </p>
      {otherAddress && (
        <Note tone="warning" role="note">
          {t('invitation.preview.otherAddress', { email: shownName(p.email_masked ?? '') })}
        </Note>
      )}
      <ErrorNote error={error} context={{ limit: 'members' }} />
      <Actions align="start">
        <Button variant="primary" disabled={busy} busy={busy} onClick={join}>
          {p?.tenant_name ? t('invitation.join.named', { space: shownName(p.tenant_name), personal: personalOf(p) }) : t('invitation.join')}
        </Button>
        <ButtonLink to="/">{t('common.notNow')}</ButtonLink>
      </Actions>
    </Page>
  )
}

function yesNo(b: boolean): 'yes' | 'other' {
  return b ? 'yes' : 'other'
}

/**
 * A personal space is named with its owner's plain name (card ADMIN-2, backlog P-152), so the
 * messages name its kind: "invited you to the personal space Mari Tamm", not "to Mari Tamm".
 */
function personalOf(p: InvitationPreview): 'yes' | 'other' {
  return yesNo(p.tenant_kind === 'personal')
}

/** "Charles Babbage invited you to Lovelace Lab", or without the inviter's name. */
function title(p: InvitationPreview): string {
  const space = p.tenant_name ?? ''
  if (!p.inviter_display_name) return t('invitation.preview.title.noInviter', { space: shownName(space), personal: personalOf(p) })
  // "Mari Tamm invited you to their personal space" when the space has the inviter's name.
  const personal = p.tenant_kind === 'personal' && space === p.inviter_display_name ? 'own' : personalOf(p)
  return t('invitation.preview.title', { inviter: shownName(p.inviter_display_name), space: shownName(space), personal })
}

/** What the role of the invitation lets the person do in the space. */
function roleText(p: InvitationPreview): string {
  const space = shownName(p.tenant_name ?? '')
  switch (p.role) {
    case 'guest':
      return t('invitation.preview.guest', { space, personal: personalOf(p) })
    case 'admin':
    case 'owner':
      return t('invitation.preview.admin', { space })
    default:
      return t('invitation.preview.member', { role: p.content_role ?? 'manage', space })
  }
}

function Ended({ title, body }: { title: string; body: ReactNode }) {
  return (
    <Page narrow id="main">
      <h1>{title}</h1>
      <p>{body}</p>
      <p>
        <Link to="/">{t('common.goToFiles')}</Link>
      </p>
    </Page>
  )
}
