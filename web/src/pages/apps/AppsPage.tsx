// The apps of a space (card UI-APPS): every web app the person can see, and "New app", which makes an
// app from a folder of files and its first preview, as an agent does over MCP (create_app,
// deploy_app).

import { useId, useRef, useState, type FormEvent } from 'react'
import { Link, useNavigate, useSearchParams } from 'react-router'
import { usePagedApi } from '../../api/usePagedApi'
import { Actor } from '../../app/names'
import { tenantPath, useTenant } from '../../app/tenant'
import { formatDate, formatWhen } from '../../components/format'
import {
  Actions,
  Button,
  Dialog,
  EmptyState,
  Field,
  KindIcon,
  Loaded,
  LoadMore,
  NameCell,
  Note,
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
} from '../../ui'
import { t } from '../../i18n'
import { FolderPicker } from '../files/dialogs'
import type { Node } from '../files/api'
import { createApp, deployFolder, listApps } from './api'
import { RuumApiError } from '../../api/client'
import { errorCopy, errorText } from '../../api/errors'
import { AppErrorNote, appErrorText } from './AppError'

export function AppsPage() {
  const { tenant } = useTenant()
  const [params, setParams] = useSearchParams()
  const apps = usePagedApi(listApps, [tenant.id])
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

  return (
    <Stack gap={4}>
      <Toolbar>
        <h1>{t('apps.title')}</h1>
        <Actions>
          <Button variant="primary" icon="plus" onClick={() => setCreating(true)}>
            {t('apps.new')}
          </Button>
        </Actions>
      </Toolbar>
      <Text tone="muted">{t('apps.intro')}</Text>
      <Loaded state={apps} skeleton={3}>
        {({ items }) =>
          items.length === 0 ? (
            <EmptyState title={t('apps.empty.title')} text={t('apps.empty.text')}>
              <Button variant="primary" onClick={() => setCreating(true)}>
                {t('apps.new')}
              </Button>
            </EmptyState>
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
                </Tr>
              </THead>
              <TBody>
                {items.map(({ node, path }) => (
                  <Tr key={node.id}>
                    <Th scope="row">
                      <NameCell icon={<KindIcon kind={node.kind} type={node.type} name={node.name} />}>
                        <Link to={tenantPath(tenant.id, 'apps', node.id)}>{node.name}</Link>
                      </NameCell>
                    </Th>
                    <Td hideNarrow>
                      <Text as="span" tone="muted" size="sm">
                        {parentPath(path)}
                      </Text>
                    </Td>
                    <Td hideNarrow>
                      <span title={formatDate(node.updated_at)}>{formatWhen(node.updated_at)}</span>
                      <Text as="span" tone="muted" size="sm" block>
                        <Actor pair={node.updated_by} />
                      </Text>
                    </Td>
                  </Tr>
                ))}
              </TBody>
            </Table>
          )
        }
      </Loaded>
      <LoadMore state={apps} />
      {creating && <NewAppDialog startFolderId={startFolder || undefined} onClose={close} onCreated={apps.reload} />}
    </Stack>
  )
}

/** The folder of an app from its search path ("/Projects/Garden/Garden planner" gives "/Projects/Garden"). */
function parentPath(path: string): string {
  const cut = path.lastIndexOf('/')
  return cut > 0 ? path.slice(0, cut) : '/'
}

/**
 * Our copy of an error for a sentence of our own: the shared copy of a known code (a 5xx gives its
 * reference), else the generic copy. Never the server's message (rule R7; Kimi review of UX-3: an
 * unknown code would otherwise fall back to it).
 */
function safeReason(err: unknown, space: string): string {
  if (err instanceof RuumApiError && (err.status >= 500 || Object.hasOwn(errorCopy, err.code))) return errorText(err, { space })
  return t('error.try_again')
}

/**
 * New app (docs/ux/apps/screens.md A2b): first the folder with the app's files (app.yaml at its
 * top; the picker checks it before the next step), then the name. The app goes into that folder (an
 * app node is never packed with the files), and its first preview starts at once; the page of the
 * preview shows its steps. If the preview cannot start after the app was made, the app is kept:
 * the dialog closes, the list shows the app, and its page offers a new preview (rule R7).
 */
export function NewAppDialog(props: { startFolderId?: string; onClose: () => void; onCreated?: () => void }) {
  const { tenant } = useTenant()
  const navigate = useNavigate()
  const { toast } = useToast()
  const [folder, setFolder] = useState<Node | null>(null)
  const [apps, setApps] = useState<Node[]>([])
  const [name, setName] = useState('')
  const [nameError, setNameError] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const nameRef = useRef<HTMLInputElement>(null)
  const nameErrorId = useId()

  async function submit(e: FormEvent) {
    e.preventDefault()
    if (!folder) return
    const appName = name.trim()
    if (!appName) {
      setNameError(true)
      nameRef.current?.focus()
      return
    }
    setBusy(true)
    setError(undefined)
    let appId: string
    try {
      appId = (await createApp(folder.id, appName)).app.node.id
    } catch (err) {
      // Nothing was made: the dialog stays, with the way back to the folder.
      setError(err)
      setBusy(false)
      return
    }
    props.onCreated?.()
    try {
      const preview = await deployFolder(appId, folder.id)
      toast(t('apps.new.started', { name: appName }))
      props.onClose()
      navigate(tenantPath(tenant.id, 'apps', appId, 'versions', preview.id))
    } catch (err) {
      // The app exists: never leave it hidden behind the dialog. Its page makes a new preview.
      const folderName = folder.parent_id ? folder.name : t('shell.nav.files')
      const reason = appErrorText(err, tenant.name, true, folderName) ?? safeReason(err, tenant.name)
      props.onClose()
      navigate(tenantPath(tenant.id, 'apps', appId))
      toast(t('apps.new.previewFailed', { name: appName, reason }), { error: true })
    }
  }

  return (
    <Dialog title={t('apps.new.title')} open onClose={() => !busy && props.onClose()} size="md">
      {!folder ? (
        <Stack gap={4}>
          <Text>{t('apps.new.pick')}</Text>
          <FolderPicker
            tenantId={tenant.id}
            startId={props.startFolderId}
            forApp
            spaceName={tenant.name}
            pickLabel={(folderName) => t('picker.use', { name: folderName })}
            onPick={(f, info) => {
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
            {t('apps.new.from', { folder: folder.parent_id ? folder.name : t('shell.nav.files') })}{' '}
            <Button variant="link" disabled={busy} onClick={() => setFolder(null)}>
              {t('apps.new.change')}
            </Button>
          </Text>
          {apps.length > 0 && (
            <Note>
              {t('apps.new.existing', { app: apps[0].name })}{' '}
              <Link to={tenantPath(tenant.id, 'apps', apps[0].id)}>{t('apps.new.existing.open', { app: apps[0].name })}</Link>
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
              }}
              placeholder={t('apps.new.placeholder')}
            />
          </Field>
          {/* The space's top folder: the preview packs every file of the space (review note 4). */}
          {!folder.parent_id && <Note tone="warning">{t('apps.new.rootWarning', { space: tenant.name })}</Note>}
          <Text tone="muted" size="sm">
            {t('apps.new.access')}
          </Text>
          <AppErrorNote error={error} space={tenant.name} deploy folder={folder.parent_id ? folder.name : t('shell.nav.files')} />
          <Actions>
            <Button onClick={props.onClose} disabled={busy}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" variant="primary" disabled={busy} busy={busy}>
              {t('apps.new.submit')}
            </Button>
          </Actions>
        </Stack>
      )}
    </Dialog>
  )
}
