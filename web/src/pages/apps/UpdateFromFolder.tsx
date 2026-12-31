// A new version of an existing app from another folder (card APP-2; the person's decision of
// 2026-12-05, item 5). Two ways in: a folder's menus ("Update an app from this folder...": pick one
// of the space's apps) and the app page ("Use another folder...": pick a folder). Both end on the
// same review: which app, which folder, the folder it comes from now, and what to look out for.
// Then the dialog makes a preview of that app from the folder (createAppDeployment, `source.kind:
// folder`): the preview's page and the publish dialog show what changes, as for every preview.
//
// Rules: the person needs `deploy` on the app (the dialog reads it with getApp) and can only pick
// folders they can read; the server checks both again. The app never changes its name or address
// here: app.yaml has no name, and a folder that holds another app asks first (never a silent move).

import { useState, type FormEvent } from 'react'
import { useNavigate } from 'react-router'
import { useApi } from '../../api/useApi'
import { usePagedApi } from '../../api/usePagedApi'
import { tenantPath, useTenant } from '../../app/tenant'
import {
  Actions,
  Button,
  Checkbox,
  Dialog,
  ErrorNote,
  Fact,
  Facts,
  Field,
  KindIcon,
  Loaded,
  Loading,
  LoadMore,
  Note,
  Picker,
  PickerEmpty,
  PickerItem,
  shownName,
  Stack,
  Text,
  TextInput,
  useToast,
} from '../../ui'
import { t } from '../../i18n'
import { FolderPicker, readAppFolder, type AppFolderInfo } from '../files/dialogs'
import type { Node } from '../files/api'
import { currentFolderOf, deployFolder, getApp, listApps, listDeployments, mayDeploy, type App, type Deployment } from './api'
import { AppErrorNote } from './AppError'
import { SourceFolder, type DeploymentPageState } from './DeploymentPage'

/**
 * The dialog. Give `folder` (a folder's menus: the person picks the app) or `app` (the app page:
 * the person picks the folder). `deployments` are the app's, when the page has them already.
 */
export function UpdateFromFolderDialog(props: { folder?: Node; app?: App; deployments?: Deployment[]; onClose: () => void }) {
  const [app, setApp] = useState<App | null>(props.app ?? null)
  const [folder, setFolder] = useState<Node | null>(props.folder ?? null)
  // What the picker read of the chosen folder; a preset folder is read by the review.
  const [pickedInfo, setPickedInfo] = useState<AppFolderInfo | null>(null)
  const [busy, setBusy] = useState(false)
  const title = app ? t('apps.update.title', { app: shownName(app.node.name) }) : t('apps.update.titlePick')
  return (
    <Dialog title={title} open onClose={() => !busy && props.onClose()} size="md">
      {!app ? (
        <AppChoice folder={props.folder!} onPick={setApp} />
      ) : !folder ? (
        <FolderChoice
          app={app}
          onPick={(f, info) => {
            setFolder(f)
            setPickedInfo(info)
          }}
        />
      ) : (
        <Review
          app={app}
          folder={folder}
          pickedInfo={props.folder && folder.id === props.folder.id ? null : pickedInfo}
          deployments={props.app ? props.deployments : undefined}
          busy={busy}
          setBusy={setBusy}
          onOtherApp={props.app ? undefined : () => setApp(null)}
          onOtherFolder={props.folder ? undefined : () => setFolder(null)}
          onClose={props.onClose}
        />
      )}
    </Dialog>
  )
}

/** Step 1 from a folder: the space's apps that the person may make previews of (UX-3 picker). */
function AppChoice({ folder, onPick }: { folder: Node; onPick: (app: App) => void }) {
  const { tenant } = useTenant()
  const apps = usePagedApi(listApps, [tenant.id])
  const [selected, setSelected] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const [refused, setRefused] = useState<string | null>(null)
  const folderName = folder.parent_id ? shownName(folder.name) : t('shell.nav.files')
  return (
    <Stack gap={4}>
      <Text>{t('apps.update.pickApp', { folder: folderName })}</Text>
      <Loaded state={apps} skeleton={3}>
        {({ items, nextCursor }) => {
          const choices = items.filter((h) => mayDeploy(h.node))
          const chosen = choices.find((h) => h.node.id === selected)
          return (
            <Stack gap={4}>
              <Picker label={t('apps.update.apps')}>
                {choices.map(({ node }, i) => (
                  <PickerItem
                    key={node.id}
                    icon={<KindIcon kind={node.kind} type={node.type} name={node.name} />}
                    selected={node.id === selected}
                    tabbable={selected ? node.id === selected : i === 0}
                    onSelect={() => {
                      setSelected(node.id)
                      setRefused(null)
                      setError(undefined)
                    }}
                  >
                    {shownName(node.name)}
                  </PickerItem>
                ))}
                {/* With more pages, Load more may still find one: no "no apps" text yet. */}
                {choices.length === 0 && !nextCursor && <PickerEmpty>{t('apps.update.noApps')}</PickerEmpty>}
              </Picker>
              <LoadMore state={apps} />
              {refused && <Note tone="warning">{t('apps.update.cannotDeploy', { app: shownName(refused) })}</Note>}
              <ErrorNote error={error} />
              <Actions>
                <Button
                  variant="primary"
                  busy={busy}
                  disabled={!chosen || busy}
                  onClick={async () => {
                    if (!chosen) return
                    setBusy(true)
                    setError(undefined)
                    try {
                      // The search answer is a hint only: the app's own permissions decide (`deploy`).
                      const app = await getApp(chosen.node.id)
                      if (!app.my_permissions?.deploy) setRefused(app.node.name)
                      else onPick(app)
                    } catch (e) {
                      setError(e)
                    } finally {
                      setBusy(false)
                    }
                  }}
                >
                  {chosen ? t('picker.useApp', { name: shownName(chosen.node.name) }) : t('apps.update.chooseApp')}
                </Button>
              </Actions>
            </Stack>
          )
        }}
      </Loaded>
    </Stack>
  )
}

/** Step 1 from the app page: a folder with app.yaml at its top (the New app picker). */
function FolderChoice({ app, onPick }: { app: App; onPick: (folder: Node, info: AppFolderInfo | null) => void }) {
  const { tenant } = useTenant()
  return (
    <Stack gap={4}>
      <Text>{t('apps.update.pickFolder', { app: shownName(app.node.name) })}</Text>
      <FolderPicker
        tenantId={tenant.id}
        startId={app.node.parent_id ?? undefined}
        forApp
        spaceName={tenant.name}
        pickLabel={(name) => t('picker.use', { name })}
        onPick={onPick}
      />
    </Stack>
  )
}

/**
 * The review before the preview: the app (its name and address stay), the folder, the folder it
 * comes from now, and the checks of the folder. A folder without app.yaml cannot go on; a folder
 * that holds another app asks first.
 */
function Review(props: {
  app: App
  folder: Node
  /** What the picker read of the folder; `null` reads it here. */
  pickedInfo: AppFolderInfo | null
  deployments?: Deployment[]
  busy: boolean
  setBusy: (busy: boolean) => void
  onOtherApp?: () => void
  onOtherFolder?: () => void
  onClose: () => void
}) {
  const { app, folder } = props
  const { tenant } = useTenant()
  const { toast } = useToast()
  const navigate = useNavigate()
  const [label, setLabel] = useState('')
  const [confirmed, setConfirmed] = useState(false)
  const [error, setError] = useState<unknown>()
  const info = useApi(() => (props.pickedInfo ? Promise.resolve(props.pickedInfo) : readAppFolder(folder)), [folder.id, props.pickedInfo])
  const now = useApi(async () => {
    const newest = props.deployments ? props.deployments[0] : (await listDeployments(app.node.id, { limit: 1 })).items[0]
    return currentFolderOf(app, newest)
  }, [app.node.id, props.deployments])
  const folderName = folder.parent_id ? folder.name : t('shell.nav.files')
  const shownFolderName = folder.parent_id ? shownName(folder.name) : t('shell.nav.files')
  const shownAppName = shownName(app.node.name)
  const otherApps = (info.data?.apps ?? []).filter((a) => a.id !== app.node.id)
  const noManifest = info.data !== undefined && !info.data.hasManifest
  const same = now.data === folder.id
  const ready = info.data !== undefined && !noManifest && (otherApps.length === 0 || confirmed)

  async function submit(e: FormEvent) {
    e.preventDefault()
    if (!ready) return
    props.setBusy(true)
    setError(undefined)
    try {
      const d = await deployFolder(app.node.id, folder.id, label.trim() || undefined)
      toast(t('apps.update.started', { app: shownAppName, folder: shownFolderName }))
      props.onClose()
      navigate(tenantPath(tenant.id, 'apps', app.node.id, 'versions', d.id), { state: { deployment: d } satisfies DeploymentPageState })
    } catch (err) {
      setError(err)
      props.setBusy(false)
    }
  }

  return (
    <Stack as="form" gap={4} onSubmit={submit}>
      <Facts>
        <Fact label={t('apps.update.fact.app')}>
          {shownAppName}
          {props.onOtherApp && (
            <>
              {' '}
              <Button variant="link" disabled={props.busy} onClick={props.onOtherApp}>
                {t('apps.new.change')}
              </Button>
            </>
          )}
        </Fact>
        <Fact label={t('apps.update.fact.folder')}>
          <SourceFolder tenantId={tenant.id} folderId={folder.id} />
          {props.onOtherFolder && (
            <>
              {' '}
              <Button variant="link" disabled={props.busy} onClick={props.onOtherFolder}>
                {t('apps.new.change')}
              </Button>
            </>
          )}
        </Fact>
        <Fact label={t('apps.update.fact.now')}>
          {now.loading ? (
            <Loading label={t('apps.new.checking')} />
          ) : now.data ? (
            <SourceFolder tenantId={tenant.id} folderId={now.data} />
          ) : (
            t('apps.update.now.unknown')
          )}
        </Fact>
      </Facts>
      <ErrorNote error={now.error} onRetry={now.reload} />
      {info.loading && <Loading label={t('apps.new.checking')} />}
      <ErrorNote error={info.error} onRetry={info.reload} />
      {same && <Note>{t('apps.update.same', { app: shownAppName })}</Note>}
      {noManifest && (
        <Note tone="warning">
          {t('apps.error.noManifest', { hasFolder: 'yes', folder: shownFolderName })}
          {props.onOtherFolder && (
            <>
              {' '}
              <Button variant="link" onClick={props.onOtherFolder}>
                {t('apps.new.pickOther')}
              </Button>
            </>
          )}
        </Note>
      )}
      {otherApps.length > 0 && (
        <Note tone="warning">
          <Stack gap={2}>
            <Text>{t('apps.update.otherApp', { other: shownName(otherApps[0].name), app: shownAppName })}</Text>
            <Checkbox
              label={t('apps.update.otherApp.confirm', { app: shownAppName })}
              checked={confirmed}
              disabled={props.busy}
              onChange={(e) => setConfirmed(e.target.checked)}
            />
          </Stack>
        </Note>
      )}
      {!folder.parent_id && <Note tone="warning">{t('apps.new.rootWarning', { space: shownName(tenant.name) })}</Note>}
      <Text>{t('apps.update.text', { app: shownAppName })}</Text>
      <Field label={t('apps.preview.label')} hint={t('apps.preview.labelHint')}>
        <TextInput maxLength={200} value={label} disabled={props.busy} onChange={(e) => setLabel(e.target.value)} placeholder={t('apps.preview.labelPlaceholder')} />
      </Field>
      <AppErrorNote error={error} space={tenant.name} deploy folder={folderName} />
      <Actions>
        <Button onClick={props.onClose} disabled={props.busy}>
          {t('common.cancel')}
        </Button>
        <Button type="submit" variant="primary" busy={props.busy} disabled={props.busy || !ready}>
          {t('apps.update.submit')}
        </Button>
      </Actions>
    </Stack>
  )
}
