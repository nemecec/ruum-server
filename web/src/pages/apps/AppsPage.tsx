// The apps of a space (card UI-APPS): every web app the person can see, and "New app", which makes an
// app from a folder of files and its first preview, as an agent does over MCP (create_app,
// deploy_app).

import { useState, type FormEvent } from 'react'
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
import { AppErrorNote } from './AppError'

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
      {creating && <NewAppDialog startFolderId={startFolder || undefined} onClose={close} />}
    </Stack>
  )
}

/** The folder of an app from its search path ("/Projects/Garden/Garden planner" gives "/Projects/Garden"). */
function parentPath(path: string): string {
  const cut = path.lastIndexOf('/')
  return cut > 0 ? path.slice(0, cut) : '/'
}

/**
 * New app: first the folder with the app's files (app.yaml at its top), then the name. The app goes
 * into that folder (an app node is never packed with the files), and its first preview starts at
 * once; the page of the preview shows its steps.
 */
export function NewAppDialog(props: { startFolderId?: string; onClose: () => void }) {
  const { tenant } = useTenant()
  const navigate = useNavigate()
  const { toast } = useToast()
  const [folder, setFolder] = useState<Node | null>(null)
  const [name, setName] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const [made, setMade] = useState<string | null>(null)

  async function submit(e: FormEvent) {
    e.preventDefault()
    if (!folder) return
    setBusy(true)
    setError(undefined)
    try {
      // A second try after a failed first preview keeps the app that the first try made.
      const appId = made ?? (await createApp(folder.id, name.trim())).app.node.id
      setMade(appId)
      const preview = await deployFolder(appId, folder.id)
      toast(t('apps.new.started', { name: name.trim() }))
      props.onClose()
      navigate(tenantPath(tenant.id, 'apps', appId, 'versions', preview.id))
    } catch (err) {
      setError(err)
      setBusy(false)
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
            pickLabel={t('apps.new.useFolder')}
            onPick={(f) => {
              setFolder(f)
              setName(f.parent_id ? f.name : '')
            }}
          />
        </Stack>
      ) : (
        <Stack as="form" gap={4} onSubmit={submit}>
          <Text>
            {t('apps.new.from', { folder: folder.parent_id ? folder.name : t('shell.nav.files') })}{' '}
            {!made && (
              <Button variant="link" onClick={() => setFolder(null)}>
                {t('apps.new.change')}
              </Button>
            )}
          </Text>
          <Field label={t('apps.new.name')} hint={t('apps.new.nameHint')}>
            <TextInput required maxLength={255} value={name} disabled={Boolean(made)} onChange={(e) => setName(e.target.value)} placeholder={t('apps.new.placeholder')} />
          </Field>
          {/* The space's top folder: the preview packs every file of the space (review note 4). */}
          {!folder.parent_id && <Note tone="warning">{t('apps.new.rootWarning', { space: tenant.name })}</Note>}
          <Text tone="muted" size="sm">
            {t('apps.new.access')}
          </Text>
          <AppErrorNote error={error} space={tenant.name} deploy />
          <Actions>
            <Button onClick={props.onClose} disabled={busy}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" variant="primary" disabled={busy || !name.trim()} busy={busy}>
              {made ? t('apps.new.retry') : t('apps.new.submit')}
            </Button>
          </Actions>
        </Stack>
      )}
    </Dialog>
  )
}
