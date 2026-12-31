import { useState } from 'react'
import { client, unwrap } from '../../api/client'
import { useApi } from '../../api/useApi'
import { usePagedApi } from '../../api/usePagedApi'
import { useTenant } from '../../app/tenant'
import { formatDate, formatWhen } from '../../components/format'
import {
  Button,
  ConfirmButton,
  ConfirmDialog,
  EmptyState,
  ErrorNote,
  KindIcon,
  Loaded,
  LoadMore,
  Menu,
  NameCell,
  PageBody,
  Table,
  TBody,
  Td,
  Text,
  Th,
  THead,
  Toolbar,
  Tr,
  shownName,
  useToast,
  VisuallyHidden,
} from '../../ui'
import { itemKindOf, t } from '../../i18n'

/** The trash: restore items, delete them for good, or empty the trash (copy.md 3.7). */
export function TrashPage() {
  const { isAdmin, tenant } = useTenant()
  const { toast } = useToast()
  const [error, setError] = useState<unknown>()
  const trash = usePagedApi((cursor) => unwrap(client.GET('/v1/trash', { params: { query: cursor ? { cursor } : {} } })), [])

  async function restore(id: string, name: string) {
    setError(undefined)
    try {
      const res = await unwrap(
        client.POST('/v1/nodes/{node_id}/restore', { params: { path: { node_id: id } }, body: { on_conflict: 'rename' } }),
      )
      let folder: string | null = null
      if (res.node.parent_id) {
        try {
          const parent = await unwrap(client.GET('/v1/nodes/{node_id}', { params: { path: { node_id: res.node.parent_id } } }))
          folder = parent.parent_id ? shownName(parent.name) : t('shell.nav.files')
        } catch {
          // The folder name is only for the toast.
        }
      }
      const hasFolder = folder ? 'yes' : 'no'
      toast(
        res.node.name === name
          ? t('trash.restored', { name: shownName(name), folder: folder ?? '', hasFolder })
          : t('trash.restored.renamed', { name: shownName(name), folder: folder ?? '', hasFolder, newName: shownName(res.node.name) }),
      )
      trash.reload()
    } catch (e) {
      setError(e)
    }
  }

  const n = trash.data?.items.length ?? 0
  // The kind of everything in the trash, when the page holds all of it (card ET-KIND).
  const itemKind = trash.data && !trash.data.nextCursor ? itemKindOf(trash.data.items) : 'other'
  // The days of the plan, when the person may read the limits (guests may not).
  const limits = useApi(
    () => unwrap(client.GET('/v1/tenants/{tenant_id}/limits', { params: { path: { tenant_id: tenant.id } } })).catch(() => null),
    [tenant.id],
  )
  const days = limits.data?.limits.trash_days ?? null
  const [purging, setPurging] = useState<{ id: string; name: string } | null>(null)
  return (
    <PageBody>
      <Toolbar>
        <h1>{t('shell.nav.trash')}</h1>
        {n > 0 && (
          <ConfirmButton
            label={t('trash.empty')}
            title={trash.data?.nextCursor ? t('trash.empty.titleAll') : t('trash.empty.title', { n, itemKind })}
            message={t('trash.empty.message')}
            confirmLabel={trash.data?.nextCursor ? t('trash.empty.confirmAll') : t('trash.empty.confirm', { n, itemKind })}
            danger
            onConfirm={async () => {
              const res = await unwrap(client.POST('/v1/trash/empty'))
              // The count of the server names the same items only when it is the count on the page.
              toast(t('trash.emptied', { n: res.purged, itemKind: res.purged === n ? itemKind : 'other' }))
              trash.reload()
            }}
          />
        )}
      </Toolbar>
      <Text tone="muted">
        {t('trash.intro', { hasDays: days ? 'yes' : 'no', days: days ?? 0 })}
        {isAdmin ? ` ${t('trash.intro.admin')}` : ''}
      </Text>
      <ErrorNote error={error} />
      <Loaded state={trash}>
        {({ items }) =>
          items.length === 0 ? (
            <EmptyState title={t('trash.none.title')} text={t('trash.none.text')} />
          ) : (
            <Table caption={t('trash.caption')}>
              <THead>
                <Tr>
                  <Th scope="col">{t('common.name')}</Th>
                  <Th scope="col" hideNarrow>
                    {t('trash.when')}
                  </Th>
                  <Th scope="col">
                    <VisuallyHidden>{t('common.actions')}</VisuallyHidden>
                  </Th>
                </Tr>
              </THead>
              <TBody>
                {items.map((node) => (
                  <Tr key={node.id}>
                    <Th scope="row">
                      <NameCell
                        icon={<KindIcon kind={node.kind} type={node.type} name={node.name} />}
                        meta={<span title={formatDate(node.trashed_at)}>{formatWhen(node.trashed_at)}</span>}
                      >
                        {shownName(node.name)}
                      </NameCell>
                    </Th>
                    <Td hideNarrow>
                      <span title={formatDate(node.trashed_at)}>{formatWhen(node.trashed_at)}</span>
                    </Td>
                    <Td actions>
                      <Button size="sm" aria-label={t('trash.restore.named', { name: shownName(node.name) })} onClick={() => restore(node.id, node.name)}>
                        {t('trash.restore')}
                      </Button>
                      <Menu
                        icon="more"
                        ariaLabel={t('trash.more', { name: shownName(node.name) })}
                        quiet
                        align="end"
                        items={[{ label: t('trash.purge'), danger: true, onSelect: () => setPurging({ id: node.id, name: node.name }) }]}
                      />
                    </Td>
                  </Tr>
                ))}
              </TBody>
            </Table>
          )
        }
      </Loaded>
      <LoadMore state={trash} />
      {purging && (
        <ConfirmDialog
          title={t('trash.purge.title', { name: shownName(purging.name) })}
          message={t('trash.purge.message')}
          confirmLabel={t('trash.purge')}
          danger
          onClose={() => setPurging(null)}
          onConfirm={async () => {
            await unwrap(client.DELETE('/v1/nodes/{node_id}', { params: { path: { node_id: purging.id } } }))
            toast(t('trash.purged', { name: shownName(purging.name) }))
            trash.reload()
          }}
        />
      )}
    </PageBody>
  )
}
