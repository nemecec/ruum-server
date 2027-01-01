// The Ruum admin console of platform admins (card ADMIN-1, design 12.3, decision 22): every space
// with its approvals of public apps and custom domains, and the change with a reason. People who
// are not platform admins see why, and the ID of their sign-in to give to the operator.
//
// Card ADMIN-2 (backlog P-151): each row tells its space apart from others with the same name:
// the owner's verified email (or the owners of a team space), the app address and the space ID
// with a copy button.
//
// Card APP-1 (backlog P-153): on a phone the approvals, the copy button and Change move into the
// row's second line, so nothing is off screen and the page never scrolls sideways.
//
// Card PLAN-ADMIN: each row's plan has a "Change plan" button that opens the plan dialog
// (`PlanDialog.tsx`).

import { useState, type FormEvent } from 'react'
import { RuumApiError, unwrap } from '../../api/client'
import { loginUrl } from '../../app/auth'
import { adminClient, type AdminTenant, platformAccess } from '../../api/admin'
import { useApi } from '../../api/useApi'
import { usePagedApi } from '../../api/usePagedApi'
import { formatDay } from '../../components/format'
import {
  Actions,
  Badge,
  Button,
  ButtonAnchor,
  Checkbox,
  CopyField,
  Dialog,
  ErrorNote,
  Field,
  IconButton,
  Loaded,
  LoadMore,
  NarrowLine,
  NarrowMeta,
  Note,
  PageBody,
  Row,
  Stack,
  Table,
  TBody,
  Td,
  Text,
  TextInput,
  Th,
  THead,
  Tr,
  useToast,
  VisuallyHidden,
  shownName,
  WideOnly,
} from '../../ui'
import { t } from '../../i18n'
import { PlanDialog } from './PlanDialog'

/** The longest reason, as in the contract (`AppApprovalChange.reason`). */
const REASON_MAX = 500

export function PlatformPage() {
  const access = useApi(() => platformAccess(), [])
  return (
    <PageBody>
      <h1>{t('platform.title')}</h1>
      <Loaded state={access} skeleton={2} label={t('platform.title')}>
        {(a) => (a.platform_admin ? <Spaces /> : <NotAdmin signInId={a.sign_in_identity} />)}
      </Loaded>
    </PageBody>
  )
}

function NotAdmin({ signInId }: { signInId: string | null }) {
  return (
    <Stack gap={4}>
      <Note role="note">{t('platform.notAdmin')}</Note>
      {signInId ? (
        <Stack gap={2}>
          <CopyField label={t('platform.signInId.label')} value={signInId} wrap />
          <Text tone="muted">{t('platform.signInId.hint')}</Text>
        </Stack>
      ) : (
        <Text tone="muted">{t('platform.signInId.none')}</Text>
      )}
    </Stack>
  )
}

function OnOff({ on }: { on: boolean }) {
  return <Badge tone={on ? 'success' : 'neutral'}>{on ? t('platform.on') : t('platform.off')}</Badge>
}

function kindLabel(s: AdminTenant): string {
  return s.kind === 'personal' ? t('platform.kind.personal') : t('platform.kind.team')
}

/**
 * Who owns the space: the owner's verified email, else the name; for a team, also how many more.
 * `null` when the answer has no owners at all: a server of the previous release during a rolling
 * update (design 12.7), so the row shows the kind only instead of failing.
 */
function ownerLine(s: AdminTenant): string | null {
  const owners = s.owners as AdminTenant['owners'] | undefined
  if (!owners) return null
  const first = owners[0]
  if (!first) return t('platform.owners.none')
  const owner = first.email ? shownName(first.email) : t('platform.owner.unverified', { name: shownName(first.display_name) })
  return t('platform.owners', { owner, more: Math.max(0, (s.owner_count ?? owners.length) - 1) })
}

/** The end of the space ID: the start of a UUIDv7 is its creation time, so spaces made the same day share it. */
function shortId(id: string): string {
  return `…${id.slice(-8)}`
}

function CopyId({ space }: { space: AdminTenant }) {
  const { toast } = useToast()
  return (
    <IconButton
      icon="copy"
      size="sm"
      label={t('platform.id.copy', { space: shownName(space.name) })}
      onClick={async () => {
        try {
          await navigator.clipboard.writeText(space.id)
          toast(t('platform.id.copied', { id: space.id }))
        } catch {
          toast(t('platform.id.notCopied'))
        }
      }}
    />
  )
}

function Spaces() {
  const [editing, setEditing] = useState<AdminTenant | null>(null)
  const [planOf, setPlanOf] = useState<AdminTenant | null>(null)
  const spaces = usePagedApi(
    (cursor) => unwrap(adminClient.GET('/v1/platform/tenants', { params: { query: cursor ? { cursor } : {} } })),
    [],
  )
  return (
    <Stack gap={4}>
      <p>{t('platform.intro')}</p>
      <Loaded state={spaces} skeleton={4} label={t('platform.spaces')}>
        {({ items }) =>
          items.length === 0 ? (
            <Text tone="muted">{t('platform.empty')}</Text>
          ) : (
            <Table caption={t('platform.spaces')}>
              <THead>
                <Tr>
                  <Th scope="col">{t('common.name')}</Th>
                  <Th hideNarrow scope="col">
                    {t('platform.col.address')}
                  </Th>
                  <Th hideNarrow scope="col">
                    {t('platform.col.id')}
                  </Th>
                  <Th hideNarrow scope="col">
                    {t('platform.col.plan')}
                  </Th>
                  <Th hideNarrow scope="col">
                    {t('platform.col.created')}
                  </Th>
                  <Th hideNarrow scope="col">
                    {t('platform.publicApps')}
                  </Th>
                  <Th hideNarrow scope="col">
                    {t('platform.customDomains')}
                  </Th>
                  <Th hideNarrow scope="col">
                    <VisuallyHidden>{t('common.actions')}</VisuallyHidden>
                  </Th>
                </Tr>
              </THead>
              <TBody>
                {items.map((s) => (
                  <Tr key={s.id}>
                    {/* The row header is named by the name and the kind line only, not by the phone's second line. */}
                    <Th scope="row" aria-labelledby={`space-${s.id} space-kind-${s.id}`}>
                      <span id={`space-${s.id}`}>{shownName(s.name)}</span>
                      {/* The kind apart from the name (a personal space has its owner's plain name, P-152), then the owner. */}
                      <Text as="span" block tone="muted" size="sm" id={`space-kind-${s.id}`}>
                        {[kindLabel(s), ownerLine(s)].filter(Boolean).join(' · ')}
                      </Text>
                      <NarrowMeta>
                        {s.app_slug ? shownName(s.app_slug) : t('platform.address.none')} · {shortId(s.id)} · {t('platform.col.created')}: {formatDay(s.created_at)}
                      </NarrowMeta>
                      <NarrowLine>
                        <Row gap={1} nowrap>
                          <Text as="span" size="sm">
                            {t('platform.publicApps')}
                          </Text>
                          <OnOff on={s.app_approval.public_apps} />
                        </Row>
                        <Row gap={1} nowrap>
                          <Text as="span" size="sm">
                            {t('platform.customDomains')}
                          </Text>
                          <OnOff on={s.app_approval.custom_domains} />
                        </Row>
                        <CopyId space={s} />
                        <Button size="sm" aria-label={t('platform.change.label', { space: shownName(s.name) })} onClick={() => setEditing(s)}>
                          {t('platform.change')}
                        </Button>
                      </NarrowLine>
                      <NarrowLine>
                        <Text as="span" size="sm">
                          {t('limits.plan.name', { plan: shownName(s.plan) })}
                        </Text>
                        <Button size="sm" aria-label={t('platform.plan.change.label', { space: shownName(s.name) })} onClick={() => setPlanOf(s)}>
                          {t('platform.plan.change')}
                        </Button>
                      </NarrowLine>
                    </Th>
                    <Td hideNarrow>
                      {s.app_slug ? (
                        <Text as="span" mono size="sm" truncate>
                          {shownName(s.app_slug)}
                        </Text>
                      ) : (
                        <Text as="span" tone="muted">
                          {t('platform.address.none')}
                        </Text>
                      )}
                    </Td>
                    <Td hideNarrow>
                      <Row gap={1} nowrap>
                        <Text as="span" mono size="sm" truncate>
                          {shortId(s.id)}
                        </Text>
                        <WideOnly>
                          <CopyId space={s} />
                        </WideOnly>
                      </Row>
                    </Td>
                    <Td hideNarrow>
                      <Row gap={1} nowrap>
                        <Text as="span">{t('limits.plan.name', { plan: shownName(s.plan) })}</Text>
                        <WideOnly>
                          <Button size="sm" aria-label={t('platform.plan.change.label', { space: shownName(s.name) })} onClick={() => setPlanOf(s)}>
                            {t('platform.plan.change')}
                          </Button>
                        </WideOnly>
                      </Row>
                    </Td>
                    <Td hideNarrow>{formatDay(s.created_at)}</Td>
                    <Td hideNarrow>
                      <OnOff on={s.app_approval.public_apps} />
                    </Td>
                    <Td hideNarrow>
                      <OnOff on={s.app_approval.custom_domains} />
                    </Td>
                    <Td hideNarrow>
                      <WideOnly>
                        <Button aria-label={t('platform.change.label', { space: shownName(s.name) })} onClick={() => setEditing(s)}>
                          {t('platform.change')}
                        </Button>
                      </WideOnly>
                    </Td>
                  </Tr>
                ))}
              </TBody>
            </Table>
          )
        }
      </Loaded>
      <LoadMore state={spaces} />
      {editing && (
        <ApprovalDialog
          space={editing}
          onClose={() => setEditing(null)}
          onSaved={() => {
            setEditing(null)
            spaces.reload()
          }}
        />
      )}
      {planOf && (
        <PlanDialog
          space={planOf}
          onClose={() => setPlanOf(null)}
          onSaved={() => {
            setPlanOf(null)
            spaces.reload()
          }}
        />
      )}
    </Stack>
  )
}

/** The change of one space's approvals, with the reason for its activity log. */
function ApprovalDialog({ space, onClose, onSaved }: { space: AdminTenant; onClose: () => void; onSaved: () => void }) {
  const { toast } = useToast()
  const [publicApps, setPublicApps] = useState(space.app_approval.public_apps)
  const [customDomains, setCustomDomains] = useState(space.app_approval.custom_domains)
  const [reason, setReason] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const changed = publicApps !== space.app_approval.public_apps || customDomains !== space.app_approval.custom_domains

  async function save(e: FormEvent) {
    e.preventDefault()
    setBusy(true)
    setError(undefined)
    try {
      await unwrap(
        adminClient.PATCH('/v1/platform/tenants/{tenant_id}/app-approval', {
          params: { path: { tenant_id: space.id } },
          body: {
            ...(publicApps !== space.app_approval.public_apps ? { public_apps: publicApps } : {}),
            ...(customDomains !== space.app_approval.custom_domains ? { custom_domains: customDomains } : {}),
            reason: reason.trim(),
          },
        }),
      )
      toast(t('platform.saved', { space: shownName(space.name) }))
      onSaved()
    } catch (err) {
      setError(err)
      setBusy(false)
    }
  }

  return (
    <Dialog title={t('platform.dialog.title', { space: shownName(space.name) })} open onClose={() => !busy && onClose()}>
      <Stack as="form" gap={4} onSubmit={save}>
        <Stack gap={1}>
          <Checkbox label={t('platform.publicApps')} checked={publicApps} onChange={(e) => setPublicApps(e.target.checked)} />
          <Text tone="muted" size="sm">
            {t('platform.dialog.publicApps.hint')}
          </Text>
        </Stack>
        <Stack gap={1}>
          <Checkbox label={t('platform.customDomains')} checked={customDomains} onChange={(e) => setCustomDomains(e.target.checked)} />
          <Text tone="muted" size="sm">
            {t('platform.dialog.customDomains.hint')}
          </Text>
        </Stack>
        <Field label={t('platform.dialog.reason')} hint={t('platform.dialog.reason.hint')}>
          <TextInput required maxLength={REASON_MAX} value={reason} onChange={(e) => setReason(e.target.value)} />
        </Field>
        {/* A change needs a sign-in from the last hour (Kimi review of ADMIN-1, finding 2). */}
        {error instanceof RuumApiError && error.hint === 'platform_admin_sign_in_again' ? (
          <Note role="alert" tone="warning" action={<ButtonAnchor href={loginUrl('/platform')}>{t('platform.signInAgain.button')}</ButtonAnchor>}>
            {t('platform.signInAgain')}
          </Note>
        ) : (
          <ErrorNote error={error} />
        )}
        <Actions>
          <Button onClick={onClose} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" variant="primary" busy={busy} disabled={busy || !changed || !reason.trim()}>
            {t('common.save')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}
