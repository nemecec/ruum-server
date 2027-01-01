import { useId, useRef, useState, type FormEvent } from 'react'
import { createPortal } from 'react-dom'
import { client, RuumApiError, unwrap } from '../../api/client'
import { errorText, isNameRefusal } from '../../api/errors'
import { useApi } from '../../api/useApi'
import {
  Actions,
  Badge,
  Breadcrumbs,
  Button,
  Crumb,
  CurrentCrumb,
  Dialog,
  ErrorNote,
  Field,
  FolderIcon,
  KindIcon,
  Loaded,
  Note,
  Picker,
  PickerEmpty,
  PickerFile,
  PickerItem,
  Stack,
  Text,
  TextInput,
  shownName,
} from '../../ui'
import { isNoAccess, listSharedWithMe, loadAncestors, type Node } from './api'
import { itemKindOf, t, type ItemKind } from '../../i18n'

/** A dialog with one name field, for "New folder", "Rename" and version names. */
export function NameDialog(props: {
  title: string
  label: string
  initial: string
  submitLabel: string
  open: boolean
  onClose: () => void
  onSubmit: (name: string) => Promise<unknown>
  allowEmpty?: boolean
  placeholder?: string
  /** Select the name without its extension when the dialog opens (Rename of a file). */
  selectBase?: boolean
  help?: string
  /**
   * The kind of the item that has this name in the folder, when the page knows it: a `name_taken`
   * error then says "There's already a folder called ..." (card ET-KIND).
   */
  takenKind?: (name: string) => ItemKind | undefined
}) {
  const [name, setName] = useState(props.initial)
  const [error, setError] = useState<unknown>()
  const [busy, setBusy] = useState(false)
  const field = useRef<HTMLInputElement>(null)
  const refusedId = useId()
  // The server refused the name itself: the reason stands at the field.
  const refused = isNameRefusal(error)

  async function submit(e: FormEvent) {
    e.preventDefault()
    setBusy(true)
    setError(undefined)
    try {
      await props.onSubmit(name.trim())
      props.onClose()
    } catch (err) {
      setError(err)
      if (isNameRefusal(err)) field.current?.focus()
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog title={props.title} open={props.open} onClose={props.onClose}>
      <Stack as="form" gap={4} onSubmit={submit}>
        {props.help && <Text tone="muted">{props.help}</Text>}
        <Field label={props.label} error={refused ? errorText(error) : undefined} errorId={refusedId}>
          <TextInput
            ref={field}
            required={!props.allowEmpty}
            value={name}
            placeholder={props.placeholder}
            data-select-base={props.selectBase ? '' : undefined}
            aria-invalid={refused || undefined}
            aria-describedby={refused ? refusedId : undefined}
            onChange={(e) => {
              setName(e.target.value)
              if (refused) setError(undefined)
            }}
          />
        </Field>
        <ErrorNote error={refused ? undefined : error} context={{ name: name.trim(), takenKind: props.takenKind?.(name.trim()) }} />
        <Actions>
          <Button onClick={props.onClose}>{t('common.cancel')}</Button>
          <Button type="submit" variant="primary" disabled={busy || (!props.allowEmpty && !name.trim())} busy={busy}>
            {props.submitLabel}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}

/** What the new-app picker knows about a folder: app.yaml at its top, and the apps made in it. */
export type AppFolderInfo = { hasManifest: boolean; apps: Node[] }

/** The node type of a web app (`createApp`, card UI-APPS). */
const APP_TYPE = 'webapp'

const isApp = (n: Node) => n.kind === 'typed' && n.type === APP_TYPE

function appFolderInfo(children: Node[]): AppFolderInfo {
  return { hasManifest: children.some((n) => n.kind === 'file' && n.name === 'app.yaml'), apps: children.filter(isApp) }
}

/**
 * What the new-app dialog needs to know about a folder chosen without the picker (a folder's
 * menu, card UI-3): app.yaml at its top, and the apps made in it. Reads its children.
 */
export async function readAppFolder(folder: Node): Promise<AppFolderInfo> {
  return appFolderInfo(await listChildren(folder.id, { 'Ruum-Tenant': folder.tenant_id }))
}

/** The children of a folder, all pages (at most 20); `kind` limits them to one kind. */
async function listChildren(folderId: string, header: { 'Ruum-Tenant': string }, kind?: 'folder'): Promise<Node[]> {
  const out: Node[] = []
  let cursor: string | undefined
  for (let i = 0; i < 20; i++) {
    const page = await unwrap(
      client.GET('/v1/nodes/{node_id}/children', {
        params: { path: { node_id: folderId }, query: { ...(kind ? { kind } : {}), ...(cursor ? { cursor } : {}) }, header },
      }),
    )
    out.push(...page.items)
    if (!page.next_cursor) break
    cursor = page.next_cursor
  }
  return out
}

/**
 * The badges of the folders inside `folderId` (new app): which hold app.yaml at their top, and the
 * apps made in each. Two searches inside the folder, not one read per folder. The badges only
 * help the choice; the pick itself reads the chosen folder (a failed search shows no badges).
 */
async function appMarks(folderId: string, header: { 'Ruum-Tenant': string }) {
  const manifests = new Set<string>()
  const apps = new Map<string, Node[]>()
  async function each(query: { q?: string; kind?: 'file'; type?: string }, visit: (n: Node) => void) {
    let cursor: string | undefined
    for (let i = 0; i < 5; i++) {
      const page = await unwrap(
        client.GET('/v1/search', { params: { query: { ...query, within: folderId, limit: 200, ...(cursor ? { cursor } : {}) }, header } }),
      )
      page.items.forEach((h) => visit(h.node))
      if (!page.next_cursor) break
      cursor = page.next_cursor
    }
  }
  try {
    await Promise.all([
      each({ q: 'app.yaml', kind: 'file' }, (n) => {
        if (n.name === 'app.yaml' && n.parent_id) manifests.add(n.parent_id)
      }),
      each({ type: APP_TYPE }, (n) => {
        if (isApp(n) && n.parent_id) apps.set(n.parent_id, [...(apps.get(n.parent_id) ?? []), n])
      }),
    ])
  } catch {
    // Badges are a help only.
  }
  return { manifests, apps }
}

/**
 * Browses the folders of a space and returns the chosen folder (design-system 4.12.1, rule R4). The
 * folder you are in is the first row ("Files (this folder)"); a click or Space selects a row, a
 * double click, Enter or "Open ›" opens it. The confirm button names the selected folder. It starts
 * at `startId`, or at the top. When the person cannot see a folder (a guest, or a folder shared
 * inside a tree), it shows the folders shared with them in this space instead, as the top level.
 *
 * `forApp` (New app): the files show greyed so the person sees app.yaml, folders carry the badges
 * "has app.yaml" and "App …", and a folder without app.yaml at its top cannot be picked.
 */
export function FolderPicker(props: {
  tenantId: string
  startId?: string
  /** Folders that cannot be the target (a folder can't go inside itself). */
  disabledIds?: string[]
  /** The folder the items are in now ("It's already here."). */
  currentId?: string
  onPick: (folder: Node, info: AppFolderInfo | null) => Promise<unknown> | void
  /** The confirm button, with the name of the selected folder as it is shown ("Move to “Photos”"). */
  pickLabel: (name: string) => string
  rootPickLabel?: string
  forApp?: boolean
  /** The space, for the warning on its top folder (New app). */
  spaceName?: string
}) {
  const { tenantId, forApp } = props
  // `null` is the top level of a guest: the folders shared with them in this space.
  const [folderId, setFolderId] = useState<string | undefined | null>(props.startId)
  // The selected folder; `undefined` is the folder shown (the first row).
  const [selectedId, setSelectedId] = useState<string | undefined>(undefined)
  const [focusedKey, setFocusedKey] = useState<string | undefined>(undefined)
  const [creating, setCreating] = useState(false)
  const [busy, setBusy] = useState(false)
  const header = { 'Ruum-Tenant': tenantId }
  const disabled = new Set(props.disabledIds ?? [])

  function open(id: string | null) {
    setFolderId(id)
    setSelectedId(undefined)
    setFocusedKey(undefined)
  }

  const state = useApi(async () => {
    let folder: Node
    try {
      // i18n-ignore: an internal signal, never shown
      if (folderId === null) throw new RuumApiError(404, { code: 'not_found', message: 'the shared folders' })
      folder = folderId
        ? await unwrap(client.GET('/v1/nodes/{node_id}', { params: { path: { node_id: folderId }, header } }))
        : await unwrap(client.GET('/v1/nodes/root', { params: { header } }))
    } catch (e) {
      if (!isNoAccess(e)) throw e
      // The shared folders of this space are the top level the person can see.
      const shared: Node[] = []
      let cursor: string | undefined
      for (let i = 0; i < 20; i++) {
        const page = await listSharedWithMe(cursor)
        shared.push(...page.items.map((s) => s.node).filter((n) => n.tenant_id === tenantId && n.kind === 'folder'))
        if (!page.next_cursor) break
        cursor = page.next_cursor
      }
      return { folder: null, ancestors: [] as Node[], folders: shared, files: [] as Node[], info: null, marks: null }
    }
    const [children, ancestors, marks] = await Promise.all([
      listChildren(folder.id, header, forApp ? undefined : 'folder'),
      loadAncestors(folder),
      forApp ? appMarks(folder.id, header) : Promise.resolve(null),
    ])
    return {
      folder,
      ancestors,
      folders: children.filter((n) => n.kind === 'folder'),
      files: forApp ? children.filter((n) => n.kind === 'file') : [],
      info: forApp ? appFolderInfo(children) : null,
      marks,
    }
  }, [folderId, tenantId, forApp])

  // New app: the chosen folder's own children say whether app.yaml is at its top (not the search).
  // The answer carries the folder it is for, also when it failed, so a stale answer or error of an
  // earlier selection never counts for this one (Kimi review of UX-3: the check fails closed).
  const selectedInfo = useApi(async () => {
    if (!forApp || !selectedId) return null
    try {
      return { id: selectedId, info: appFolderInfo(await listChildren(selectedId, header)), error: undefined as unknown }
    } catch (error) {
      return { id: selectedId, info: null, error }
    }
  }, [forApp, selectedId, tenantId])

  return (
    <Loaded state={state}>
      {({ folder, ancestors, folders, files, info, marks }) => {
        const label = (f: Node) => (f.parent_id ? shownName(f.name) : t('shell.nav.files'))
        const insideHere = Boolean(folder && (disabled.has(folder.id) || ancestors.some((a) => disabled.has(a.id))))
        const child = selectedId ? folders.find((f) => f.id === selectedId) : undefined
        const target: Node | null = child ?? (selectedId ? null : folder)
        const targetInfo: AppFolderInfo | null = !forApp || !target
          ? null
          : target === folder
            ? info
            : selectedInfo.data?.id === target.id
              ? selectedInfo.data.info
              : null
        const targetError = forApp && target && selectedInfo.data?.id === target.id ? selectedInfo.data.error : undefined
        // New app: no pick until the chosen folder's own children are read.
        const unchecked = Boolean(forApp && target && !targetInfo)
        const checking = unchecked && !targetError
        const reason = !target
          ? t('picker.none')
          : insideHere || disabled.has(target.id)
            ? t('picker.inside')
            : target.id === props.currentId
              ? t('picker.here')
              : null
        const noManifest = Boolean(forApp && targetInfo && !targetInfo.hasManifest)
        const canCreate = folder && (folder.my_role === 'edit' || folder.my_role === 'manage')
        const selectedKey = target?.id
        const firstKey = folder?.id ?? folders.find((f) => !disabled.has(f.id))?.id
        const keys = [folder?.id, ...folders.filter((f) => !disabled.has(f.id)).map((f) => f.id)]
        // Roving tab stop: the row that last had the focus, else the selected one, else the first.
        const tabKey = focusedKey && keys.includes(focusedKey) ? focusedKey : (selectedKey ?? firstKey)
        const badges = (i: AppFolderInfo | null) =>
          i && (i.hasManifest || i.apps.length > 0) ? (
            <>
              {i.hasManifest && <Badge tone="success">{t('picker.badge.manifest', { file: 'app.yaml' })}</Badge>}
              {i.apps.map((a) => (
                <Badge key={a.id} name>{t('picker.badge.app', { name: shownName(a.name) })}</Badge>
              ))}
            </>
          ) : undefined
        return (
          <Stack>
            <Breadcrumbs label={t('picker.path')}>
              {folder && ancestors[0]?.parent_id && (
                <Crumb>
                  <Button variant="link" onClick={() => open(null)}>
                    {t('picker.shared')}
                  </Button>
                </Crumb>
              )}
              {folder ? (
                ancestors.map((a, i) =>
                  i === ancestors.length - 1 ? (
                    <CurrentCrumb key={a.id} current="location">
                      {label(a)}
                    </CurrentCrumb>
                  ) : (
                    <Crumb key={a.id}>
                      <Button variant="link" onClick={() => open(a.id)}>
                        {label(a)}
                      </Button>
                    </Crumb>
                  ),
                )
              ) : (
                <CurrentCrumb current="location">{t('picker.shared')}</CurrentCrumb>
              )}
            </Breadcrumbs>
            <Picker label={t('picker.folders')}>
              {folder && (
                <PickerItem
                  icon={<FolderIcon />}
                  selected={target === folder}
                  tabbable={tabKey === folder.id}
                  onFocus={() => setFocusedKey(folder.id)}
                  onSelect={() => setSelectedId(undefined)}
                  badges={badges(info)}
                >
                  {(!folder.parent_id && props.rootPickLabel) || t('picker.thisFolder', { name: label(folder) })}
                </PickerItem>
              )}
              {folders.map((f) => (
                <PickerItem
                  key={f.id}
                  icon={<FolderIcon />}
                  selected={target?.id === f.id}
                  disabled={disabled.has(f.id)}
                  tabbable={tabKey === f.id}
                  onFocus={() => setFocusedKey(f.id)}
                  onSelect={() => setSelectedId(f.id)}
                  onOpen={() => open(f.id)}
                  openText={t('picker.open')}
                  openLabel={t('picker.open.named', { name: shownName(f.name) })}
                  badges={marks ? badges({ hasManifest: marks.manifests.has(f.id), apps: marks.apps.get(f.id) ?? [] }) : undefined}
                >
                  {shownName(f.name)}
                </PickerItem>
              ))}
              {files.map((f) => (
                <PickerFile key={f.id} icon={<KindIcon kind={f.kind} type={f.type} name={f.name} />}>
                  {shownName(f.name)}
                </PickerFile>
              ))}
              {folders.length === 0 && files.length === 0 && <PickerEmpty>{t('picker.empty')}</PickerEmpty>}
            </Picker>
            {noManifest && <Note tone="warning">{t('picker.noManifest')}</Note>}
            {forApp && target && !target.parent_id && targetInfo?.hasManifest && (
              <Note tone="warning">{t('apps.new.rootWarning', { space: shownName(props.spaceName ?? '') })}</Note>
            )}
            {targetError ? <ErrorNote error={targetError} onRetry={selectedInfo.reload} /> : null}
            {reason && (
              <Text tone="muted" size="sm">
                {reason}
              </Text>
            )}
            <Actions>
              {canCreate && <Button onClick={() => setCreating(true)}>{t('files.newFolder')}</Button>}
              <Button
                variant="primary"
                busy={busy || checking}
                disabled={busy || unchecked || state.loading || Boolean(reason) || noManifest}
                onClick={async () => {
                  if (!target) return
                  setBusy(true)
                  try {
                    await props.onPick(target, targetInfo)
                  } finally {
                    setBusy(false)
                  }
                }}
              >
                {target ? ((!target.parent_id && props.rootPickLabel) || props.pickLabel(label(target))) : t('picker.choose')}
              </Button>
            </Actions>
            {creating && folder && (
              <NameDialog
                open
                title={t('files.newFolder')}
                label={t('files.newFolder.name')}
                initial=""
                submitLabel={t('common.create')}
                onClose={() => setCreating(false)}
                onSubmit={async (name) => {
                  const res = await unwrap(
                    client.POST('/v1/nodes', { params: { header }, body: { parent_id: folder.id, name, kind: 'folder' } }),
                  )
                  open(res.node.id)
                }}
              />
            )}
          </Stack>
        )
      }}
    </Loaded>
  )
}

/** Move one item or several (copy.md 3.2). `onMove` does the move and shows the toast. */
export function MoveDialog(props: { nodes: Node[]; open: boolean; onClose: () => void; onMove: (target: Node) => Promise<void> }) {
  const [error, setError] = useState<unknown>()
  const { nodes } = props
  const first = nodes[0]
  const title = nodes.length === 1 ? t('move.title.one', { name: shownName(first.name) }) : t('move.title', { n: nodes.length, itemKind: itemKindOf(nodes) })
  const sameParent = nodes.every((n) => n.parent_id === first.parent_id)
  // On the phone the details panel is a modal sheet and the list under it is `inert`; the dialog
  // goes to the end of the body, so Move opened from the panel stays usable (card UX-3).
  return createPortal(
    <Dialog title={title} open={props.open} onClose={props.onClose}>
      <Stack gap={4}>
        <ErrorNote error={error} context={{ name: nodes.length === 1 ? first.name : undefined }} />
        <FolderPicker
          tenantId={first.tenant_id}
          startId={first.parent_id ?? undefined}
          disabledIds={nodes.filter((n) => n.kind === 'folder').map((n) => n.id)}
          currentId={sameParent ? (first.parent_id ?? undefined) : undefined}
          pickLabel={(name) => t('move.to', { name })}
          onPick={async (folder) => {
            setError(undefined)
            try {
              await props.onMove(folder)
              props.onClose()
            } catch (e) {
              setError(e)
            }
          }}
        />
      </Stack>
    </Dialog>,
    document.body,
  )
}
