// The apps of a space (card UI-APPS): every web app the person can see, and "New app", which makes an
// app from a folder of files and its first preview, as an agent does over MCP (create_app,
// deploy_app).

import { useId, useRef, useState, type FormEvent } from 'react'
import { Link, useNavigate, useSearchParams } from 'react-router'
import { useApi } from '../../api/useApi'
import { usePagedApi } from '../../api/usePagedApi'
import { Actor } from '../../app/names'
import { tenantPath, useTenant } from '../../app/tenant'
import { formatDate, formatWhen } from '../../components/format'
import {
  Actions,
  Badge,
  Button,
  ButtonLink,
  ConfirmDialog,
  Dialog,
  EmptyState,
  ErrorNote,
  Field,
  KindIcon,
  Loaded,
  Loading,
  LoadMore,
  Menu,
  NameCell,
  Note,
  shownName,
  Stack,
  Table,
  TBody,
  Td,
  Text,
  TextInput,
  Th,
  THead,
  Toolbar,
  Tr,
  useToast,
  VisuallyHidden,
} from '../../ui'
import { t } from '../../i18n'
import { FolderPicker, readAppFolder } from '../files/dialogs'
import type { Node } from '../files/api'
import { createApp, deployFolder, listApps, listTrashedApps, purgeTrashed, restoreTrashed, retiredAddressOf, type TrashedApp } from './api'
import { RuumApiError } from '../../api/client'
import { errorText } from '../../api/errors'
import { AppErrorNote, appErrorText } from './AppError'
import { templatesPath } from '../templates/api'

export function AppsPage() {
  const { tenant } = useTenant()
  const { toast } = useToast()
  const [params, setParams] = useSearchParams()
  const apps = usePagedApi(listApps, [tenant.id])
  // The apps in the trash that the person can restore (card UI-3). A failed read says so (with
  // Try again) and shows no trashed row: no action may act on a folder it cannot name.
  const trashed = useApi(listTrashedApps, [tenant.id])
  const [error, setError] = useState<unknown>()
  const [purging, setPurging] = useState<TrashedApp | null>(null)
  // `?new=<folder id>` opens "New app" with that folder: a deep link for agents and docs (no page links here yet).
  const startFolder = params.get('new')
  const [creating, setCreating] = useState(startFolder !== null)

  function close() {
    setCreating(false)
    if (startFolder !== null) {
      const next = new URLSearchParams(params)
      next.delete('new')
      setParams(next, { replace: true })
    }
  }

  function reload() {
    apps.reload()
    trashed.reload()
  }

  async function restore(item: TrashedApp) {
    setError(undefined)
    try {
      const res = await restoreTrashed(item.rootId)
      toast(
        item.folder
          ? t('apps.trash.restored.folder', { app: shownName(item.node.name), folder: shownName(res.node.name) })
          : t('apps.trash.restored', { app: shownName(res.node.name) }),
      )
      reload()
    } catch (err) {
      setError(err)
    }
  }

  const inTrash = trashed.data?.items ?? []
  return (
    <Stack gap={4}>
      <Toolbar>
        <h1>{t('apps.title')}</h1>
        <Actions>
          <ButtonLink to={templatesPath(tenant.id)}>{t('templates.newProject')}</ButtonLink>
          <Button variant="primary" icon="plus" onClick={() => setCreating(true)}>
            {t('apps.new')}
          </Button>
        </Actions>
      </Toolbar>
      <Text tone="muted">{t('apps.intro')}</Text>
      <ErrorNote error={error} />
      {/* One note for the page: when the list of apps fails too, its note loads both again. */}
      {!apps.error && <ErrorNote error={trashed.error} onRetry={trashed.reload} />}
      <Loaded state={{ ...apps, reload }} skeleton={3}>
        {({ items }) =>
          items.length === 0 && inTrash.length === 0 ? (
            // No button: "New app" is in the action bar (design-system 4.0, R1).
            <EmptyState title={t('apps.empty.title')} text={t('apps.empty.text')} />
          ) : (
            <Table caption={t('apps.table.caption')}>
              <THead>
                <Tr>
                  <Th scope="col">{t('common.name')}</Th>
                  <Th scope="col" hideNarrow>
                    {t('apps.table.where')}
                  </Th>
                  <Th scope="col" hideNarrow>
                    {t('files.changed')}
                  </Th>
                  <Th scope="col">
                    <VisuallyHidden>{t('common.actions')}</VisuallyHidden>
                  </Th>
                </Tr>
              </THead>
              <TBody>
                {items.map(({ node, path }) => (
                  <Tr key={node.id}>
                    {/* The row header is named by the app only, not by the second line of a narrow table. */}
                    <Th scope="row" aria-labelledby={`app-${node.id}`}>
                      <NameCell
                        icon={<KindIcon kind={node.kind} type={node.type} name={node.name} />}
                        meta={
                          <>
                            {parentPath(path)} · <span title={formatDate(node.updated_at)}>{formatWhen(node.updated_at)}</span> · <Actor pair={node.updated_by} />
                          </>
                        }
                      >
                        <Link id={`app-${node.id}`} to={tenantPath(tenant.id, 'apps', node.id)}>
                          {shownName(node.name)}
                        </Link>
                      </NameCell>
                    </Th>
                    <Td hideNarrow name>
                      <Text as="span" tone="muted" size="sm">
                        {parentPath(path)}
                      </Text>
                    </Td>
                    <Td hideNarrow name>
                      <span title={formatDate(node.updated_at)}>{formatWhen(node.updated_at)}</span>
                      <Text as="span" tone="muted" size="sm" block>
                        <Actor pair={node.updated_by} />
                      </Text>
                    </Td>
                    <Td actions />
                  </Tr>
                ))}
                {inTrash.map((item) => (
                  <TrashedAppRow key={item.node.id} item={item} onRestore={() => restore(item)} onPurge={() => setPurging(item)} />
                ))}
              </TBody>
            </Table>
          )
        }
      </Loaded>
      <LoadMore state={apps} />
      {trashed.data?.more && <Text tone="muted">{t('apps.trash.more')}</Text>}
      {creating && <NewAppDialog startFolderId={startFolder || undefined} onClose={close} onCreated={apps.reload} />}
      {purging && (
        <ConfirmDialog
          title={
            purging.folder
              ? t('apps.trash.purge.titleFolder', { folder: shownName(purging.folder.name) })
              : t('apps.trash.purge.title', { app: shownName(purging.node.name) })
          }
          message={
            purging.folder
              ? t('apps.trash.purge.messageFolder', { app: shownName(purging.node.name), folder: shownName(purging.folder.name) })
              : t('apps.trash.purge.message')
          }
          confirmLabel={t('trash.purge')}
          danger
          onClose={() => setPurging(null)}
          onConfirm={async () => {
            await purgeTrashed(purging.rootId)
            toast(t('trash.purged', { name: shownName(purging.folder ? purging.folder.name : purging.node.name) }))
            reload()
          }}
        />
      )}
    </Stack>
  )
}

/**
 * An app in the trash (card UI-3): greyed, marked "In the trash", with Restore and, in its menu,
 * Delete for good. Its name is not a link: the app page needs a live app. When a folder above the
 * app went to the trash with it, the row says so, and both actions act on that folder.
 */
function TrashedAppRow(props: { item: TrashedApp; onRestore: () => void; onPurge: () => void }) {
  const { node, folder } = props.item
  const appLabel = shownName(node.name)
  const where = folder ? t('apps.trash.withFolder', { folder: shownName(folder.name) }) : undefined
  // When it went to the trash: the badge says where it is.
  const when = node.trashed_at && <span title={formatDate(node.trashed_at)}>{formatWhen(node.trashed_at)}</span>
  return (
    <Tr muted>
      <Th scope="row">
        <NameCell
          icon={<KindIcon kind={node.kind} type={node.type} name={node.name} />}
          meta={
            <>
              {where}
              {where && when && ' · '}
              {when}
            </>
          }
        >
          {appLabel} <Badge>{t('apps.trash.badge')}</Badge>
        </NameCell>
      </Th>
      <Td hideNarrow name>
        <Text as="span" size="sm">
          {where ?? '-'}
        </Text>
      </Td>
      <Td hideNarrow>{when}</Td>
      <Td actions>
        <Button size="sm" aria-label={t('trash.restore.named', { name: appLabel })} onClick={props.onRestore}>
          {t('trash.restore')}
        </Button>
        <Menu
          icon="more"
          ariaLabel={t('trash.more', { name: appLabel })}
          quiet
          align="end"
          items={[{ label: t('trash.purge'), danger: true, onSelect: props.onPurge }]}
        />
      </Td>
    </Tr>
  )
}

/** The folder of an app from its search path ("/Projects/Garden/Garden planner" gives "/Projects/Garden"). */
function parentPath(path: string): string {
  const cut = path.lastIndexOf('/')
  return cut > 0 ? path.slice(0, cut).split('/').map(shownName).join('/') : '/'
}

/**
 * New app (docs/ux/apps/screens.md A2b): first the folder with the app's files (app.yaml at its
 * top; the picker checks it before the next step), then the name. The app goes into that folder (an
 * app node is never packed with the files), and its first preview starts at once; the page of the
 * preview shows its steps. If the preview cannot start after the app was made, the app is kept:
 * the dialog closes, the list shows the app, and its page offers a new preview (rule R7).
 */
export function NewAppDialog(props: {
  startFolderId?: string
  /**
   * The folder, already chosen (the folder's menu "Create an app from this folder", card UI-3):
   * the dialog opens on the name, without the picker, and checks app.yaml itself.
   */
  folder?: Node
  onClose: () => void
  onCreated?: () => void
}) {
  const { tenant } = useTenant()
  const navigate = useNavigate()
  const { toast } = useToast()
  const preset = props.folder ?? null
  const [folder, setFolder] = useState<Node | null>(preset)
  const [apps, setApps] = useState<Node[]>([])
  // The folder chosen without the picker: app.yaml and its apps are read here (`null` while reading).
  const presetInfo = useApi(() => (preset ? readAppFolder(preset) : Promise.resolve(null)), [preset?.id])
  const [name, setName] = useState(() => (preset ? (preset.parent_id ? preset.name : tenant.name) : ''))
  const [nameError, setNameError] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  // The name's own address belonged to a deleted app of this space (card ADDR-1): the person may
  // give it to the new app after the warning, or choose another name.
  const [former, setFormer] = useState<{ slug: string; usedBy: string | null; name: string; folderId: string } | null>(null)
  const nameRef = useRef<HTMLInputElement>(null)
  const nameErrorId = useId()

  // Only the preset folder is checked here; a folder from the picker was checked there.
  const checkingPreset = Boolean(preset && folder?.id === preset.id)
  const presetApps = checkingPreset ? (presetInfo.data?.apps ?? []) : apps
  const noManifest = checkingPreset && presetInfo.data !== undefined && presetInfo.data !== null && !presetInfo.data.hasManifest
  const presetPending = checkingPreset && (presetInfo.loading || presetInfo.error !== undefined || noManifest)

  async function submit(e: FormEvent | null, reuse = false) {
    e?.preventDefault()
    if (!folder || presetPending) return
    const appName = name.trim()
    // The confirm is for the folder and the name that the warning named, nothing else.
    if (reuse && (!former || former.folderId !== folder.id || former.name !== appName)) {
      setFormer(null)
      return
    }
    if (!appName) {
      setNameError(true)
      nameRef.current?.focus()
      return
    }
    setBusy(true)
    setError(undefined)
    let appId: string
    try {
      appId = (await createApp(folder.id, appName, reuse)).app.node.id
    } catch (err) {
      // Nothing was made: the dialog stays, with the way back to the folder.
      const f = reuse ? null : retiredAddressOf(err)
      if (f) setFormer({ ...f, name: appName, folderId: folder.id })
      else setError(err)
      setBusy(false)
      return
    }
    setFormer(null)
    props.onCreated?.()
    try {
      const preview = await deployFolder(appId, folder.id)
      toast(t('apps.new.started', { name: shownName(appName) }))
      props.onClose()
      navigate(tenantPath(tenant.id, 'apps', appId, 'versions', preview.id))
    } catch (err) {
      // The app exists: never leave it hidden behind the dialog. Its page makes a new preview.
      const folderName = folder.parent_id ? folder.name : t('shell.nav.files')
      const reason = appErrorText(err, tenant.name, true, folderName) ?? (err instanceof RuumApiError ? errorText(err, { space: tenant.name }) : t('error.try_again'))
      props.onClose()
      navigate(tenantPath(tenant.id, 'apps', appId))
      toast(t('apps.new.previewFailed', { name: shownName(appName), reason }), { error: true })
    }
  }

  return (
    <Dialog title={t('apps.new.title')} open onClose={() => !busy && props.onClose()} size="md">
      {!folder ? (
        <Stack gap={4}>
          <Text>{t('apps.new.pick')}</Text>
          <FolderPicker
            tenantId={tenant.id}
            startId={props.startFolderId ?? preset?.id}
            forApp
            spaceName={tenant.name}
            pickLabel={(folderName) => t('picker.use', { name: folderName })}
            onPick={(f, info) => {
              setFormer(null)
              setFolder(f)
              setApps(info?.apps ?? [])
              setError(undefined)
              // The folder's name, or the space's for its top folder; the person may change it.
              setName(f.parent_id ? f.name : tenant.name)
              setNameError(false)
            }}
          />
        </Stack>
      ) : (
        <Stack as="form" gap={4} onSubmit={submit}>
          <Text>
            {t('apps.new.from', { folder: folder.parent_id ? shownName(folder.name) : t('shell.nav.files') })}{' '}
            <Button
              variant="link"
              disabled={busy}
              onClick={() => {
                setFormer(null)
                setFolder(null)
              }}
            >
              {t('apps.new.change')}
            </Button>
          </Text>
          {checkingPreset && presetInfo.loading && <Loading label={t('apps.new.checking')} />}
          {checkingPreset && <ErrorNote error={presetInfo.error} />}
          {noManifest && (
            <Note tone="warning">
              {t('apps.error.noManifest', { hasFolder: 'yes', folder: folder.parent_id ? shownName(folder.name) : t('shell.nav.files') })}{' '}
              <Button
                variant="link"
                onClick={() => {
                  setFormer(null)
                  setFolder(null)
                }}
              >
                {t('apps.new.pickOther')}
              </Button>
            </Note>
          )}
          {presetApps.length > 0 && (
            <Note>
              {t('apps.new.existing', { app: shownName(presetApps[0].name) })}{' '}
              <Link to={tenantPath(tenant.id, 'apps', presetApps[0].id)}>{t('apps.new.existing.open', { app: shownName(presetApps[0].name) })}</Link>
            </Note>
          )}
          <Field
            label={t('apps.new.name')}
            hint={t('apps.new.nameHint')}
            error={nameError ? t('apps.new.nameMissing') : undefined}
            errorId={nameErrorId}
          >
            <TextInput
              ref={nameRef}
              maxLength={255}
              value={name}
              aria-invalid={nameError || undefined}
              aria-describedby={nameError ? nameErrorId : undefined}
              onChange={(e) => {
                setName(e.target.value)
                if (e.target.value.trim()) setNameError(false)
                // Another name may have another address: the warning is for the name it named.
                if (former && e.target.value.trim() !== former.name) setFormer(null)
              }}
              placeholder={t('apps.new.placeholder')}
            />
          </Field>
          {former && (
            <Note tone="warning" role="alert">
              <Stack gap={2}>
                <Text>
                  {former.usedBy
                    ? t('apps.new.reuse.warning', { app: shownName(former.usedBy) })
                    : t('apps.new.reuse.warningUnnamed')}
                </Text>
                <Text>{t('apps.new.reuse.browserData')}</Text>
                <Actions align="start">
                  <Button size="sm" variant="primary" disabled={busy} busy={busy} onClick={() => void submit(null, true)}>
                    {t('apps.new.reuse.confirm')}
                  </Button>
                  <Button
                    size="sm"
                    disabled={busy}
                    onClick={() => {
                      setFormer(null)
                      nameRef.current?.focus()
                    }}
                  >
                    {t('apps.new.reuse.other')}
                  </Button>
                </Actions>
              </Stack>
            </Note>
          )}
          {/* The space's top folder: the preview packs every file of the space (review note 4). */}
          {!folder.parent_id && <Note tone="warning">{t('apps.new.rootWarning', { space: shownName(tenant.name) })}</Note>}
          <Text tone="muted" size="sm">
            {t('apps.new.access')}
          </Text>
          <AppErrorNote error={error} space={tenant.name} deploy folder={folder.parent_id ? folder.name : t('shell.nav.files')} />
          <Actions>
            <Button onClick={props.onClose} disabled={busy}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" variant="primary" disabled={busy || presetPending || former !== null} busy={busy}>
              {t('apps.new.submit')}
            </Button>
          </Actions>
        </Stack>
      )}
    </Dialog>
  )
}
