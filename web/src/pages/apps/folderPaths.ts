// The paths of the folders that versions of an app came from (card APP-2). Its own module: a hook
// in a component file breaks React fast refresh (react-refresh/only-export-components).
import { useApi } from '../../api/useApi'
import { client, unwrap } from '../../api/client'
import { shownName } from '../../ui'
import { loadAncestors, type Node } from '../files/api'

/**
 * The paths of the source folders of `ids` ("/Projects/Garden site"), one read per folder however
 * many deployments name it (card APP-2: the version lists show where each version came from). A
 * folder that cannot be read is left out: its rows show no folder.
 */
export function useFolderPaths(ids: string[]): Map<string, string> {
  const key = [...new Set(ids)].sort().join(',')
  const paths = useApi(async () => {
    const out = new Map<string, string>()
    await Promise.all(
      (key ? key.split(',') : []).map(async (id) => {
        try {
          out.set(id, '/' + (await folderChain(id)).filter((n) => n.parent_id).map((n) => shownName(n.name)).join('/'))
        } catch {
          // No access or gone: the row shows no folder.
        }
      }),
    )
    return out
  }, [key])
  return paths.data ?? new Map()
}

/** The folder and its ancestors, from the top folder down. */
export async function folderChain(folderId: string): Promise<Node[]> {
  const folder = await unwrap(client.GET('/v1/nodes/{node_id}', { params: { path: { node_id: folderId } } }))
  return loadAncestors(folder)
}
