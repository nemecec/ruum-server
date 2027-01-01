import { useEffect, useRef, useState, type ChangeEvent, type DragEvent } from 'react'
import { Link, useNavigate, useParams, useSearchParams } from 'react-router'
import { client, RuumApiError, unwrap } from '../../api/client'
import { useApi } from '../../api/useApi'
import { usePagedApi } from '../../api/usePagedApi'
import { Actor } from '../../app/names'
import { tenantPath, useTenant } from '../../app/tenant'
import { useSession } from '../../app/useSession'
import { FailedPage } from '../../components/FailedPage'
import { formatBytes, formatDate, formatWhen } from '../../components/format'
import {
  Actions,
  Badge,
  BareCheckbox,
  Breadcrumbs,
  Button,
  Card,
  ConfirmDialog,
  Crumb,
  CurrentCrumb,
  DropZone,
  EmptyState,
  ErrorNote,
  KindIcon,
  Loaded,
  Loading,
  LoadMore,
  Menu,
  NameCell,
  ProseList,
  SelectionBar,
  SortHeader,
  SplitView,
  Table,
  TBody,
  Td,
  Text,
  Th,
  THead,
  Toolbar,
  Tr,
  useNarrow,
  useToast,
  VisuallyHidden,
  type MenuItem,
  shownName,
  WideOnly,
} from '../../ui'
import {
  appsIn,
  findFilesByName,
  FolderError,
  isAppNode,
  isNoAccess,
  listChildren,
  listSharedWithMe,
  openFolder,
  moveNodes,
  nameKey,
  newVersionTarget,
  refreshNode,
  trashNodes,
  type Node,
} from './api'
import { templatesPath } from '../templates/api'
import { NewAppDialog } from '../apps/AppsPage'
import { hasDeployableApps } from '../apps/api'
import { UpdateFromFolderDialog } from '../apps/UpdateFromFolder'
import { isIssueNode, issuePath } from '../issues/api'
import { canFileInFolder } from '../issues/helpers'
import { CreateIssueDialog } from '../issues/CreateIssueDialog'
import { MoveDialog, NameDialog } from './dialogs'
import { focusPageHeading } from '../../components/dom'
import { EmailShareCheck } from './EmailShareCheck'
import { NodeDetails } from './NodeDetails'
import { SharedTable } from './SharedPage'
import { useFolderUpload } from './FolderUpload'
import { UploadMenu } from './UploadMenu'
import { ConflictDialog, type ConflictChoice } from './uploads'
import { useUploads, useUploadsDone, type UploadPlan } from './useUploads'
import { VersionsPanel } from './VersionsPanel'
import { currentIntl, itemKindOf, t } from '../../i18n'
import { dropEntries, entriesFromDrop, entriesFromPicker } from '../../upload/folder'

/**
 * Files whose names are taken, and the folder they go to, while the conflict dialog is open.
 * `existing` maps `nameKey` to the file of that name. `again` is set when the server answered
 * `name_taken` for files of an earlier plan (see `askAgain`).
 */
type Pending = { files: File[]; folder: Node; existing: Map<string, Node>; again: boolean }

/**
 * A folder that did not load. Its name and its parents are known when the person came from the folder
 * above or below it (`before`, `beforeItems`); else the page keeps the way back to Files.
 */
function FolderFailed(props: { folderId?: string; failure: FolderError; before: Node[]; beforeItems: Node[]; onRetry: () => void }) {
  const { folderId, failure, before } = props
  const { tenant } = useTenant()
  const files = <Link to={tenantPath(tenant.id, 'files')}>{t('shell.nav.files')}</Link>
  let chain: Node[] = []
  // A folder that the person may not open (any more) is not named.
  if (folderId && !isNoAccess(failure.cause)) {
    const at = before.findIndex((n) => n.id === folderId)
    const child = failure.folder ?? props.beforeItems.find((n) => n.id === folderId)
    if (at >= 0) chain = before.slice(0, at + 1)
    else if (child) chain = child.parent_id === before.at(-1)?.id ? [...before, child] : [child]
  }
  const folder = chain.at(-1)
  const title = !folderId || folder?.parent_id === null ? t('shell.nav.files') : folder && shownName(folder.name)
  return (
    <FailedPage
      crumbs={
        folderId && folder?.parent_id !== null ? (
          <Breadcrumbs>
            {/* The chain of a shared folder starts at that folder; the way back is Files all the same. */}
            {chain[0]?.parent_id !== null && <Crumb>{files}</Crumb>}
            {chain.slice(0, -1).map((a) => (
              <Crumb key={a.id}>{a.parent_id ? <Link to={tenantPath(tenant.id, 'files', a.id)}>{shownName(a.name)}</Link> : files}</Crumb>
            ))}
            {title && <CurrentCrumb>{title}</CurrentCrumb>}
          </Breadcrumbs>
        ) : null
      }
      title={title}
      error={failure.cause}
      onRetry={props.onRetry}
    />
  )
}

/** The file browser: one folder, its breadcrumbs, its children and the details of one child. */
export function FilesPage() {
  const { folderId } = useParams()
  const { tenant, listed, role } = useTenant()
  const { toast } = useToast()
  const navigate = useNavigate()
  const [params, setParams] = useSearchParams()
  const selectedId = params.get('node')
  const panel = params.get('panel')
  const [error, setError] = useState<unknown>()
  const [newFolder, setNewFolder] = useState(false)
  // Filing an issue directly from a folder where the person has `comment` access (card U-4a).
  const [newIssue, setNewIssue] = useState(false)
  const [checked, setChecked] = useState<Set<string>>(new Set())
  const [moving, setMoving] = useState<Node[] | null>(null)
  const [pending, setPending] = useState<Pending | null>(null)
  const [dropTarget, setDropTarget] = useState<string | null>(null)
  // "Create an app from this folder" (card UI-3): the new-app dialog with this folder chosen.
  const [appFrom, setAppFrom] = useState<Node | null>(null)
  // "Update an app from this folder..." (card APP-2): only when the space has an app this person may update.
  const [updateFrom, setUpdateFrom] = useState<Node | null>(null)
  const deployable = useApi(hasDeployableApps, [tenant.id])
  // Items that take web apps to the trash wait for the person's answer (card UI-3).
  const [trashAsk, setTrashAsk] = useState<{ nodes: Node[]; apps: Node[] } | null>(null)
  const uploads = useUploads()

  const state = useApi(() => openFolder(folderId), [folderId])
  const loadedId = state.data?.folder?.id
  const children = usePagedApi(
    (cursor) => (loadedId ? listChildren(loadedId, cursor) : Promise.resolve({ items: [] as Node[], next_cursor: null })),
    [loadedId],
  )
  const reload = () => {
    state.reload()
    children.reload()
  }
  useUploadsDone(reload)
  const folderUpload = useFolderUpload(reload)

  // While another folder loads, the page must not keep the toolbar of the one before: an upload
  // started then would land in the wrong folder.
  const stale = state.data !== undefined && (folderId ? state.data.folder?.id !== folderId : Boolean(state.data.folder?.parent_id))

  // The error of this folder; one of the folder before waits for the answer of this one.
  const failure = state.error instanceof FolderError && state.error.folderId === folderId ? state.error : undefined

  const items = children.data?.items ?? []
  const selected = items.find((n) => n.id === selectedId) ?? null
  const checkedNodes = items.filter((n) => checked.has(n.id))

  /**
   * Whether the person may make an app in `n` (createApp): edit on the folder, and in a space
   * where they are a guest, the sharing rule that lets guests make apps and databases.
   */
  function canCreateApp(n: Node): boolean {
    if (n.kind !== 'folder' || (n.my_role !== 'edit' && n.my_role !== 'manage')) return false
    return role !== 'guest' || Boolean(tenant.policy.guests_create_resources)
  }

  /** Whether a folder's menus offer "Update an app from this folder..." (card APP-2). */
  function canUpdateApp(n: Node): boolean {
    return n.kind === 'folder' && deployable.data === true
  }

  function select(node: Node | null, nextPanel?: string) {
    const next = new URLSearchParams(params)
    if (node) next.set('node', node.id)
    else next.delete('node')
    if (nextPanel) next.set('panel', nextPanel)
    else next.delete('panel')
    setParams(next, { replace: true })
  }

  // What the page shows now, for uploads that the server answers after a while (`askAgain`).
  const here = useRef<{ folderId?: string; asking: boolean }>({ asking: false })
  useEffect(() => {
    here.current = { folderId: state.data?.folder?.id, asking: pending !== null }
  })
  useEffect(() => () => {
    here.current = { asking: false }
  }, [])

  /**
   * Starts uploads into `folder`; asks once when names are already there (copy.md 3.2).
   * `siblings` can be a moment old (the list reloads after an upload), so the plan never trusts
   * it alone: a file that looks new goes with `on_conflict: fail`, and a `name_taken` answer
   * brings it back to the dialog (`askAgain`). `again` is set for such files.
   */
  async function startUploads(files: File[], folder: Node, siblings: Node[], again = false) {
    setError(undefined)
    const existing = new Map(siblings.filter((n) => n.kind === 'file').map((n) => [nameKey(n.name), n]))
    const taken = [...new Set(files.map((f) => existing.get(nameKey(f.name))).filter((n): n is Node => n !== undefined))]
    if (taken.length) {
      // The new version starts from the head the server has now, not from the list on the screen.
      const fresh = await Promise.all(taken.map(refreshNode))
      taken.forEach((old, i) => existing.set(nameKey(old.name), fresh[i]))
      setPending({ files, folder, existing, again })
      return
    }
    uploads.add(plansFor(files, folder, existing, 'keep', again), folder.tenant_id, folderLabel(folder))
  }

  /**
   * The server answered `name_taken` for `files`: their names were taken after the page read its
   * list (for example by the upload just before, while the list reloaded). Read the names again
   * and ask, so that no upload replaces or renames a file without the person's answer. Returns
   * `false` when the page cannot ask now: it shows another folder or another question.
   */
  function askAgain(files: File[], folder: Node): boolean {
    if (here.current.folderId !== folder.id || here.current.asking) return false
    here.current = { ...here.current, asking: true }
    void (async () => {
      try {
        await startUploads(files, folder, await findFilesByName(folder, files.map((f) => f.name)), true)
      } catch (err) {
        setError(err)
      }
    })()
    return true
  }

  function plansFor(
    files: File[],
    folder: Node,
    existing: Map<string, Node>,
    choice: ConflictChoice,
    again = false,
  ): UploadPlan[] {
    const plans: UploadPlan[] = []
    // One callback for the batch, so the queue gives its files back together, in one question.
    const onNameTaken = (taken: File[]) => askAgain(taken, folder)
    for (const file of files) {
      const old = existing.get(nameKey(file.name))
      if (old && choice === 'skip') continue
      if (old && choice === 'version') {
        // An explicit new version never joins the version before (C-8).
        plans.push({ file, target: newVersionTarget(old) })
      } else if (old || again) {
        // "Keep both", or a name that is still taken by something that is not a file (a folder).
        plans.push({ file, target: { target: 'new_file', parent_id: folder.id, name: file.name, on_conflict: 'rename' } })
      } else {
        plans.push({
          file,
          target: { target: 'new_file', parent_id: folder.id, name: file.name, on_conflict: 'fail' },
          onNameTaken,
        })
      }
    }
    return plans
  }

  /** The name of a folder as it is stored; the upload queue shows it. */
  function folderLabel(folder: Node): string {
    return folder.parent_id ? folder.name : t('shell.nav.files')
  }

  function onUpload(e: ChangeEvent<HTMLInputElement>) {
    const files = Array.from(e.target.files ?? [])
    e.target.value = ''
    const folder = state.data?.folder
    if (!files.length || !folder || stale) return
    // A click on a folder changes the address at once, but this page renders the new folder a
    // moment later. Files picked in that moment wait for the folder of the address.
    if (addressFolderChanged(folder)) {
      waiting.current = files
      return
    }
    void startUploads(files, folder, items)
  }

  // Files that waited for the folder of the address start when its children are on the screen.
  const waiting = useRef<File[] | null>(null)
  useEffect(() => {
    const folder = state.data?.folder
    if (!waiting.current || stale || !folder || !children.data || children.loading) return
    if (addressFolderChanged(folder)) return
    const files = waiting.current
    waiting.current = null
    void startUploads(files, folder, children.data.items)
  })

  /** A folder from the folder picker (`webkitdirectory`): its files with their paths. */
  function onUploadFolder(e: ChangeEvent<HTMLInputElement>) {
    let entries: ReturnType<typeof entriesFromPicker>
    try {
      entries = entriesFromPicker(e.target.files ?? [])
    } catch (err) {
      // Too deep or too many files: said before anything is written.
      folderUpload.fail(err)
      return
    } finally {
      e.target.value = ''
    }
    const folder = state.data?.folder
    if (!entries.length || !folder || stale || addressFolderChanged(folder)) return
    void folderUpload.start(entries, [], folder, folderLabel(folder))
  }

  async function onDropInto(e: DragEvent, target: Node) {
    e.preventDefault()
    e.stopPropagation()
    setDropTarget(null)
    // A dropped folder: the entries must be taken before the first await (card UI-APPS).
    const tree = dropEntries(e.dataTransfer)
    if (tree) {
      // One folder upload at a time: `null` while another one runs (the page says so).
      const signal = folderUpload.reading()
      if (!signal) return
      try {
        const { files, emptyDirs } = await entriesFromDrop(tree, signal)
        await folderUpload.start(files, emptyDirs, target, folderLabel(target), signal)
      } catch (err) {
        folderUpload.fail(err, signal)
      }
      return
    }
    const files = Array.from(e.dataTransfer.files ?? [])
    if (!files.length) return
    if (target.id === state.data?.folder?.id) {
      await startUploads(files, target, items)
    } else {
      // A folder row: its children decide the conflicts.
      try {
        const page = await listChildren(target.id, undefined, 'file')
        await startUploads(files, target, page.items)
      } catch (err) {
        setError(err)
      }
    }
  }

  /**
   * Moves `nodes` to the trash. When web apps go along (an app, or a folder that holds one), it
   * asks first and says what happens to them (card UI-3); other items go at once, with Undo.
   */
  async function askTrash(nodes: Node[]) {
    setError(undefined)
    let apps: Node[]
    try {
      apps = await appsIn(nodes)
    } catch (err) {
      // Not known whether apps go along: nothing moves, the error says to try again.
      setError(err)
      return
    }
    if (apps.length) setTrashAsk({ nodes, apps })
    else await trash(nodes)
  }

  async function trash(nodes: Node[]) {
    setError(undefined)
    try {
      const { done, undo } = await trashNodes(nodes)
      setChecked(new Set())
      if (nodes.some((n) => n.id === selectedId)) select(null)
      reload()
      focusPageHeading()
      // The toasts name the kind of the items: "Moved 3 files to the trash." (card ET-KIND).
      const itemKind = itemKindOf(done)
      toast(done.length === 1 ? t('files.trashed.one', { name: shownName(done[0].name) }) : t('files.trashed', { n: done.length, itemKind }), {
        undo: async () => {
          await undo()
          reload()
          return done.length === 1 ? t('files.restored.one', { name: shownName(done[0].name) }) : t('files.restored', { n: done.length, itemKind })
        },
      })
    } catch (err) {
      setError(err)
      reload()
    }
  }

  async function move(nodes: Node[], target: Node) {
    const { done, undo } = await moveNodes(nodes, target)
    setChecked(new Set())
    if (nodes.some((n) => n.id === selectedId)) select(null)
    reload()
    focusPageHeading()
    const folder = shownName(folderLabel(target))
    const itemKind = itemKindOf(done)
    toast(done.length === 1 ? t('files.moved.one', { name: shownName(done[0].name), folder }) : t('files.moved', { n: done.length, folder, itemKind }), {
      undo: async () => {
        await undo()
        reload()
        return done.length === 1 ? t('files.movedBack.one', { name: shownName(done[0].name) }) : t('files.movedBack', { n: done.length, itemKind })
      },
    })
  }

  function toggle(id: string, on: boolean) {
    setChecked((s) => {
      const next = new Set(s)
      if (on) next.add(id)
      else next.delete(id)
      return next
    })
  }

  return (
    <SplitView
      asideLabel={t('files.details')}
      onCloseAside={() => select(null)}
      aside={
        selected && !stale ? (
          panel === 'versions' && selected.kind === 'file' ? (
            <VersionsPanel node={selected} onClose={() => select(selected)} onClosePanel={() => select(null)} onRestored={reload} />
          ) : (
            <NodeDetails
              key={selected.id}
              node={selected}
              onChanged={reload}
              onTrash={() => askTrash([selected])}
              onCreateApp={canCreateApp(selected) ? () => setAppFrom(selected) : undefined}
              onUpdateApp={canUpdateApp(selected) ? () => setUpdateFrom(selected) : undefined}
              onMove={() => setMoving([selected])}
              onShowVersions={() => select(selected, 'versions')}
              onClose={() => select(null)}
              inPanel
            />
          )
        ) : undefined
      }
    >
      {failure && !(failure.cause instanceof RuumApiError && failure.cause.status === 404 && (folderId || listed === false)) ? (
        <FolderFailed folderId={folderId} failure={failure} before={state.data?.ancestors ?? []} beforeItems={items} onRetry={reload} />
      ) : !failure && (stale || state.error) ? (
        <Loading label={t('files.loadingItems')} />
      ) : failure ? (
        // A folder of a share email: a share to the person's email may need a bind check first.
        <EmailShareCheck nodeId={folderId ?? tenant.id} tenantId={tenant.id} onRetry={state.reload} loading={state.loading} />
      ) : (
        <Loaded state={state}>
          {({ folder, ancestors }) => {
            if (!folder) return <GuestHome tenantId={tenant.id} spaceName={tenant.name} personal={tenant.kind === 'personal'} />
            const canEdit = folder.my_role === 'edit' || folder.my_role === 'manage'
            const isRoot = !folder.parent_id
            const dropProps = canEdit
              ? {
                  onDragOver: (e: DragEvent) => {
                    if (!e.dataTransfer.types.includes('Files')) return
                    e.preventDefault()
                    setDropTarget(folder.id)
                  },
                  onDragLeave: (e: DragEvent) => {
                    if (!e.currentTarget.contains(e.relatedTarget as globalThis.Node | null)) setDropTarget(null)
                  },
                  onDrop: (e: DragEvent) => void onDropInto(e, folder),
                }
              : {}
            // The folder that a drop goes to: this one, or the folder row under the pointer.
            const dropRow = dropTarget && dropTarget !== folder.id ? children.data?.items.find((n) => n.id === dropTarget) : undefined
            return (
              <DropZone
                active={dropTarget === folder.id}
                hintOnly={Boolean(dropRow)}
                hint={t('files.dropHint', { folder: shownName(dropRow ? dropRow.name : folderLabel(folder)) })}
                {...dropProps}
              >
                <Breadcrumbs hidden={ancestors.length < 2}>
                  {ancestors.map((a, i) => {
                    const label = shownName(folderLabel(a))
                    return i === ancestors.length - 1 ? (
                      <CurrentCrumb key={a.id}>{label}</CurrentCrumb>
                    ) : (
                      <Crumb key={a.id}>
                        <Link to={a.parent_id ? tenantPath(tenant.id, 'files', a.id) : tenantPath(tenant.id, 'files')}>{label}</Link>
                      </Crumb>
                    )
                  })}
                </Breadcrumbs>
                <Toolbar>
                  <h1>{shownName(folderLabel(folder))}</h1>
                  {/* The one action bar of the page (rules R1, R3): nothing below repeats it. */}
                  {canEdit && (
                    <UploadMenu
                      onFiles={onUpload}
                      onFolder={onUploadFolder}
                      onNewFolder={() => setNewFolder(true)}
                      onNewProject={role !== 'guest' || tenant.policy.guests_create_resources
                        ? () => navigate(templatesPath(tenant.id, folder.id))
                        : undefined}
                    />
                  )}
                  {!canEdit && canFileInFolder(folder.my_role) && (
                    <Actions>
                      <Button variant="primary" icon="plus" onClick={() => setNewIssue(true)}>
                        {t('issues.new')}
                      </Button>
                    </Actions>
                  )}
                </Toolbar>
                {isRoot && tenant.kind === 'personal' && (
                  <WelcomeCard
                    empty={children.data?.items.length === 0}
                    onConnect={() => navigate(tenantPath(tenant.id, 'agents', 'connect'))}
                  />
                )}
                <ErrorNote error={error} />
                {folderUpload.ui}
                {checkedNodes.length > 0 && (
                  <SelectionBar label={t('files.selection')}>
                    <span>{t('files.selected', { n: checkedNodes.length, itemKind: itemKindOf(checkedNodes) })}</span>
                    {canEdit && (
                      <>
                        <Button size="sm" onClick={() => setMoving(checkedNodes)}>
                          {t('files.move')}
                        </Button>
                        <Button size="sm" onClick={() => askTrash(checkedNodes)}>
                          {t('files.toTrash')}
                        </Button>
                      </>
                    )}
                    <Button variant="link" onClick={() => setChecked(new Set())}>
                      {t('files.clearSelection')}
                    </Button>
                  </SelectionBar>
                )}
                <Loaded state={children}>
                  {({ items }) =>
                    items.length === 0 ? (
                      <EmptyFolder isRoot={isRoot} canEdit={canEdit} />
                    ) : (
                      <FileTable
                        nodes={items}
                        tenantId={tenant.id}
                        selectedId={selectedId}
                        checked={checked}
                        canEdit={canEdit}
                        dropTarget={dropTarget}
                        onToggle={toggle}
                        onToggleAll={(on) => setChecked(on ? new Set(items.map((n) => n.id)) : new Set())}
                        onSelect={(n) => select(n)}
                        onDragOverFolder={(id) => setDropTarget(id)}
                        onDropFolder={(e, n) => void onDropInto(e, n)}
                        canCreateApp={canCreateApp}
                        onCreateApp={(n) => setAppFrom(n)}
                        canUpdateApp={canUpdateApp}
                        onUpdateApp={(n) => setUpdateFrom(n)}
                        onMove={(n) => setMoving([n])}
                        onTrash={(n) => void askTrash([n])}
                      />
                    )
                  }
                </Loaded>
                <LoadMore state={children} />
                {newFolder && (
                  <NameDialog
                    open
                    title={t('files.newFolder')}
                    label={t('files.newFolder.name')}
                    initial=""
                    placeholder={t('files.newFolder.placeholder')}
                    submitLabel={t('common.create')}
                    takenKind={(name) => {
                      const taken = children.data?.items.find((n) => nameKey(n.name) === nameKey(name))
                      return taken ? itemKindOf([taken]) : undefined
                    }}
                    onClose={() => setNewFolder(false)}
                    onSubmit={async (name) => {
                      await unwrap(client.POST('/v1/nodes', { body: { parent_id: folder.id, name, kind: 'folder' } }))
                      toast(t('files.newFolder.done', { name: shownName(name) }))
                      reload()
                    }}
                  />
                )}
                {newIssue && (
                  <CreateIssueDialog
                    parentId={folder.id}
                    folderName={folderLabel(folder)}
                    folderRole={folder.my_role}
                    onClose={() => setNewIssue(false)}
                    onCreated={(issue) => navigate(issuePath(tenant.id, issue.node.id))}
                  />
                )}
                {pending && (
                  <ConflictDialog
                    names={pending.files.filter((f) => pending.existing.has(nameKey(f.name))).map((f) => f.name)}
                    onClose={() => setPending(null)}
                    onChoose={(choice) => {
                      const plans = plansFor(pending.files, pending.folder, pending.existing, choice, pending.again)
                      setPending(null)
                      if (plans.length) uploads.add(plans, pending.folder.tenant_id, folderLabel(pending.folder))
                    }}
                  />
                )}
                {moving && <MoveDialog nodes={moving} open onClose={() => setMoving(null)} onMove={(target) => move(moving, target)} />}
                {appFrom && (
                  <NewAppDialog
                    folder={appFrom}
                    onClose={() => setAppFrom(null)}
                    onCreated={() => {
                      reload()
                      // The new app can be updated from a folder now (card APP-2).
                      deployable.reload()
                    }}
                  />
                )}
                {updateFrom && <UpdateFromFolderDialog folder={updateFrom} onClose={() => setUpdateFrom(null)} />}
                {trashAsk && (
                  <ConfirmDialog
                    title={
                      trashAsk.nodes.length === 1
                        ? t('files.trashApp.title', { name: shownName(trashAsk.nodes[0].name) })
                        : t('files.trashApp.titleMany', { n: trashAsk.nodes.length, itemKind: itemKindOf(trashAsk.nodes) })
                    }
                    message={trashAppMessage(trashAsk.nodes, trashAsk.apps)}
                    confirmLabel={t('files.toTrash')}
                    onClose={() => setTrashAsk(null)}
                    onConfirm={async () => {
                      const nodes = trashAsk.nodes
                      setTrashAsk(null)
                      await trash(nodes)
                    }}
                  />
                )}
              </DropZone>
            )
          }}
        </Loaded>
      )}
    </SplitView>
  )
}

/**
 * True when the browser's address names another folder than `folder` (the router changed it, and
 * this page has not rendered it yet). Only for the browser router: in tests the address stays.
 */
function addressFolderChanged(folder: Node): boolean {
  const path = window.location.pathname
  if (!/^\/t\/[^/]+\/files/.test(path)) return false
  const id = /\/files\/([0-9a-f-]{36})/.exec(path)?.[1]
  return id ? id !== folder.id : Boolean(folder.parent_id)
}

const WELCOME_KEY = 'ruum.welcomeClosed'

function welcomeClosed(userId: string): boolean {
  try {
    return localStorage.getItem(`${WELCOME_KEY}.${userId}`) === '1'
  } catch {
    return false
  }
}

/**
 * The welcome card (copy.md 3.1, journeys J1): on the empty personal space after the first
 * sign-in, or with `?welcome=1`. It does not come back after "Hide welcome". It explains and links,
 * but has no Upload button: the action bar above has it (rule R1).
 */
function WelcomeCard(props: { empty: boolean | undefined; onConnect: () => void }) {
  const { me } = useSession()
  const [params] = useSearchParams()
  const [closed, setClosed] = useState(() => welcomeClosed(me.user.id))
  const narrow = useNarrow()
  const asked = params.get('welcome') === '1'
  if (closed || !(asked || props.empty)) return null
  const first = shownName(me.user.display_name.split(/\s+/)[0])
  function close() {
    try {
      localStorage.setItem(`${WELCOME_KEY}.${me.user.id}`, '1')
    } catch {
      // Storage can be off; the card then comes back on the next visit.
    }
    setClosed(true)
  }
  return (
    <Card aria-labelledby="welcome-title">
      <h2 id="welcome-title">{t('files.welcome.title', { name: first })}</h2>
      <ProseList>
        <li>{t(narrow ? 'files.welcome.upload.narrow' : 'files.welcome.upload')}</li>
        <li>{t('files.welcome.versions')}</li>
        <li>{t('files.welcome.agent')}</li>
      </ProseList>
      <Actions align="start">
        <Button onClick={props.onConnect}>{t('files.welcome.connect')}</Button>
        <Button variant="quiet" onClick={close}>
          {t('files.welcome.hide')}
        </Button>
      </Actions>
    </Card>
  )
}

/**
 * An empty folder (design-system 4.11, rule R3): the page is the drop target, so the empty state
 * says what to drop and names the Upload button of the action bar; it has no buttons of its own.
 */
function EmptyFolder(props: { isRoot: boolean; canEdit: boolean }) {
  // A phone cannot drag files in: there the text names only Upload (backlog P-135).
  const narrow = useNarrow()
  if (!props.canEdit) return <EmptyState icon="info" title={t('files.empty.title')} />
  return props.isRoot ? (
    <EmptyState icon="upload" title={t('files.emptyRoot.title')} text={t(narrow ? 'files.emptyRoot.text.narrow' : 'files.emptyRoot.text')} />
  ) : (
    <EmptyState icon="upload" title={t('files.empty.title')} text={t(narrow ? 'files.empty.text.narrow' : 'files.empty.text')} />
  )
}

/**
 * What happens to the web apps that go to the trash with `nodes` (card UI-3): which apps, then
 * that they stop and keep their addresses (a used address is never given to another app,
 * decision 0006: `retired_app_slugs`).
 */
function trashAppMessage(nodes: Node[], apps: Node[]): string {
  const first = apps.slice(0, 3).map((a) => shownName(a.name)).join(', ')
  const names = apps.length > 3 ? t('files.trashApp.more', { names: first, n: apps.length - 3 }) : first
  const one = nodes.length === 1 ? nodes[0] : null
  const which =
    one && isAppNode(one)
      ? t('files.trashApp.self', { app: shownName(one.name) })
      : one
        ? t('files.trashApp.folder', { folder: shownName(one.name), n: apps.length, apps: names })
        : t('files.trashApp.selection', { n: apps.length, apps: names })
  return `${which} ${t('files.trashApp.effect', { n: apps.length })}`
}

/**
 * The files page of a space whose top the person cannot see (a guest): the items shared with them
 * in this space.
 */
function GuestHome({ tenantId, spaceName, personal: isPersonal }: { tenantId: string; spaceName: string; personal: boolean }) {
  const shared = usePagedApi(listSharedWithMe, [])
  // A personal space has its owner's plain name (card ADMIN-2): the messages name the kind.
  const personal = isPersonal ? 'yes' : 'other'
  return (
    <>
      <h1>{t('files.guest.title', { space: shownName(spaceName), personal })}</h1>
      <Loaded state={shared}>
        {({ items }) => {
          const here = items.filter((s) => s.node.tenant_id === tenantId)
          return here.length === 0 ? (
            <EmptyState title={t('files.guest.none')} text={t('files.guest.text', { space: shownName(spaceName), personal })} />
          ) : (
            <>
              <Text tone="muted">{t('files.guest.text', { space: shownName(spaceName), personal })}</Text>
              <SharedTable items={here} />
            </>
          )
        }}
      </Loaded>
      <LoadMore state={shared} />
    </>
  )
}

type SortKey = 'name' | 'size' | 'changed'


/** Folders first, then by the key; names in natural order ("photo 2" before "photo 10"), in the UI's locale. */
function sortNodes(nodes: Node[], key: SortKey, dir: 1 | -1): Node[] {
  const collator = new Intl.Collator(currentIntl().locale, { numeric: true, sensitivity: 'base' })
  return [...nodes].sort((a, b) => {
    if (a.kind !== b.kind) return a.kind === 'folder' ? -1 : 1
    const by =
      key === 'size'
        ? a.size_bytes - b.size_bytes
        : key === 'changed'
          ? a.updated_at.localeCompare(b.updated_at)
          : collator.compare(a.name, b.name)
    return (by || collator.compare(a.name, b.name)) * dir
  })
}

function FileTable(props: {
  nodes: Node[]
  tenantId: string
  selectedId: string | null
  checked: Set<string>
  canEdit: boolean
  dropTarget: string | null
  onToggle: (id: string, on: boolean) => void
  onToggleAll: (on: boolean) => void
  onSelect: (n: Node) => void
  onDragOverFolder: (id: string | null) => void
  onDropFolder: (e: DragEvent, n: Node) => void
  canCreateApp: (n: Node) => boolean
  onCreateApp: (n: Node) => void
  canUpdateApp: (n: Node) => boolean
  onUpdateApp: (n: Node) => void
  onMove: (n: Node) => void
  onTrash: (n: Node) => void
}) {
  const [sort, setSort] = useState<{ key: SortKey; dir: 1 | -1 }>({ key: 'name', dir: 1 })
  // A right click on a row opens its row menu at the pointer (card UI-3).
  const [context, setContext] = useState<{ id: string; at: { x: number; y: number } } | null>(null)
  /** The row menu ("…", and a right click on the row): the actions of the details panel that fit a row. */
  const rowMenu = (n: Node): MenuItem[] => [
    { label: t('files.details'), onSelect: () => props.onSelect(n) },
    ...(props.canCreateApp(n) ? [{ label: t('files.createApp'), onSelect: () => props.onCreateApp(n) }] : []),
    ...(props.canUpdateApp(n) ? [{ label: t('files.updateApp'), onSelect: () => props.onUpdateApp(n) }] : []),
    ...(props.canEdit
      ? [
          { label: t('files.move'), onSelect: () => props.onMove(n) },
          { label: t('files.toTrash'), onSelect: () => props.onTrash(n), danger: true },
        ]
      : []),
  ]
  const nodes = sortNodes(props.nodes, sort.key, sort.dir)
  const all = props.nodes.length > 0 && props.nodes.every((n) => props.checked.has(n.id))
  const some = props.nodes.some((n) => props.checked.has(n.id))
  const header = (key: SortKey, label: string, hideNarrow?: boolean) => (
    <SortHeader
      label={label}
      hideNarrow={hideNarrow}
      sort={sort.key === key ? (sort.dir === 1 ? 'ascending' : 'descending') : 'none'}
      onSort={() => setSort((s) => (s.key === key ? { key, dir: s.dir === 1 ? -1 : 1 } : { key, dir: key === 'name' ? 1 : -1 }))}
    />
  )
  return (
    <Table caption={t('files.table.caption')}>
      <THead>
        <Tr>
          <Th scope="col" check>
            <BareCheckbox
              aria-label={t('files.selectAll')}
              checked={all}
              ref={(el) => {
                if (el) el.indeterminate = some && !all
              }}
              onChange={(e) => props.onToggleAll(e.target.checked)}
            />
          </Th>
          {header('name', t('common.name'))}
          {header('size', t('files.size'), true)}
          {header('changed', t('files.changed'), true)}
          <Th scope="col">
            <VisuallyHidden>{t('common.actions')}</VisuallyHidden>
          </Th>
        </Tr>
      </THead>
      <TBody>
        {nodes.map((n) => {
          const folderDrop =
            n.kind === 'folder' && props.canEdit
              ? {
                  onDragOver: (e: DragEvent) => {
                    if (!e.dataTransfer.types.includes('Files')) return
                    e.preventDefault()
                    e.stopPropagation()
                    props.onDragOverFolder(n.id)
                  },
                  onDrop: (e: DragEvent) => props.onDropFolder(e, n),
                }
              : {}
          return (
            <Tr
              key={n.id}
              selected={n.id === props.selectedId || props.checked.has(n.id)}
              dropTarget={props.dropTarget === n.id}
              onContextMenu={(e) => {
                e.preventDefault()
                setContext({ id: n.id, at: { x: e.clientX, y: e.clientY } })
              }}
              {...folderDrop}
            >
              <Td check>
                <BareCheckbox
                  aria-label={t('files.select.named', { name: shownName(n.name) })}
                  checked={props.checked.has(n.id)}
                  onChange={(e) => props.onToggle(n.id, e.target.checked)}
                />
              </Td>
              <Th scope="row">
                <NameCell
                  icon={<KindIcon kind={n.kind} type={n.type} name={n.name} />}
                  meta={
                    // In a narrow table the Changed and Size columns are hidden: when and who (an agent
                    // with its mark) go under the name, so the agent is visible in one look (journey J5).
                    <>
                      <span title={formatDate(n.updated_at)}>{formatWhen(n.updated_at)}</span> · <Actor pair={n.updated_by} />
                      {n.kind !== 'folder' && <> · {formatBytes(n.size_bytes)}</>}
                    </>
                  }
                >
                  {n.kind === 'folder' ? (
                    <>
                      <Link to={tenantPath(props.tenantId, 'files', n.id)}>{shownName(n.name)}</Link>
                      {n.type === 'project' && <Badge>{t('fileType.project')}</Badge>}
                    </>
                  ) : n.kind === 'typed' && n.type === 'database' ? (
                    <Link to={tenantPath(props.tenantId, 'databases', n.id)}>{shownName(n.name)}</Link>
                  ) : isAppNode(n) ? (
                    // A web app opens its own page (card UI-APPS, APP-1).
                    <Link to={tenantPath(props.tenantId, 'apps', n.id)}>{shownName(n.name)}</Link>
                  ) : isIssueNode(n) ? (
                    // An issue opens its own page (card U-4a).
                    <Link to={issuePath(props.tenantId, n.id)}>{shownName(n.name)}</Link>
                  ) : (
                    <Button variant="link" onClick={() => props.onSelect(n)}>
                      {shownName(n.name)}
                    </Button>
                  )}
                </NameCell>
              </Th>
              <Td hideNarrow numeric>
                {n.kind === 'folder' ? '-' : formatBytes(n.size_bytes)}
              </Td>
              <Td hideNarrow name>
                <span title={formatDate(n.updated_at)}>{formatWhen(n.updated_at)}</span>
                <Text as="span" tone="muted" size="sm" block>
                  <Actor pair={n.updated_by} />
                </Text>
              </Td>
              <Td actions>
                {/* On the phone "Details" is the first item of the row menu: the button would push the menu out of view. */}
                <WideOnly>
                  <Button size="sm" aria-label={t('files.details.named', { name: shownName(n.name) })} onClick={() => props.onSelect(n)}>
                    {t('files.details')}
                  </Button>
                </WideOnly>
                <Menu
                  icon="more"
                  ariaLabel={t('files.more', { name: shownName(n.name) })}
                  quiet
                  size="sm"
                  align="end"
                  items={rowMenu(n)}
                  contextAt={context?.id === n.id ? context.at : undefined}
                />
              </Td>
            </Tr>
          )
        })}
      </TBody>
    </Table>
  )
}
