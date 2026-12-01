import { screen, waitFor, within } from '@testing-library/react'
import { http } from 'msw'
import { describe, expect, it } from 'vitest'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
import { dialog, ids, personal, renderApp } from '../render'
import { recordRequests } from '../requests'

/** A file of a picked folder: its path in `webkitRelativePath`, as the browser sets it. */
function picked(path: string, body = 'x', type = 'text/plain'): File {
  const f = new File([body], path.split('/').pop()!, { type })
  Object.defineProperty(f, 'webkitRelativePath', { value: path })
  return f
}

const site = () => [picked('site/app.yaml', 'runtime: static\n'), picked('site/index.html', '<h1>Hi</h1>'), picked('site/assets/app.css', 'h1{}')]

function child(parent: string, name: string) {
  return db.nodes.find((n) => n.parent_id === parent && n.name === name && !n.trashed_at)
}

describe('folder upload (card UI-APPS)', () => {
  it('uploads a folder with its subfolders and files from the folder picker', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    const input = screen.getByLabelText('Upload a folder')
    expect(input).toHaveAttribute('webkitdirectory')
    await user.upload(input, site())
    expect(await screen.findByText('Uploaded 3 files to site.')).toBeInTheDocument()
    // The folders are made first, parents before children, then each file goes to its folder.
    const folder = child(ids.personalRoot, 'site')!
    const assets = child(folder.id, 'assets')!
    expect(folder.kind).toBe('folder')
    expect(assets.kind).toBe('folder')
    expect(child(folder.id, 'app.yaml')?.kind).toBe('file')
    expect(child(assets.id, 'app.css')?.kind).toBe('file')
    const makes = seen.filter((r) => r.method === 'POST' && r.path === '/v1/nodes').map((r) => (r.body as { name: string }).name)
    expect(makes).toEqual(['site', 'assets'])
    expect(await screen.findByRole('link', { name: 'site' })).toBeInTheDocument()
    // The upload panel lists every file with its progress.
    expect(within(screen.getByRole('region', { name: 'Uploads' })).getAllByText('Done')).toHaveLength(3)
  })

  it('uploads the same folder again into the folders that are there, as new versions after one question', async () => {
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    await user.upload(screen.getByLabelText('Upload a folder'), site())
    await screen.findByText('Uploaded 3 files to site.')
    const folder = child(ids.personalRoot, 'site')!
    const before = db.versions.filter((v) => v.node_id === child(folder.id, 'index.html')!.id).length

    const seen = recordRequests()
    await user.upload(screen.getByLabelText('Upload a folder'), site())
    const d = await dialog('3 items are already here')
    expect(within(d).getByText('site/assets/app.css')).toBeInTheDocument()
    expect(within(d).getByRole('radio', { name: 'Save as a new version' })).toBeChecked()
    await user.click(within(d).getByRole('button', { name: 'Continue' }))
    await waitFor(() => expect(db.versions.filter((v) => v.node_id === child(folder.id, 'index.html')!.id).length).toBe(before + 1))
    // No second "site" folder and no new folders at all.
    expect(db.nodes.filter((n) => n.parent_id === ids.personalRoot && n.name.startsWith('site'))).toHaveLength(1)
    expect(seen.some((r) => r.method === 'POST' && r.path === '/v1/nodes')).toBe(false)
  })

  it('leaves out files over the plan\'s file limit, after asking', async () => {
    db.limits[ids.personal].limits.max_file_bytes = 8
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    await user.upload(screen.getByLabelText('Upload a folder'), [picked('box/small.txt', 'tiny'), picked('box/big.txt', 'far too large')])
    const d = await dialog('1 file is too large')
    expect(within(d).getByText('box/big.txt (13 B)')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Upload the other 1 file' }))
    expect(await screen.findByText('Uploaded small.txt.')).toBeInTheDocument()
    const box = child(ids.personalRoot, 'box')!
    expect(child(box.id, 'small.txt')).toBeDefined()
    expect(child(box.id, 'big.txt')).toBeUndefined()
  })

  it('does not start when the folder is larger than the free storage', async () => {
    db.limits[ids.personal].usage.storage_bytes = db.limits[ids.personal].limits.storage_bytes
    const seen = recordRequests()
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    await user.upload(screen.getByLabelText('Upload a folder'), site())
    const d = await dialog('Not enough room')
    expect(within(d).getByText(/This folder needs .* and your space has 0 B free\./)).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: /Upload the other/ })).not.toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Cancel' }))
    expect(seen.some((r) => r.method === 'POST')).toBe(false)
  })

  it('stops a picked folder deeper than 32 levels before it writes anything', async () => {
    const seen = recordRequests()
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    const deep = Array.from({ length: 33 }, (_, i) => `d${i}`).join('/')
    await user.upload(screen.getByLabelText('Upload a folder'), [picked(`${deep}/x.txt`)])
    expect((await screen.findAllByText('This folder has more than 32 levels of folders inside. Upload a part of it instead.')).length).toBeGreaterThan(0)
    expect(seen.some((r) => r.method === 'POST')).toBe(false)
  })

  /** Holds every folder POST until `release` (the folder being made while the person acts). */
  function holdFolders() {
    let release = () => {}
    const held = new Promise<void>((resolve) => (release = resolve))
    let started = 0
    server.use(
      http.post('*/v1/nodes', async () => {
        started++
        await held
        return undefined
      }),
    )
    return { release, started: () => started }
  }

  it('queues no file when Stop is pressed while the last folder is made (Kimi re-check)', async () => {
    const hold = holdFolders()
    const seen = recordRequests()
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    await user.upload(screen.getByLabelText('Upload a folder'), [picked('one/a.txt'), picked('one/b.txt')])
    // "one" is the only (and so the last) folder: Stop while its POST runs.
    await waitFor(() => expect(hold.started()).toBe(1))
    await user.click(await screen.findByRole('button', { name: 'Stop' }))
    hold.release()
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Stop' })).not.toBeInTheDocument())
    // The folder stays (it was made), but no file is uploaded into it.
    await waitFor(() => expect(child(ids.personalRoot, 'one')).toBeDefined())
    expect(seen.some((r) => r.method === 'POST' && r.path.startsWith('/v1/uploads'))).toBe(false)
    expect(child(child(ids.personalRoot, 'one')!.id, 'a.txt')).toBeUndefined()
    expect(screen.queryByRole('region', { name: 'Uploads' })).not.toBeInTheDocument()
  })

  it('refuses a second folder while one upload still makes its folders (Kimi re-check)', async () => {
    const hold = holdFolders()
    const seen = recordRequests()
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    await user.upload(screen.getByLabelText('Upload a folder'), [picked('first/a.txt')])
    await waitFor(() => expect(hold.started()).toBe(1))
    await user.upload(screen.getByLabelText('Upload a folder'), [picked('second/b.txt')])
    expect((await screen.findAllByText('Another folder upload is still running. Wait for it, or stop it first.')).length).toBeGreaterThan(0)
    // The first upload keeps its Stop and its progress line.
    expect(screen.getByRole('button', { name: 'Stop' })).toBeInTheDocument()
    hold.release()
    expect(await screen.findByText('Uploaded a.txt.')).toBeInTheDocument()
    const makes = seen.filter((r) => r.method === 'POST' && r.path === '/v1/nodes').map((r) => (r.body as { name: string }).name)
    expect(makes).toEqual(['first'])
    expect(child(ids.personalRoot, 'second')).toBeUndefined()
  })
})
