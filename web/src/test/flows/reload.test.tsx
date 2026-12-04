// The reload notice (design 12.7, decision 42; card APP-1): a tab that sees another release of the
// web app at /version.json offers Reload, and loads the new release at the next page change, but
// not while uploads run.
import { act, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it, vi } from 'vitest'
import { browser } from '../../app/browser'
import { holdReload } from '../../app/version'
import { server } from '../../mocks/node'
import { renderApp, team } from '../render'

const notice = 'A new version of Ruum is ready.'

function liveVersion(version: string) {
  let asked = 0
  server.use(
    http.get('*/version.json', () => {
      asked += 1
      return HttpResponse.json({ version })
    }),
  )
  return () => asked
}

async function comeBack() {
  await act(async () => {
    window.dispatchEvent(new Event('focus'))
  })
}

describe('the reload notice (card APP-1)', () => {
  it('stays away while the edge serves this release, and asks nothing at the start', async () => {
    const asked = liveVersion('dev-not-this-one')
    renderApp(`${team}/files`)
    expect(await screen.findByRole('heading', { level: 1 })).toBeInTheDocument()
    expect(asked()).toBe(0)
    expect(screen.queryByText(notice)).not.toBeInTheDocument()
  })

  it('shows the notice for another release; Reload loads the page again', async () => {
    const reload = vi.spyOn(browser, 'reload').mockImplementation(() => {})
    const asked = liveVersion('a-newer-release')
    const { user } = renderApp(`${team}/files`)
    expect(await screen.findByRole('heading', { level: 1 })).toBeInTheDocument()
    await comeBack()
    await waitFor(() => expect(asked()).toBe(1))
    const banner = (await screen.findByText(notice)).closest('[role="status"]') as HTMLElement
    expect(banner).toBeInTheDocument()
    expect(reload).not.toHaveBeenCalled()
    await user.click(within(banner).getByRole('button', { name: 'Reload' }))
    expect(reload).toHaveBeenCalledTimes(1)
  })

  it('loads the new release at the next page change, but not while uploads run', async () => {
    const reload = vi.spyOn(browser, 'reload').mockImplementation(() => {})
    liveVersion('a-newer-release')
    const { router } = renderApp(`${team}/files`)
    expect(await screen.findByRole('heading', { level: 1 })).toBeInTheDocument()
    await comeBack()
    expect(await screen.findByText(notice)).toBeInTheDocument()
    // An upload holds the reload: the page changes, the tab stays.
    const release = holdReload()
    await act(() => router.navigate(`${team}/trash`))
    expect(reload).not.toHaveBeenCalled()
    release()
    await act(() => router.navigate(`${team}/apps`))
    expect(reload).toHaveBeenCalledTimes(1)
  })
})
