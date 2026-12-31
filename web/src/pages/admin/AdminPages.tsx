import { Fragment, useEffect, useId, useState, type ComponentProps, type FormEvent, type ReactNode } from 'react'
import { Link, Outlet, useLocation } from 'react-router'
import { client, RuumApiError, unwrap, type Schemas } from '../../api/client'
import { useApi } from '../../api/useApi'
import { usePagedApi } from '../../api/usePagedApi'
import { useSession } from '../../app/useSession'
import { tenantPath, useTenant } from '../../app/tenant'
import { Actor } from '../../app/names'
import { useNames } from '../../app/useNames'
import { StartTeamDialog } from '../../app/Shell'
import {
  formatBytes,
  formatDate,
  formatDay,
  formatNumber,
  formatWhen,
  memberRoleInline,
  memberRoleLabels,
  memberRoleMeanings,
  roleInline,
  roleLabels,
} from '../../components/format'
import { assignable, contentRoles, endsSentInvitations, grantsMore, sentBy, waitingInvitations, type MemberAccess } from './memberAccess'
import { useOpenInvitations } from './useOpenInvitations'
import { auditClient, auditDetail, auditText } from './audit'
import {
  Meter,
  Actions,
  Badge,
  Button,
  Card,
  Checkbox,
  ConfirmButton,
  ConfirmDialog,
  EmptyState,
  ErrorNote,
  Facts,
  Field,
  Fieldset,
  Grow,
  Indent,
  List,
  ListRow,
  ListRowMain,
  Loaded,
  LoadMore,
  Menu,
  NarrowLine,
  NarrowMeta,
  Note,
  PageBody,
  Radio,
  Row,
  Select,
  shownName,
  Stack,
  Table,
  Tabs,
  TBody,
  Td,
  Text,
  TextArea,
  TextInput,
  Th,
  THead,
  Tr,
  useToast,
  VisuallyHidden,
  type MenuItem,
  WideOnly,
} from '../../ui'
import { t, tr, type MessageKey } from '../../i18n'

/**
 * The tenant admin layout: a sub-navigation and one admin page. Members (not guests) who are not
 * admins see only the people of the space, read-only (members may list members).
 */
export function AdminLayout() {
  const { tenant, isAdmin, role } = useTenant()
  const location = useLocation()
  const membersPage = location.pathname.endsWith('/admin/members')
  if (!isAdmin && (role !== 'member' || !membersPage)) {
    return (
      <PageBody>
        <h1>{t('shell.nav.admin')}</h1>
        <p>{t('admin.only', { space: shownName(tenant.name) })}</p>
      </PageBody>
    )
  }
  const tabs: [string, MessageKey][] = isAdmin
    ? [
        ['members', 'admin.members'],
        ['invitations', 'admin.invitations'],
        ['policy', 'admin.policy'],
        ['limits', 'admin.plan'],
        ['audit', 'admin.audit'],
      ]
    : [['members', 'admin.members']]
  return (
    <PageBody>
      <h1>{t('admin.title', { space: shownName(tenant.name) })}</h1>
      {isAdmin ? <Tabs label={t('admin.tabs')} items={tabs.map(([to, label]) => ({ to, label: t(label) }))} /> : <Outlet />}
      {isAdmin && <Outlet />}
    </PageBody>
  )
}

/** The help line of a content role (ui-followups item 1). */
export function contentRoleHelp(role: Schemas['ContentRole'], space: string): string {
  return t('contentRole.help', { role, space: shownName(space) })
}

/** The counts of a refused change to guest (`guest_agents_over_limit`): the person's agents and a guest's limit. */
function guestAgentsOver(e: unknown): { used: number; max: number } | null {
  if (!(e instanceof RuumApiError) || e.hint !== 'guest_agents_over_limit') return null
  const over: unknown = e.details?.over
  const first = Array.isArray(over) ? (over[0] as { used?: unknown; max?: unknown } | undefined) : undefined
  return typeof first?.used === 'number' && typeof first.max === 'number' ? { used: first.used, max: first.max } : null
}

export function MembersPage() {
  const { tenant, role: myRole, isAdmin } = useTenant()
  const { me } = useSession()
  const { toast } = useToast()
  const [error, setError] = useState<unknown>()
  // The person of the last failed change: a guest limit names them (card CORE-3, T-333).
  const [failed, setFailed] = useState('')
  const members = usePagedApi(
    (cursor) =>
      unwrap(
        client.GET('/v1/tenants/{tenant_id}/members', { params: { path: { tenant_id: tenant.id }, query: cursor ? { cursor } : {} } }),
      ),
    [tenant.id],
  )

  // A change to Guest takes away everything that is not shared with the person directly, so it
  // asks first and says so (the role select alone gave no hint).
  const [toGuest, setToGuest] = useState<Schemas['Member'] | null>(null)
  // A change to Member asks for the content role in the same step (default Can manage).
  const [toMember, setToMember] = useState<Schemas['Member'] | null>(null)
  const [removing, setRemoving] = useState<Schemas['Member'] | null>(null)
  const [lowering, setLowering] = useState<{ member: Schemas['Member']; target: MemberAccess } | null>(null)
  // Read in the background, only to know whether a lower role ends an invitation.
  const invitations = useOpenInvitations(isAdmin ? tenant.id : null)

  /** A dialog cancelled an invitation: it no longer counts here, also while the list is read again. */
  function invitationCancelled(id: string) {
    invitations.drop(id)
    invitations.reload()
  }

  /**
   * One click stays one click: a lower role asks first only when open invitations to the person
   * end with it. While the invitations load, or when they cannot be read, the change goes through
   * at once: a security action never waits for a list.
   */
  function lower(member: Schemas['Member'], target: MemberAccess, change: () => Promise<void>) {
    const { items } = invitations
    if (Array.isArray(items) && waitingInvitations(items, member, target).length > 0) setLowering({ member, target })
    else void change()
  }

  async function update(m: Schemas['Member'], body: { role: Schemas['MemberRole']; content_role?: Schemas['ContentRole'] }, done: string) {
    setError(undefined)
    try {
      await unwrap(
        client.PATCH('/v1/tenants/{tenant_id}/members/{user_id}', {
          params: { path: { tenant_id: tenant.id, user_id: m.user_id } },
          body,
        }),
      )
      toast(done)
    } catch (e) {
      setFailed(m.display_name)
      setError(e)
    }
    members.reload()
    invitations.reload()
  }

  const agentsOver = guestAgentsOver(error)
  const changeRole = (m: Schemas['Member'], role: Schemas['MemberRole']) =>
    update(m, { role }, t('members.changed', { name: shownName(m.display_name), role: memberRoleInline[role] }))

  const changeContent = (m: Schemas['Member'], content_role: Schemas['ContentRole']) =>
    update(m, { role: 'member', content_role }, t('members.content.changed', { name: shownName(m.display_name), role: roleInline[content_role], space: shownName(tenant.name) }))

  return (
    <Stack as="section" gap={3} aria-labelledby="members-title">
      <h2 id="members-title">{t('admin.members')}</h2>
      {!isAdmin && <Text tone="muted">{t('members.readOnly', { space: shownName(tenant.name) })}</Text>}
      {agentsOver ? (
        <Note role="alert" tone="warning">
          {t('members.toGuest.agents', { name: shownName(failed), ...agentsOver })}
        </Note>
      ) : (
        <ErrorNote error={error} context={{ limit: 'members' }} />
      )}
      {toGuest && (
        <MemberConfirmDialog
          member={toGuest}
          target={{ role: 'guest' }}
          title={t('members.toGuest.title', { name: shownName(toGuest.display_name) })}
          message={
            <p>
              {t('members.toGuest.message', {
                name: shownName(toGuest.display_name),
                space: shownName(tenant.name),
                role: memberRoleInline[toGuest.role],
              })}
            </p>
          }
          confirmLabel={t('members.toGuest.confirm')}
          onConfirm={() => changeRole(toGuest, 'guest')}
          onInvitationCancelled={invitationCancelled}
          onClosedWithList={invitations.reload}
          onClose={() => setToGuest(null)}
        />
      )}
      {toMember && (
        <MakeMemberDialog
          member={toMember}
          space={tenant.name}
          onInvitationCancelled={invitationCancelled}
          onClosedWithList={invitations.reload}
          onClose={() => setToMember(null)}
          onConfirm={(content_role) =>
            update(toMember, { role: 'member', content_role }, t('members.changed', { name: shownName(toMember.display_name), role: memberRoleInline.member }))
          }
        />
      )}
      {lowering && (
        <MemberConfirmDialog
          member={lowering.member}
          target={lowering.target}
          title={t('members.lower.title', { name: shownName(lowering.member.display_name) })}
          message={<p>{t('members.lower.message', {
            name: shownName(lowering.member.display_name),
            role: lowering.target.content_role ? roleLabels[lowering.target.content_role] : memberRoleLabels[lowering.target.role],
          })}</p>}
          confirmLabel={t('members.lower.confirm')}
          onConfirm={() => lowering.target.content_role
            ? changeContent(lowering.member, lowering.target.content_role)
            : changeRole(lowering.member, lowering.target.role)}
          onInvitationCancelled={invitationCancelled}
          onClosedWithList={invitations.reload}
          onClose={() => setLowering(null)}
        />
      )}
      {removing && (
        <MemberConfirmDialog
          member={removing}
          target={null}
          title={t('members.remove.title', { name: shownName(removing.display_name), space: shownName(tenant.name) })}
          message={<p>{t('members.remove.message')}</p>}
          confirmLabel={t('members.remove.label', { name: shownName(removing.display_name) })}
          danger
          onInvitationCancelled={invitationCancelled}
          onClosedWithList={invitations.reload}
          onClose={() => setRemoving(null)}
          onConfirm={async () => {
            await unwrap(
              client.DELETE('/v1/tenants/{tenant_id}/members/{user_id}', {
                params: { path: { tenant_id: tenant.id, user_id: removing.user_id } },
              }),
            )
            toast(t('members.removed', { name: shownName(removing.display_name), space: shownName(tenant.name) }))
            members.reload()
            invitations.reload()
          }}
        />
      )}
      <Loaded state={members} skeleton={4} label={t('admin.members')}>
        {({ items }) => {
          const owners = items.filter((m) => m.role === 'owner').length
          return (
            <Table caption={t('admin.members')}>
              <THead>
                <Tr>
                  <Th scope="col">{t('common.name')}</Th>
                  <Th hideNarrow scope="col">
                    {t('account.email')}
                  </Th>
                  <Th hideNarrow scope="col">
                    {t('members.role')}
                  </Th>
                  {isAdmin && (
                    <Th scope="col">
                      <VisuallyHidden>{t('common.actions')}</VisuallyHidden>
                    </Th>
                  )}
                </Tr>
              </THead>
              <TBody>
                {items.map((m) => {
                  const self = m.user_id === me.user.id
                  // Why a role can't change here, said next to it (journeys J6).
                  const why: string | null = !isAdmin
                    ? null
                    : self
                      ? m.role === 'owner' && owners === 1
                        ? t('members.locked.lastOwner')
                        : t('members.locked.self')
                      : m.role === 'owner' && myRole !== 'owner'
                        ? t('members.locked.owner')
                        : null
                  const locked = !isAdmin || why !== null
                  const hintId = `member-${m.user_id}-why`
                  const roleItems: MenuItem[] = assignable
                    .filter((r) => r !== 'owner' || myRole === 'owner' || m.role === 'owner')
                    .map((r) => ({
                      label: memberRoleLabels[r],
                      hint: memberRoleMeanings[r],
                      checked: m.role === r,
                      onSelect: () => {
                        if (r === m.role) return
                        if (r === 'guest') setToGuest(m)
                        else if (r === 'member') setToMember(m)
                        else lower(m, { role: r }, () => changeRole(m, r))
                      },
                    }))
                  const content = m.role === 'member' ? (m.content_role ?? 'manage') : null
                  const memberName = shownName(m.display_name)
                  const memberEmail = shownName(m.email)
                  /** The role and the reason why it cannot change: a column, and on the phone a line under the name. */
                  const access = (whyId: string) => (
                    <Stack gap={1}>
                      <Row gap={2}>
                        {locked ? (
                          <Text as="span" aria-describedby={why ? whyId : undefined}>
                            {memberRoleLabels[m.role]}
                          </Text>
                        ) : (
                          <Menu label={memberRoleLabels[m.role]} context={t('members.role.of', { name: memberName })} items={roleItems} size="sm" />
                        )}
                        {content &&
                          (isAdmin ? (
                            <Menu
                              label={roleLabels[content]}
                              context={t('members.content.of', { name: memberName })}
                              size="sm"
                              items={contentRoles.map((r) => ({
                                label: roleLabels[r],
                                hint: contentRoleHelp(r, tenant.name),
                                checked: content === r,
                                onSelect: () => {
                                  if (r !== content) lower(m, { role: m.role, content_role: r }, () => changeContent(m, r))
                                },
                              }))}
                            />
                          ) : (
                            <Text as="span" tone="muted">
                              {roleLabels[content]}
                            </Text>
                          ))}
                      </Row>
                      {why && (
                        <Text as="span" tone="muted" size="sm" id={whyId}>
                          {why}
                        </Text>
                      )}
                      {content && (content === 'view' || content === 'comment') && (
                        <Text as="span" tone="muted" size="sm">
                          {t('members.content.everyone')}
                        </Text>
                      )}
                    </Stack>
                  )
                  return (
                    <Tr key={m.user_id}>
                      <Th scope="row" aria-labelledby={`member-${m.user_id}`}>
                        <span id={`member-${m.user_id}`}>
                          {memberName}
                          {self && (
                            <Text as="span" tone="muted">
                              {' '}
                              {t('share.you')}
                            </Text>
                          )}
                        </span>
                        <NarrowMeta>{memberEmail}</NarrowMeta>
                        <NarrowLine>{access(`${hintId}-narrow`)}</NarrowLine>
                      </Th>
                      <Td hideNarrow name>
                        {memberEmail}
                      </Td>
                      <Td hideNarrow>
                        <WideOnly>{access(hintId)}</WideOnly>
                      </Td>
                      {isAdmin && (
                        <Td actions>
                          {!locked && (
                            <Menu
                              icon="more"
                              ariaLabel={t('members.more', { name: memberName })}
                              quiet
                              align="end"
                              items={[{ label: t('members.remove.item', { space: shownName(tenant.name) }), danger: true, onSelect: () => setRemoving(m) }]}
                            />
                          )}
                        </Td>
                      )}
                    </Tr>
                  )
                })}
              </TBody>
            </Table>
          )
        }}
      </Loaded>
      <LoadMore state={members} />
    </Stack>
  )
}

type Invitation = Schemas['Invitation']

async function cancelInvitation(tenantId: string, i: Invitation) {
  await unwrap(
    client.DELETE('/v1/tenants/{tenant_id}/invitations/{invitation_id}', {
      params: { path: { tenant_id: tenantId, invitation_id: i.id } },
    }),
  )
}

/** The texts of the dialog that cancels an invitation. */
function cancelInvitationTexts(i: Invitation) {
  return {
    title: t('invitations.cancel.title'),
    message: t('invitations.cancel.message', { email: shownName(i.email) }),
    confirmLabel: t('invitations.cancel'),
  }
}

function InvitationRow({ invitation: i, action }: { invitation: Invitation; action: ReactNode }) {
  return (
    <ListRow>
      <ListRowMain>
        {shownName(i.email)} <Badge>{memberRoleLabels[i.role]}</Badge>
        {i.role === 'member' && i.content_role && <Badge>{roleLabels[i.content_role]}</Badge>}
        <Text as="span" tone="muted" size="sm" block>
          {t('invitations.waiting', { date: formatDay(i.expires_at) })}
        </Text>
      </ListRowMain>
      {action}
    </ListRow>
  )
}

function MemberConfirmDialog({ member, target, onInvitationCancelled, onClosedWithList, ...props }: ComponentProps<typeof ConfirmDialog> & {
  member: Schemas['Member']
  target: MemberAccess | null
  onInvitationCancelled: (id: string) => void
  /** The dialog closed after it had read the open invitations: the list of the page can be older than what it showed. */
  onClosedWithList: () => void
}) {
  const { items, drop } = useOpenInvitations(grantsMore(member, target) ? member.tenant_id : null)
  const [cancelling, setCancelling] = useState<Invitation | null>(null)
  const listId = useId()
  // A cancelled invitation takes its button with it: keep the focus in the dialog.
  useEffect(() => {
    if (!cancelling && document.activeElement === document.body) document.getElementById(listId)?.focus()
  }, [cancelling, listId])
  return (
    <>
      <ConfirmDialog
        {...props}
        onClose={() => {
          props.onClose()
          if (Array.isArray(items)) onClosedWithList()
        }}
      >
        {grantsMore(member, target) && <InvitationImpact id={listId} member={member} target={target} items={items} onCancel={setCancelling} />}
      </ConfirmDialog>
      {/* Beside the first dialog, not inside it: the first one stays as it is while this one asks. */}
      {cancelling && (
        <ConfirmDialog
          {...cancelInvitationTexts(cancelling)}
          danger
          onConfirm={async () => {
            try {
              await cancelInvitation(member.tenant_id, cancelling)
            } catch (e) {
              // It ended elsewhere meanwhile: gone is what the admin asked for.
              if (!(e instanceof RuumApiError && e.status === 404)) throw e
            }
            drop(cancelling.id)
            onInvitationCancelled(cancelling.id)
          }}
          onClose={() => setCancelling(null)}
        />
      )}
    </>
  )
}

/** How many invitations the dialog shows at first: a long list must not push the confirm button far away. */
const FIRST_INVITATIONS = 3
const MORE_INVITATIONS = 25

/**
 * The open invitations that matter for a removal or a lower role (T-591): how many end with it, and
 * the others that give more than the new role, so that an admin can cancel them here. Those that
 * the person sent are only counted when they end anyway. It informs only: the button of the dialog
 * never waits for it.
 */
function InvitationImpact({ id, member, target, items, onCancel }: {
  id: string
  member: Schemas['Member']
  target: MemberAccess | null
  items: Invitation[] | 'unknown' | null
  onCancel: (i: Invitation) => void
}) {
  const [visible, setVisible] = useState(FIRST_INVITATIONS)
  const endsSent = endsSentInvitations(member, target)
  const known = Array.isArray(items) ? items : []
  const others = known.filter((i) => grantsMore(i, target) && !(endsSent && sentBy(i, member)))
  const waiting = waitingInvitations(known, member, target).length
  const heading = t(target ? 'members.invitations.higher' : 'members.invitations.others')
  return (
    <Stack id={id} tabIndex={-1} gap={2}>
      {/* One element from the start: a screen reader reads only a change of a live region that it knows. */}
      <Stack gap={1} role="status">
        {!items && <Text>{t('members.invitations.counting')}</Text>}
        {items === 'unknown' && <Text>{t('members.invitations.unknown', { sent: endsSent ? 'yes' : 'no' })}</Text>}
        {Array.isArray(items) && endsSent && <Text>{t('members.invitations.cancel', { n: known.filter((i) => sentBy(i, member)).length })}</Text>}
        {waiting > 0 && <Text>{t('members.invitations.waiting', { n: waiting, email: shownName(member.email) })}</Text>}
      </Stack>
      {others.length > 0 && (
        <>
          <Text weight="strong">{heading}</Text>
          <List aria-label={heading}>
            {others.slice(0, visible).map((i) => (
              <InvitationRow
                key={i.id}
                invitation={i}
                action={
                  <Button aria-label={t('invitations.cancel.label', { email: shownName(i.email) })} onClick={() => onCancel(i)}>
                    {t('invitations.cancel')}
                  </Button>
                }
              />
            ))}
          </List>
          {others.length > visible && (
            <Actions>
              <Button size="sm" onClick={() => setVisible((n) => n + MORE_INVITATIONS)}>
                {t('ui.loadMore')}
              </Button>
            </Actions>
          )}
        </>
      )}
    </Stack>
  )
}

/** "Make *name* a member?": the content role in the same step (default Can manage). */
function MakeMemberDialog(props: {
  member: Schemas['Member']
  space: string
  onInvitationCancelled: (id: string) => void
  onClosedWithList: () => void
  onClose: () => void
  onConfirm: (content: Schemas['ContentRole']) => Promise<void>
}) {
  const [content, setContent] = useState<Schemas['ContentRole']>('manage')
  return (
    <MemberConfirmDialog
      member={props.member}
      target={{ role: 'member', content_role: content }}
      title={t('members.toMember.title', { name: shownName(props.member.display_name) })}
      message={
        <Stack>
          <p>{t('members.toMember.message', { name: shownName(props.member.display_name), space: shownName(props.space) })}</p>
          <Fieldset legend={t('members.content.label')} plain>
            {contentRoles.map((r) => (
              <Stack key={r} gap={1}>
                <Radio name="content-role" checked={content === r} onChange={() => setContent(r)} label={roleLabels[r]} />
                <Indent>
                  <Text tone="muted" size="sm">
                    {contentRoleHelp(r, props.space)}
                  </Text>
                </Indent>
              </Stack>
            ))}
          </Fieldset>
        </Stack>
      }
      confirmLabel={t('members.toMember.confirm')}
      onInvitationCancelled={props.onInvitationCancelled}
      onClosedWithList={props.onClosedWithList}
      onConfirm={() => props.onConfirm(content)}
      onClose={props.onClose}
    />
  )
}

/** The member roles a space can still take, from its plan: a personal space has room only for its owner. */
function useRoomForMembers(tenantId: string) {
  return useApi(async () => {
    const res = await unwrap(client.GET('/v1/tenants/{tenant_id}/limits', { params: { path: { tenant_id: tenantId } } }))
    return res.limits.members === null || res.usage.members < res.limits.members
  }, [tenantId])
}

export function InvitationsPage() {
  const { tenant } = useTenant()
  const { toast } = useToast()
  const room = useRoomForMembers(tenant.id)
  // A personal space is for one person: it takes guests, not members (the plan's member limit).
  const membersAllowed = tenant.kind !== 'personal' && room.data !== false
  const [emails, setEmails] = useState('')
  const [role, setRole] = useState<Schemas['CreateInvitationRequest']['role']>(tenant.kind === 'personal' ? 'guest' : 'member')
  const [content, setContent] = useState<Schemas['ContentRole']>('manage')
  const [message, setMessage] = useState('')
  const [error, setError] = useState<unknown>()
  // The address the server refused as not an email address: the note names it (a field error
  // the generic copy cannot point at).
  const [badEmail, setBadEmail] = useState<string | null>(null)
  const [startTeam, setStartTeam] = useState(false)
  const invitations = usePagedApi(
    (cursor) =>
      unwrap(
        client.GET('/v1/tenants/{tenant_id}/invitations', { params: { path: { tenant_id: tenant.id }, query: cursor ? { cursor } : {} } }),
      ),
    [tenant.id],
  )
  const effectiveRole = membersAllowed ? role : 'guest'

  async function invite(e: FormEvent) {
    e.preventDefault()
    setError(undefined)
    setBadEmail(null)
    const list = emails
      .split(/[\s,;]+/)
      .map((x) => x.trim())
      .filter(Boolean)
    const sent: string[] = []
    let current = ''
    try {
      for (const email of list) {
        current = email
        await unwrap(
          client.POST('/v1/tenants/{tenant_id}/invitations', {
            params: { path: { tenant_id: tenant.id } },
            body: {
              email,
              role: effectiveRole,
              // Only a member has a content role; for a guest or an admin it is left out.
              ...(effectiveRole === 'member' ? { content_role: content } : {}),
              ...(message.trim() ? { message: message.trim() } : {}),
            },
          }),
        )
        sent.push(email)
      }
    } catch (err) {
      if (err instanceof RuumApiError && err.code === 'validation_failed') setBadEmail(current)
      else setError(err)
    }
    if (sent.length) {
      toast(sent.length === 1 ? t('invitations.sent.one', { email: shownName(sent[0]) }) : t('invitations.sent', { n: sent.length }))
      setEmails(list.filter((x) => !sent.includes(x)).join(', '))
      if (sent.length === list.length) setMessage('')
      invitations.reload()
    }
  }

  return (
    <Stack as="section" gap={3} aria-labelledby="inv-title">
      <h2 id="inv-title">{t('admin.invitations')}</h2>
      <Card as="form" onSubmit={invite} aria-label={t('invitations.form')}>
        <Row align="start">
          <Field label={t('invitations.emails')} grow hint={t('invitations.emails.help')} hintId="inv-emails-help">
            <TextInput
              required
              value={emails}
              onChange={(e) => setEmails(e.target.value)}
              placeholder={t('share.email.placeholder')}
              aria-describedby="inv-emails-help"
            />
          </Field>
          <Field label={t('members.role')}>
            <Select width="auto" value={effectiveRole} onChange={(e) => setRole(e.target.value as typeof role)} aria-describedby="inv-role-help">
              <option value="guest">{memberRoleLabels.guest}</option>
              {membersAllowed && <option value="member">{memberRoleLabels.member}</option>}
              {membersAllowed && <option value="admin">{memberRoleLabels.admin}</option>}
            </Select>
          </Field>
          {effectiveRole === 'member' && (
            <Field label={t('members.content.label')}>
              <Select width="auto" value={content} onChange={(e) => setContent(e.target.value as Schemas['ContentRole'])} aria-describedby="inv-content-help">
                {contentRoles.map((r) => (
                  <option key={r} value={r}>
                    {roleLabels[r]}
                  </option>
                ))}
              </Select>
            </Field>
          )}
        </Row>
        <Text tone="muted" size="sm" id="inv-role-help">
          {t('share.roleMeaning', { role: memberRoleLabels[effectiveRole], meaning: memberRoleMeanings[effectiveRole] })}
        </Text>
        {effectiveRole === 'member' && (
          <Text tone="muted" size="sm" id="inv-content-help">
            {t('share.roleMeaning', { role: roleLabels[content], meaning: contentRoleHelp(content, tenant.name) })}
          </Text>
        )}
        {!membersAllowed && (
          <Note>
            <p>
              {tenant.kind === 'personal'
                ? t('invitations.personal', { space: shownName(tenant.name) })
                : t('invitations.full', { space: shownName(tenant.name) })}
            </p>
            {tenant.kind === 'personal' && <Button onClick={() => setStartTeam(true)}>{t('shell.startTeam.title')}</Button>}
          </Note>
        )}
        <Field label={t('invitations.message')}>
          <TextArea rows={2} value={message} onChange={(e) => setMessage(e.target.value)} />
        </Field>
        {!tenant.policy.allow_guests && effectiveRole === 'guest' && (
          <Text tone="danger">{t('invitations.guestsOff')}</Text>
        )}
        <ErrorNote error={error} context={{ space: tenant.name, limit: 'members' }} />
        {badEmail && (
          <Note tone="danger" role="alert">
            {t('invitations.badEmail', { email: shownName(badEmail) })}
          </Note>
        )}
        <Actions>
          <Button variant="primary" type="submit">
            {t('invitations.send')}
          </Button>
        </Actions>
      </Card>
      <Loaded state={invitations}>
        {({ items }) => (
          <List>
            {items.length === 0 && (
              <Text as="li" tone="muted">
                {t('invitations.none')}
              </Text>
            )}
            {items.map((i) => (
              <InvitationRow
                key={i.id}
                invitation={i}
                action={
                  <ConfirmButton
                    {...cancelInvitationTexts(i)}
                    label={t('invitations.cancel')}
                    ariaLabel={t('invitations.cancel.label', { email: shownName(i.email) })}
                    danger
                    onConfirm={async () => {
                      await cancelInvitation(tenant.id, i)
                      invitations.reload()
                    }}
                  />
                }
              />
            ))}
          </List>
        )}
      </Loaded>
      <LoadMore state={invitations} />
      {startTeam && <StartTeamDialog onClose={() => setStartTeam(false)} />}
    </Stack>
  )
}

export function PolicyPage() {
  const { tenant } = useTenant()
  const { reloadTenants } = useSession()
  const { toast } = useToast()
  const [name, setName] = useState(tenant.name)
  const [policy, setPolicy] = useState<Schemas['TenantPolicy']>(tenant.policy)
  const [error, setError] = useState<unknown>()

  async function save(e: FormEvent) {
    e.preventDefault()
    setError(undefined)
    try {
      await unwrap(
        client.PATCH('/v1/tenants/{tenant_id}', { params: { path: { tenant_id: tenant.id } }, body: { name: name.trim(), policy } }),
      )
      toast(t('policy.saved'))
      await reloadTenants()
    } catch (err) {
      setError(err)
    }
  }

  const check = (key: keyof Omit<Schemas['TenantPolicy'], 'share_link_max_days'>, label: MessageKey, disabled = false) => (
    <Checkbox
      checked={policy[key]}
      disabled={disabled}
      onChange={(e) => setPolicy({ ...policy, [key]: e.target.checked })}
      label={<>{t(label)}</>}
    />
  )

  return (
    <Stack as="section" gap={3} aria-labelledby="policy-title">
      <h2 id="policy-title">{t('admin.policy')}</h2>
      <Card as="form" onSubmit={save}>
        <Field label={t('policy.name')}>
          <TextInput required value={name} onChange={(e) => setName(e.target.value)} />
        </Field>
        <Fieldset legend={t('policy.sharing')}>
          {check('members_can_share', 'policy.membersCanShare')}
          {check('allow_guests', 'policy.allowGuests')}
          {check('allow_share_links', 'policy.allowLinks')}
          {check('allow_edit_links', 'policy.allowEditLinks', !policy.allow_share_links)}
          <Field label={t('policy.linkDays')}>
            <TextInput
              type="number"
              min={1}
              value={policy.share_link_max_days ?? ''}
              disabled={!policy.allow_share_links}
              onChange={(e) => setPolicy({ ...policy, share_link_max_days: e.target.value ? Number(e.target.value) : null })}
            />
          </Field>
        </Fieldset>
        <ErrorNote error={error} />
        <Actions>
          <Button variant="primary" type="submit">
            {t('common.save')}
          </Button>
        </Actions>
      </Card>
      {tenant.kind === 'personal' && <AppAddressCard />}
    </Stack>
  )
}

/** The rules of a tenant slug (docs/STEP3.md, "Host names and slugs"), checked before the server does. */
const SLUG_PATTERN = /^(?!xn-)[a-z0-9](?:[a-z0-9]|-(?!-)){1,38}[a-z0-9]$/

/**
 * The address of a personal space's apps (card S-35, decision 0008-1). Before the first app the
 * space has none: it will get a random one (`ws-7k2m9q`), or the person chooses a readable one
 * now. The choice is public (DNS, certificate logs) and permanent, so a dialog asks first.
 */
function AppAddressCard() {
  const { tenant } = useTenant()
  const { toast } = useToast()
  const current = useApi(() => unwrap(client.GET('/v1/tenants/{tenant_id}', { params: { path: { tenant_id: tenant.id } } })), [tenant.id])
  const [slug, setSlug] = useState('')
  const [asking, setAsking] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)
  const wanted = slug.trim()

  function ask(e: FormEvent) {
    e.preventDefault()
    setProblem(SLUG_PATTERN.test(wanted) ? null : t('appAddress.invalid'))
    if (SLUG_PATTERN.test(wanted)) setAsking(true)
  }

  // A refusal that the person can fix closes the dialog and shows under the field (copy.md).
  async function choose() {
    try {
      await unwrap(client.PATCH('/v1/tenants/{tenant_id}', { params: { path: { tenant_id: tenant.id } }, body: { app_slug: wanted } }))
    } catch (err) {
      if (!(err instanceof RuumApiError)) throw err
      if (err.hint === 'app_slug_taken') return setProblem(t('appAddress.taken', { slug: shownName(wanted) }))
      if (err.hint === 'app_slug_fixed') {
        toast(t('appAddress.fixedNow'))
        return current.reload()
      }
      if (err.code === 'validation_failed') return setProblem(t('appAddress.invalid'))
      throw err
    }
    toast(t('appAddress.saved', { slug: shownName(wanted) }))
    setSlug('')
    current.reload()
  }

  return (
    <Card aria-labelledby="app-address-title">
      <h3 id="app-address-title">{t('appAddress.title')}</h3>
      <Loaded state={current}>
        {(tn) =>
          tn.app_slug ? (
            <Text>{tr('appAddress.fixed', { slug: shownName(tn.app_slug), b: (chunks) => <strong>{chunks}</strong> })}</Text>
          ) : (
            <Stack as="form" gap={4} onSubmit={ask}>
              <Text>{t('appAddress.random')}</Text>
              <Field label={t('appAddress.label')} hint={t('appAddress.hint')} error={problem} hintId="app-address-hint" errorId="app-address-error">
                <TextInput
                  value={slug}
                  maxLength={40}
                  autoComplete="off"
                  spellCheck={false}
                  aria-describedby={problem ? 'app-address-hint app-address-error' : 'app-address-hint'}
                  aria-invalid={problem ? true : undefined}
                  onChange={(e) => (setSlug(e.target.value.toLowerCase()), setProblem(null))} // i18n-ignore: a slug is lower case by rule
                />
              </Field>
              <Actions>
                <Button type="submit" disabled={!wanted}>
                  {t('appAddress.submit')}
                </Button>
              </Actions>
            </Stack>
          )
        }
      </Loaded>
      {asking && (
        <ConfirmDialog
          title={t('appAddress.confirm.title', { slug: shownName(wanted) })}
          message={<p>{t('appAddress.confirm.message')}</p>}
          confirmLabel={t('appAddress.confirm.button', { slug: shownName(wanted) })}
          onClose={() => setAsking(false)}
          onConfirm={choose}
        />
      )}
    </Card>
  )
}

function UsageMeter({
  label,
  used,
  limit,
  format = formatNumber,
}: {
  label: string
  used: number
  limit: number | null
  format?: (n: number) => string
}) {
  return (
    <Stack gap={1}>
      <Row>
        <Grow>{label}</Grow>
        <span>
          {limit === null ? t('limits.usage.unlimited', { used: format(used) }) : t('limits.usage', { used: format(used), limit: format(limit) })}
        </span>
      </Row>
      {limit !== null && <Meter max={limit} value={used} high={limit * 0.9} label={label} />}
    </Stack>
  )
}

export function LimitsPage() {
  const { tenant } = useTenant()
  const limits = useApi(
    () => unwrap(client.GET('/v1/tenants/{tenant_id}/limits', { params: { path: { tenant_id: tenant.id } } })),
    [tenant.id],
  )
  return (
    <Stack as="section" gap={3} aria-labelledby="limits-title">
      <h2 id="limits-title">{t('admin.plan')}</h2>
      <Loaded state={limits}>
        {({ plan, limits: l, usage: u }) => (
          <Card as="div">
            <p>
              {tr('limits.plan', { plan: t('limits.plan.name', { plan: shownName(plan) }), b: (chunks) => <strong>{chunks}</strong> })}
            </p>
            <UsageMeter label={t('limits.storage')} used={u.storage_bytes} limit={l.storage_bytes} format={formatBytes} />
            <UsageMeter label={t('shell.nav.agents')} used={u.agents} limit={l.agents} />
            <UsageMeter label={t('admin.members')} used={u.members} limit={l.members} />
            <Facts>
              <dt>{t('limits.largestFile')}</dt>
              <dd>{formatBytes(l.max_file_bytes)}</dd>
              <dt>{t('limits.versions')}</dt>
              <dd>
                {t('limits.versions.value', {
                  forever: l.version_days === null ? 'yes' : 'no',
                  days: l.version_days ?? 0,
                  capped: l.version_count !== null ? 'yes' : 'no',
                  count: l.version_count ?? 0,
                })}
              </dd>
              <dt>{t('limits.trash')}</dt>
              <dd>{t('limits.days', { n: l.trash_days })}</dd>
              <dt>{t('limits.adminRestore')}</dt>
              <dd>{l.admin_restore_days ? t('limits.days', { n: l.admin_restore_days }) : t('limits.notInPlan')}</dd>
              <dt>{t('limits.items')}</dt>
              <dd>{formatNumber(u.nodes)}</dd>
            </Facts>
          </Card>
        )}
      </Loaded>
    </Stack>
  )
}

/** The action of a call from one app to another (design 9.10). */
const APP_CALL = 'app.api_call'

export function AuditPage() {
  const { tenant } = useTenant()
  const [filter, setFilter] = useState('')
  // The activity log also comes as NDJSON (for export); the UI asks for JSON pages.
  const audit = usePagedApi(
    async (cursor) =>
      (await unwrap(
        client.GET('/v1/tenants/{tenant_id}/audit', {
          params: { path: { tenant_id: tenant.id }, query: { ...(filter ? { action: filter } : {}), ...(cursor ? { cursor } : {}) } },
        }),
      )) as Schemas['AuditPage'],
    [tenant.id, filter],
  )
  // Calls between apps can fill the log, so the general view leaves them out and says how many
  // (P-216). A page can hold nothing else: the note then stands alone.
  const loaded = audit.data?.items ?? []
  const shown = filter ? loaded : loaded.filter((a) => a.action !== APP_CALL)
  const hiddenCalls = loaded.length - shown.length
  // The items that entries name, by ID: their name and whether they are a folder. An item the
  // admin can't open any more (trashed for good) stays "an item".
  const nodeIds = [
    ...new Set(shown.filter((a) => a.target_type === 'node' && a.target_id).map((a) => a.target_id as string)),
  ]
  const items_ = useApi(async () => {
    const out: Record<string, AuditItem> = {}
    await Promise.all(
      nodeIds.map(async (id) => {
        try {
          const n = await unwrap(client.GET('/v1/nodes/{node_id}', { params: { path: { node_id: id } } }))
          out[id] = { name: n.parent_id ? n.name : t('shell.nav.files'), folder: n.kind === 'folder' }
        } catch {
          // Not readable: the row says "an item".
        }
      }),
    )
    return out
  }, [nodeIds.join(',')])
  return (
    <Stack as="section" gap={3} aria-labelledby="audit-title">
      <h2 id="audit-title">{t('admin.audit')}</h2>
      <Field label={t('audit.show')} hint={filter === 'auth.' ? t('audit.signIns.help') : undefined} hintId="audit-filter-help">
        <Select width="auto" value={filter} onChange={(e) => setFilter(e.target.value)} aria-describedby={filter === 'auth.' ? 'audit-filter-help' : undefined}>
            <option value="">{t('audit.filter.general')}</option>
            <option value={APP_CALL}>{t('audit.filter.appCalls')}</option>
            <option value="auth.">{t('audit.filter.auth')}</option>
            <option value="member.">{t('admin.members')}</option>
            <option value="invitation.">{t('admin.invitations')}</option>
            <option value="grant.">{t('share.access')}</option>
            <option value="share_link.">{t('audit.filter.links')}</option>
            <option value="agent.">{t('shell.nav.agents')}</option>
            <option value="node.">{t('limits.items')}</option>
            <option value="version.">{t('details.versions')}</option>
        </Select>
      </Field>
      <Loaded state={audit} skeleton={6} label={t('admin.audit')}>
        {() => (
          <>
            {hiddenCalls > 0 && (
              <Note role="status">
                {t('audit.hiddenCalls', { n: hiddenCalls })}{' '}
                <Button variant="link" onClick={() => setFilter(APP_CALL)}>
                  {t('audit.hiddenCalls.show')}
                </Button>
              </Note>
            )}
            {loaded.length === 0 ? (
              <EmptyState title={t('audit.none.title')} text={t('audit.none.text', { space: shownName(tenant.name) })} />
            ) : shown.length === 0 ? null : (
              <List>
                {shown.map((a) => (
                  <ListRow key={a.id}>
                    <Grow>
                      <Actor pair={a} /> <AuditWhat entry={a} items={items_.data ?? {}} />
                      {a.action === 'agent.key_refused' && (
                        <>
                          {' '}
                          <Badge tone="warning">{t('audit.refused')}</Badge>
                        </>
                      )}
                      {auditClient(a) && (
                        <Text as="span" tone="muted" size="sm" block>
                          {auditClient(a)}
                        </Text>
                      )}
                    </Grow>
                    <Text as="span" tone="muted" size="sm" title={formatDate(a.at)}>
                      {formatWhen(a.at)}
                    </Text>
                  </ListRow>
                ))}
              </List>
            )}
          </>
        )}
      </Loaded>
      <LoadMore state={audit} />
    </Stack>
  )
}

type AuditItem = { name: string; folder: boolean }

/** What an activity log entry did, with the item, the person and the old and new values where the entry has them. */
function AuditWhat({ entry, items }: { entry: Schemas['AuditEntry']; items: Record<string, AuditItem> }) {
  const { tenant } = useTenant()
  const names = useNames()
  const { data: passwords } = useApi(
    () => (entry.action === 'auth.app_password_used' ? unwrap(client.GET('/v1/me/app-passwords')) : Promise.resolve(null)),
    [entry.action],
  )
  const detail = auditDetail(entry, {
    person: (id) => names.person(id)?.name,
    spaceName: tenant.name,
    appPassword: (id) => passwords?.items.find((p) => p.id === id)?.name,
  })
  if (!detail) return <>{auditText(entry)}</>
  const it = detail.item ? items[detail.item] : undefined
  const item = !detail.item ? (
    ''
  ) : it ? (
    <Link to={it.folder ? tenantPath(tenant.id, 'files', detail.item) : tenantPath(tenant.id, 'item', detail.item)}>{shownName(it.name)}</Link>
  ) : (
    <span>{t('audit.anItem')}</span>
  )
  // `itemKind`: the access entries name the kind of a readable item (et "failile {item}",
  // "kaustale {item}") and say "a file or folder" in their own words when the item is unknown,
  // so the noun does not come twice (et "failile või kaustale fail või kaust"). The audit entry
  // does not carry the kind; it comes from the item, when the caller can read it.
  // The words are spans of their own, beside the link (the tests and screen readers find them).
  const out = tr(detail.key, { ...detail.values, item, itemKind: it ? (it.folder ? 'folder' : 'file') : 'other' })
  const parts = Array.isArray(out) ? out : [out]
  return <>{parts.map((p, i) => (typeof p === 'string' ? <span key={i}>{p}</span> : <Fragment key={i}>{p}</Fragment>))}</>
}
