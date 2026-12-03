// The Ruum admin console of platform admins (card ADMIN-1, design 12.3, decision 22): every space
// with its approvals of public apps and custom domains, and the change with a reason. People who
// are not platform admins see why, and the ID of their sign-in to give to the operator.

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
  Loaded,
  LoadMore,
  Note,
  PageBody,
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
} from '../../ui'
import { t } from '../../i18n'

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

function Spaces() {
  const [editing, setEditing] = useState<AdminTenant | null>(null)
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
                    {t('platform.col.kind')}
                  </Th>
                  <Th hideNarrow scope="col">
                    {t('platform.col.plan')}
                  </Th>
                  <Th hideNarrow scope="col">
                    {t('platform.col.created')}
                  </Th>
                  <Th scope="col">{t('platform.publicApps')}</Th>
                  <Th scope="col">{t('platform.customDomains')}</Th>
                  <Th scope="col">
                    <VisuallyHidden>{t('common.actions')}</VisuallyHidden>
                  </Th>
                </Tr>
              </THead>
              <TBody>
                {items.map((s) => (
                  <Tr key={s.id}>
                    <Th scope="row">{s.name}</Th>
                    <Td hideNarrow>{s.kind === 'personal' ? t('platform.kind.personal') : t('platform.kind.team')}</Td>
                    <Td hideNarrow>{t('limits.plan.name', { plan: s.plan })}</Td>
                    <Td hideNarrow>{formatDay(s.created_at)}</Td>
                    <Td>
                      <OnOff on={s.app_approval.public_apps} />
                    </Td>
                    <Td>
                      <OnOff on={s.app_approval.custom_domains} />
                    </Td>
                    <Td>
                      <Button aria-label={t('platform.change.label', { space: s.name })} onClick={() => setEditing(s)}>
                        {t('platform.change')}
                      </Button>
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
      toast(t('platform.saved', { space: space.name }))
      onSaved()
    } catch (err) {
      setError(err)
      setBusy(false)
    }
  }

  return (
    <Dialog title={t('platform.dialog.title', { space: space.name })} open onClose={() => !busy && onClose()}>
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
