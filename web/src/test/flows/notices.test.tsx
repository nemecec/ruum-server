// Notices (card UX-2, rule R6 of docs/ux/design-system.md 4.13): the upload panel closes itself
// after a batch that went well, stays while uploads run or one failed, has a chevron toggle and a
// close X; one toast rule for every toast of the app.
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { useState } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { I18nProvider } from '../../i18n'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
import { UploadPanel } from '../../pages/files/uploads'
import type { UploadItem } from '../../pages/files/useUploads'
import { Button, ToastProvider, useToast, type ToastOptions } from '../../ui'
import { ids, personal, renderApp } from '../render'
import { recordRequests } from '../requests'

afterEach(() => {
  vi.useRealTimers()
})

function item(n: number, status: UploadItem['status'], folder?: string): UploadItem {
  return {
    id: `id-${n}`,
    name: `photo-${n}.jpg`,
    size: 1000,
    progress: status === 'done' ? { phase: 'completing', done: 1, total: 1 } : { phase: 'uploading', done: 500, total: 1000 },
    status,
    folder,
    ...(status === 'failed' ? { error: new Error('The network went away.') } : {}),
  }
}

const four = (status: UploadItem['status']) => [1, 2, 3, 4].map((n) => item(n, status))

/** The panel with the list in state, as the provider holds it: Clear empties it. */
function Harness(props: { items: UploadItem[]; onCancelAll?: () => void; onRetry?: (id: string) => void }) {
  const [cleared, setCleared] = useState<UploadItem[] | null>(null)
  const items = cleared === props.items ? [] : props.items
  return (
    <UploadPanel
      items={items}
      onCancel={() => {}}
      onRetry={props.onRetry ?? (() => {})}
      onCancelAll={props.onCancelAll ?? (() => {})}
      onClear={() => setCleared(props.items)}
    />
  )
}

/** Renders the panel in `locale`, first with `first` (real timers, while the catalogue loads), then with fake timers. */
async function panel(first: UploadItem[], locale = 'en', extra: Partial<Parameters<typeof Harness>[0]> = {}) {
  const view = render(
    <I18nProvider preference={locale}>
      <Harness items={first} {...extra} />
    </I18nProvider>,
  )
  await screen.findByRole('region', { name: locale === 'et' ? 'Üleslaadimised' : 'Uploads' })
  vi.useFakeTimers()
  const rerender = (items: UploadItem[]) =>
    view.rerender(
      <I18nProvider preference={locale}>
        <Harness items={items} {...extra} />
      </I18nProvider>,
    )
  return { ...view, rerender }
}

const region = () => screen.queryByRole('region', { name: /^(Uploads|Üleslaadimised)$/ })
const advance = (ms: number) => act(() => vi.advanceTimersByTime(ms))

describe('upload panel (rule R6)', () => {
  it('closes itself 5 s after all uploads succeed, and waits while the pointer is over it', async () => {
    const { rerender } = await panel(four('active'))
    const done = four('done')
    rerender(done)
    expect(within(region()!).getByRole('heading', { name: '4 uploads done' })).toBeInTheDocument()
    advance(4_900)
    expect(region()).toBeInTheDocument()
    advance(200)
    expect(region()).not.toBeInTheDocument()

    // Again, with the pointer over the panel.
    rerender(four('active'))
    rerender(done.map((i) => ({ ...i })))
    fireEvent.mouseEnter(region()!)
    advance(10_000)
    expect(region()).toBeInTheDocument()
    fireEvent.mouseLeave(region()!)
    advance(4_900)
    expect(region()).toBeInTheDocument()
    advance(200)
    expect(region()).not.toBeInTheDocument()
  })

  it('closes itself when the pointer left after the button under it went away (bug of 2026-12-04)', async () => {
    const { rerender } = await panel(four('active'))
    // The pointer rests on a row's Cancel button while the uploads run.
    const cancel = within(region()!).getAllByRole('button', { name: /^Cancel/ })[0]
    fireEvent.mouseEnter(region()!)
    fireEvent.mouseMove(cancel)
    // The uploads end: the Cancel buttons and the progress bars go, and React sends no
    // mouseleave when the pointer then moves away from the panel.
    rerender(four('done'))
    expect(within(region()!).queryAllByRole('button', { name: /^Cancel/ })).toHaveLength(0)
    // A move inside the panel still holds it.
    fireEvent.mouseMove(within(region()!).getByRole('heading', { name: '4 uploads done' }))
    advance(10_000)
    expect(region()).toBeInTheDocument()
    // A move outside it starts the 5 s.
    fireEvent.mouseMove(document.body)
    advance(4_900)
    expect(region()).toBeInTheDocument()
    advance(200)
    expect(region()).not.toBeInTheDocument()

    // Leaving the window from the panel ends the hover too.
    rerender(four('active'))
    rerender(four('done').map((i) => ({ ...i })))
    fireEvent.mouseEnter(region()!)
    advance(10_000)
    expect(region()).toBeInTheDocument()
    fireEvent.mouseOut(within(region()!).getByRole('heading', { name: '4 uploads done' }), { relatedTarget: null })
    advance(5_100)
    expect(region()).not.toBeInTheDocument()
  })

  it('waits while the focus is in it and while the tab is hidden', async () => {
    const { rerender } = await panel(four('active'))
    rerender(four('done'))
    act(() => within(region()!).getByRole('button', { name: 'Hide details' }).focus())
    advance(20_000)
    expect(region()).toBeInTheDocument()
    act(() => (document.activeElement as HTMLElement).blur())
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    advance(20_000)
    expect(region()).toBeInTheDocument()
    visibility.mockReturnValue('visible')
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    advance(5_100)
    expect(region()).not.toBeInTheDocument()
    visibility.mockRestore()
  })

  it('stays with a failed upload until the X is pressed; the row has Try again (et)', async () => {
    const onRetry = vi.fn()
    const { rerender } = await panel(four('active'), 'et', { onRetry })
    const failed = [item(1, 'done'), item(2, 'done'), item(3, 'done'), item(4, 'failed')]
    rerender(failed)
    advance(60_000)
    const p = region()!
    expect(within(p).getByRole('status')).toHaveTextContent('1 fail jäi üles laadimata')
    expect(within(p).getByRole('heading', { name: '1 fail jäi üles laadimata' })).toBeInTheDocument()
    fireEvent.click(within(p).getByRole('button', { name: 'Proovi uuesti: photo-4.jpg' }))
    expect(onRetry).toHaveBeenCalledWith('id-4')
    fireEvent.click(within(p).getByRole('button', { name: 'Sulge üleslaadimiste paneel' }))
    expect(region()).not.toBeInTheDocument()
  })

  it('has a chevron toggle with aria-expanded and no plus or minus icon', async () => {
    for (const [locale, hide, show] of [
      ['en', 'Hide details', 'Show details'],
      ['et', 'Peida üksikasjad', 'Näita üksikasju'],
    ] as const) {
      const { unmount } = await panel(four('active'), locale)
      const p = region()!
      const toggle = within(p).getByRole('button', { name: hide })
      expect(toggle).toHaveAttribute('aria-expanded', 'true')
      fireEvent.click(toggle)
      expect(within(p).getByRole('button', { name: show })).toHaveAttribute('aria-expanded', 'false')
      expect(within(p).queryByText('photo-1.jpg')).not.toBeVisible()
      const paths = Array.from(p.querySelectorAll('path')).map((x) => x.getAttribute('d'))
      expect(paths).not.toContain('M10 4v12M4 10h12')
      expect(paths).not.toContain('M4 10h12')
      unmount()
      vi.useRealTimers()
    }
  })

  it('asks before the X stops running uploads', async () => {
    const onCancelAll = vi.fn()
    await panel(four('active'), 'et', { onCancelAll })
    fireEvent.click(within(region()!).getByRole('button', { name: 'Sulge üleslaadimiste paneel' }))
    const d = screen.getByRole('dialog', { name: 'Kas katkestada kõik üleslaadimised?' })
    fireEvent.click(within(d).getByRole('button', { name: 'Jätka üleslaadimist' }))
    expect(onCancelAll).not.toHaveBeenCalled()
    expect(region()).toBeInTheDocument()
    fireEvent.click(within(region()!).getByRole('button', { name: 'Sulge üleslaadimiste paneel' }))
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Katkesta üleslaadimised' }))
    expect(onCancelAll).toHaveBeenCalledTimes(1)
  })

  it('names the folder of a folder upload in the header', async () => {
    const running = [item(1, 'done', 'minu-kaust'), item(2, 'done', 'minu-kaust'), item(3, 'active', 'minu-kaust'), item(4, 'waiting', 'minu-kaust')]
    const { unmount } = await panel(running, 'en')
    expect(within(region()!).getByRole('heading', { name: 'Uploading “minu-kaust”: 3 of 4' })).toBeInTheDocument()
    unmount()
    vi.useRealTimers()
    await panel(running, 'et')
    expect(within(region()!).getByRole('heading', { name: 'Kausta „minu-kaust“ üleslaadimine: 3/4' })).toBeInTheDocument()
  })

  it('announces the start and each quarter, not each file', async () => {
    const { rerender } = await panel([item(1, 'active'), ...[2, 3, 4, 5, 6, 7, 8].map((n) => item(n, 'waiting'))])
    const live = () => within(region()!).getByRole('status').textContent
    expect(live()).toBe('Uploading 1 of 8')
    rerender([item(1, 'done'), item(2, 'active'), ...[3, 4, 5, 6, 7, 8].map((n) => item(n, 'waiting'))])
    expect(live()).toBe('Uploading 1 of 8')
    rerender([item(1, 'done'), item(2, 'done'), item(3, 'active'), ...[4, 5, 6, 7, 8].map((n) => item(n, 'waiting'))])
    expect(live()).toBe('Uploading 3 of 8')
  })
})

describe('a finished batch', () => {
  it('gives one notice: the toast with Show, not the panel too', async () => {
    const { user, router } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    await user.upload(screen.getByLabelText('Upload files'), new File(['hello'], 'travel.txt', { type: 'text/plain' }))
    const toast = await screen.findByText('Uploaded travel.txt.')
    const live = Array.from(document.querySelectorAll('[aria-live], [role="status"], [role="alert"]'))
    // Only the innermost live regions count: the toast is inside the polite region of the toasts.
    const saying = live.filter((el) => /travel\.txt|upload done|uploads done/.test(el.textContent ?? '') && !el.querySelector('[aria-live]'))
    expect(saying).toHaveLength(1)
    expect(saying[0]).toContainElement(toast)
    // "Show" opens the folder the file went to: here the root of the personal space.
    await user.click(within(toast.closest('.ui-toast') as HTMLElement).getByRole('button', { name: 'Show' }))
    await waitFor(() => expect(router.state.location.pathname).toBe(`${personal}/files/${ids.personalRoot}`))
  })

  it('opens the folder that a folder upload made on "Show", not the folder it went into', async () => {
    const { user, router } = renderApp(`${personal}/files/${ids.documents}`)
    await screen.findByRole('button', { name: 'plan.txt' })
    const picked = ['trip/a.txt', 'trip/days/b.txt'].map((path) => {
      const f = new File(['x'], path.split('/').pop()!, { type: 'text/plain' })
      Object.defineProperty(f, 'webkitRelativePath', { value: path })
      return f
    })
    await user.upload(screen.getByLabelText('Upload a folder'), picked)
    const toast = await screen.findByText('Uploaded 2 files to trip.')
    const trip = db.nodes.find((n) => n.parent_id === ids.documents && n.name === 'trip')!
    await user.click(within(toast.closest('.ui-toast') as HTMLElement).getByRole('button', { name: 'Show' }))
    await waitFor(() => expect(router.state.location.pathname).toBe(`${personal}/files/${trip.id}`))
  })
})

describe('the upload queue (Try again, Stop uploads)', () => {
  it('tries a failed upload again: Waiting, then Done, one toast, and the panel closes itself', async () => {
    // The first create of the upload fails; the second goes through.
    let failures = 1
    let release = () => {}
    const held = new Promise<void>((resolve) => (release = resolve))
    server.use(
      http.post('*/v1/uploads', async () => {
        if (failures > 0) {
          failures--
          return HttpResponse.json({ error: { code: 'unavailable', message: 'Try again later.' } }, { status: 503 })
        }
        // The new try waits here, so the test sees the row wait first.
        await held
        return undefined
      }),
    )
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    await user.upload(screen.getByLabelText('Upload files'), new File(['hello'], 'travel.txt', { type: 'text/plain' }))
    const panel = await screen.findByRole('region', { name: 'Uploads' })
    expect(await within(panel).findByRole('heading', { name: "1 file didn't upload" })).toBeInTheDocument()
    expect(screen.queryByText('Uploaded travel.txt.')).not.toBeInTheDocument()
    await user.click(within(panel).getByRole('button', { name: 'Try again: travel.txt' }))
    expect(within(panel).queryByRole('button', { name: 'Try again: travel.txt' })).not.toBeInTheDocument()
    expect(within(panel).getByRole('heading', { name: 'Uploading 1 of 1' })).toBeInTheDocument()
    release()
    expect(await screen.findByText('Uploaded travel.txt.')).toBeInTheDocument()
    expect(within(panel).getByText('Done')).toBeInTheDocument()
    expect(screen.getAllByText('Uploaded travel.txt.')).toHaveLength(1)
    // The file is there once, and the panel closes itself 5 s after the batch went well, once the
    // pointer has left it (the "Try again" button that had the focus is gone).
    // (jsdom sends no new pointer events when the element under the pointer goes away, so the
    // pointer moves onto the heading first.)
    const heading = within(panel).getByRole('heading')
    await user.hover(heading)
    await user.unhover(heading)
    expect(db.nodes.filter((n) => n.parent_id === ids.personalRoot && n.name === 'travel.txt')).toHaveLength(1)
    await waitFor(() => expect(screen.queryByRole('region', { name: 'Uploads' })).not.toBeInTheDocument(), { timeout: 7_000 })
  }, 15_000)

  it('"Stop uploads" aborts the running upload, closes the panel, and neither asks nor toasts', async () => {
    // fresh.txt goes up, late.txt finds its name taken (the page would ask at the end of the
    // round), and slow.txt hangs until the person stops it.
    let aborted = false
    server.use(
      http.post('*/v1/uploads', async ({ request }) => {
        const body = (await request.clone().json()) as { name?: string }
        if (body.name !== 'slow.txt') return undefined
        await new Promise<void>((resolve) => {
          if (request.signal.aborted) resolve()
          request.signal.addEventListener('abort', () => resolve())
        })
        aborted = true
        return HttpResponse.json({ error: { code: 'unavailable', message: 'Gone.' } }, { status: 503 })
      }),
    )
    const seen = recordRequests()
    const { user } = renderApp(`${personal}/files`)
    await screen.findByRole('link', { name: 'Documents' })
    const notes = db.nodes.find((n) => n.id === ids.notes)!
    db.nodes.push({ ...notes, id: crypto.randomUUID(), name: 'late.txt' })
    await user.upload(screen.getByLabelText('Upload files'), [
      new File(['a'], 'fresh.txt', { type: 'text/plain' }),
      new File(['b'], 'late.txt', { type: 'text/plain' }),
      new File(['c'], 'slow.txt', { type: 'text/plain' }),
    ])
    const panel = await screen.findByRole('region', { name: 'Uploads' })
    await waitFor(() => expect(seen.some((r) => r.method === 'POST' && r.path === '/v1/uploads' && (r.body as { name?: string }).name === 'slow.txt')).toBe(true))
    await user.click(within(panel).getByRole('button', { name: 'Close uploads' }))
    await user.click(within(await screen.findByRole('dialog', { name: 'Stop all uploads?' })).getByRole('button', { name: 'Stop uploads' }))
    expect(screen.queryByRole('region', { name: 'Uploads' })).not.toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('heading', { level: 1 })).toHaveFocus())
    await waitFor(() => expect(aborted).toBe(true))
    // The page still gets the file that did go up and lists it.
    expect(await screen.findByRole('button', { name: 'fresh.txt' })).toBeInTheDocument()
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(screen.queryByText(/^Uploaded/)).not.toBeInTheDocument()
    expect(screen.queryByRole('region', { name: 'Uploads' })).not.toBeInTheDocument()
    expect(db.nodes.some((n) => n.name === 'slow.txt')).toBe(false)
  })
})

function Trigger(props: { text: string; options?: ToastOptions }) {
  const { toast } = useToast()
  return <Button onClick={() => toast(props.text, props.options)}>{'Go'}</Button>
}

async function toastWith(options?: ToastOptions) {
  render(
    <I18nProvider preference="en">
      <ToastProvider>
        <Trigger text="Saved." options={options} />
      </ToastProvider>
    </I18nProvider>,
  )
  const go = await screen.findByRole('button', { name: 'Go' })
  vi.useFakeTimers()
  fireEvent.click(go)
  return screen.getByText('Saved.').closest('.ui-toast') as HTMLElement
}

describe('toasts (rule R6)', () => {
  it('closes a success toast at 6 s', async () => {
    await toastWith()
    advance(5_900)
    expect(screen.getByText('Saved.')).toBeInTheDocument()
    advance(200)
    expect(screen.queryByText('Saved.')).not.toBeInTheDocument()
  })

  it('keeps a toast with an action 10 s', async () => {
    await toastWith({ action: { label: 'Show', run: () => {} } })
    advance(9_900)
    expect(screen.getByText('Saved.')).toBeInTheDocument()
    advance(200)
    expect(screen.queryByText('Saved.')).not.toBeInTheDocument()
  })

  it('keeps errors and warnings until they are closed; an error is assertive', async () => {
    const t = await toastWith({ error: true })
    expect(t.closest('[aria-live]')).toHaveAttribute('aria-live', 'assertive')
    advance(120_000)
    expect(screen.getByText('Saved.')).toBeInTheDocument()
    fireEvent.click(within(t).getByRole('button', { name: 'Dismiss' }))
    expect(screen.queryByText('Saved.')).not.toBeInTheDocument()
  })

  it('keeps a warning until it is closed, in the polite region', async () => {
    const t = await toastWith({ kind: 'warning' })
    expect(t.closest('[aria-live]')).toHaveAttribute('aria-live', 'polite')
    advance(120_000)
    expect(screen.getByText('Saved.')).toBeInTheDocument()
  })

  it('pauses on focus and on hover, and starts again in full', async () => {
    const t = await toastWith()
    act(() => t.focus())
    advance(30_000)
    expect(screen.getByText('Saved.')).toBeInTheDocument()
    act(() => t.blur())
    fireEvent.mouseEnter(t)
    advance(30_000)
    expect(screen.getByText('Saved.')).toBeInTheDocument()
    fireEvent.mouseLeave(t)
    advance(5_900)
    expect(screen.getByText('Saved.')).toBeInTheDocument()
    advance(200)
    expect(screen.queryByText('Saved.')).not.toBeInTheDocument()
  })

  it('pauses while the tab is hidden', async () => {
    await toastWith()
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    advance(30_000)
    expect(screen.getByText('Saved.')).toBeInTheDocument()
    visibility.mockRestore()
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    advance(6_100)
    expect(screen.queryByText('Saved.')).not.toBeInTheDocument()
  })

  it('Alt+T focuses the newest toast, and Escape closes it and gives the focus back', async () => {
    await toastWith({ kind: 'info' })
    const go = screen.getByRole('button', { name: 'Go' })
    act(() => go.focus())
    fireEvent.keyDown(document, { key: 't', code: 'KeyT', altKey: true })
    const t = screen.getByText('Saved.').closest('.ui-toast') as HTMLElement
    expect(t).toHaveFocus()
    fireEvent.keyDown(t, { key: 'Escape' })
    expect(screen.queryByText('Saved.')).not.toBeInTheDocument()
    expect(go).toHaveFocus()
  })
})
