// What a person sees after the automatic rollback looked at a publish, the setting for it, and the
// words for always-on apps (cards U-W3C and T-793).
import { screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { appIds, appState } from '../../mocks/apps'
import { mockIssue } from '../../mocks/issues'
import { mockRelease, releaseIds } from '../../mocks/release'
import { server } from '../../mocks/node'
import { skippedVersions } from '../../pages/apps/ReleaseNote'
import { dialog, renderApp, team } from '../render'
import { recordRequests } from '../requests'

const app = `${team}/apps/${appIds.app}`
const overview = () => screen.findByRole('heading', { name: 'Garden planner', level: 1 })
const banner = (name: string | RegExp) => screen.findByRole('region', { name })
/** The Overview is complete, with the look for issues. */
const settled = async () => {
  await overview()
  await screen.findByRole('link', { name: 'Issues (2)' })
}

describe('the banner of the automatic rollback (card U-W3C)', () => {
  it('shows nothing new for an app that nothing happened to, and while Ruum still watches', async () => {
    const first = renderApp(app)
    await overview()
    expect(screen.queryByRole('link', { name: 'See versions' })).not.toBeInTheDocument()
    first.unmount()
    mockRelease('suggested', { state: 'watching', signal: null, target_deployment_id: null, issue_id: null })
    renderApp(app)
    await overview()
    expect(screen.queryByRole('link', { name: 'See versions' })).not.toBeInTheDocument()
    expect(screen.queryByText(/has problems/)).not.toBeInTheDocument()
  })

  it('says that Ruum went back, why, and which version it skipped', async () => {
    // Less than an hour ago: an older time reads "yesterday at ..." when the test runs after midnight.
    mockRelease('rolled_back', { at: new Date(Date.now() - 20 * 60_000).toISOString() })
    const { user } = renderApp(app)
    const b = await banner('Ruum went back to version 2 (20 minutes ago).')
    expect(within(b).getByText('Errors went up after version 4 went live.')).toBeInTheDocument()
    expect(within(b).getByText('Version 2 is live again, as version 5.')).toBeInTheDocument()
    expect(within(b).getByText("Version 3 was skipped. Ruum goes back only to a version that it knows works.")).toBeInTheDocument()
    expect(await within(b).findByRole('link', { name: 'See the issue' })).toHaveAttribute('href', `${team}/issues/${releaseIds.issue}`)
    // The live version names Ruum, not the app, as the one who published it.
    expect(screen.getByText('went back by Ruum')).toBeInTheDocument()
    // The version that Ruum took back can go live again, through the usual dialog.
    await user.click(within(b).getByRole('button', { name: 'Publish version 4 again' }))
    expect(await dialog('Go back to Version 4?')).toBeInTheDocument()
  })

  it('names the versions in the list: taken back, and went back by Ruum', async () => {
    mockRelease('rolled_back')
    renderApp(`${app}/versions`)
    expect(await screen.findByText('Taken back')).toBeInTheDocument()
    expect(screen.getAllByText('went back by Ruum')).toHaveLength(1)
  })

  it('suggests to go back, goes back with the normal rollback, and keeps the focus on the page', async () => {
    mockRelease('suggested')
    const seen = recordRequests()
    const { user } = renderApp(app)
    const b = await banner('Version 4 has problems.')
    expect(within(b).getByText("Ruum left it live, because it can't tell if the version is broken for everyone.")).toBeInTheDocument()
    expect(within(b).getByText("Going back skips version 3. Ruum offers only a version that it knows works.")).toBeInTheDocument()
    await user.click(within(b).getByRole('button', { name: 'Go back to version 2' }))
    const d = await dialog('Go back to Version 2?')
    expect(await within(d).findByText('Version 2 becomes live again as a new version. Version 4 stays in Versions; you can publish it again later.')).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Go back' }))
    expect(await screen.findByText('Version 2 is live again.')).toBeInTheDocument()
    const sent = seen.find((r) => r.method === 'POST' && r.path.endsWith(`/deployments/${appIds.live2}/publish`))!
    expect(sent.body).toMatchObject({ force: false })
    // Another version is live: the banner is gone, and the shell keeps the focus on the page (keepFocus.ts).
    await waitFor(() => expect(screen.queryByText('Version 4 has problems.')).not.toBeInTheDocument())
    await waitFor(() => expect(screen.getByRole('main')).toContainElement(document.activeElement as HTMLElement))
  })

  it('gives the focus back to the button when the person cancels', async () => {
    mockRelease('suggested')
    const { user } = renderApp(app)
    const button = await screen.findByRole('button', { name: 'Go back to version 2' })
    button.focus()
    await user.keyboard('{Enter}')
    const d = await dialog('Go back to Version 2?')
    await user.click(within(d).getByRole('button', { name: 'Cancel' }))
    expect(button).toHaveFocus()
  })

  it('ends a suggestion when its issue is closed, and keeps it when the issue cannot be read', async () => {
    mockRelease('suggested')
    mockIssue(releaseIds.issue).content.status = 'closed'
    const seen = recordRequests()
    const first = renderApp(app)
    await settled()
    await waitFor(() => expect(seen.some((r) => r.path.startsWith(`/v1/issues/${releaseIds.issue}`))).toBe(true))
    await new Promise((r) => setTimeout(r, 50))
    expect(screen.queryByText('Version 4 has problems.')).not.toBeInTheDocument()
    first.unmount()
    server.use(http.get('*/v1/issues/:id', () => HttpResponse.json({ error: { code: 'not_found', message: 'x' } }, { status: 404 })))
    renderApp(app)
    const b = await banner('Version 4 has problems.')
    expect(within(b).queryByRole('link', { name: 'See the issue' })).not.toBeInTheDocument()
  })

  it('says that tables may have changed, and asks a second time before it goes back', async () => {
    mockRelease('migration_blocked')
    const { user } = renderApp(app)
    const b = await banner('Version 4 has problems.')
    expect(within(b).getByText("Ruum didn't go back by itself, because tables may have changed since the earlier version. Ruum never undoes table changes.")).toBeInTheDocument()
    await user.click(within(b).getByRole('button', { name: 'Go back to version 2' }))
    const d = await dialog('Go back to Version 2?')
    expect(await within(d).findByText(/^Tables changed since that version\./)).toBeInTheDocument()
    await user.click(within(d).getByRole('button', { name: 'Go back anyway' }))
    expect(await screen.findByText('Version 2 is live again.')).toBeInTheDocument()
  })

  it('says it about the tables also when the server asks for no second yes, and sends no force', async () => {
    // A migration that somebody ran directly, an in-place restore, or a history that the server cannot
    // prove: no deployment applied a migration, so `force_required` is false.
    mockRelease('migration_blocked')
    appState(appIds.app).deployments.find((d) => d.id === releaseIds.bad)!.migrations = []
    const seen = recordRequests()
    const { user } = renderApp(app)
    const b = await banner('Version 4 has problems.')
    await user.click(within(b).getByRole('button', { name: 'Go back to version 2' }))
    const d = await dialog('Go back to Version 2?')
    expect(await within(d).findByText(/^Version 2 becomes live again as a new version\./)).toBeInTheDocument()
    expect(within(d).getByText(/tables may have changed since the earlier version/)).toBeInTheDocument()
    expect(d).toHaveAccessibleDescription(/becomes live again.*tables may have changed/)
    await user.click(within(d).getByRole('button', { name: 'Go back' }))
    expect(await screen.findByText('Version 2 is live again.')).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'POST' && r.path.endsWith(`/deployments/${appIds.live2}/publish`))!.body).toMatchObject({ force: false })
  })

  it('says nothing about the tables when Ruum only suggests to go back', async () => {
    mockRelease('suggested')
    const { user } = renderApp(app)
    await user.click(await screen.findByRole('button', { name: 'Go back to version 2' }))
    const d = await dialog('Go back to Version 2?')
    await within(d).findByText(/^Version 2 becomes live again/)
    expect(within(d).queryByText(/tables may have changed/)).not.toBeInTheDocument()
  })

  it.each(['rolled_back', 'suggested'] as const)('gives a reason that is true for a skipped version that Ruum took back itself (%s)', async (state) => {
    mockRelease(state)
    appState(appIds.app).deployments.find((d) => d.id === releaseIds.skipped)!.state = 'rolled_back'
    renderApp(app)
    const b = await banner(state === 'suggested' ? 'Version 4 has problems.' : /^Ruum went back to version 2/)
    expect(within(b).getByText(/skip.* version that it knows works\.$/)).toBeInTheDocument()
    expect(within(b).queryByText(/can't tell if (it|they) works?/)).not.toBeInTheDocument()
  })

  it('offers no version when none is known to work', async () => {
    mockRelease('rollback_blocked')
    renderApp(app)
    const b = await banner('Version 4 has problems.')
    expect(within(b).getByText('The app stopped by itself after version 4 went live.')).toBeInTheDocument()
    expect(await within(b).findByText("Ruum left it live and didn't go back by itself. The issue says why.")).toBeInTheDocument()
    expect(within(b).getByText("Ruum can't say which earlier version works.")).toBeInTheDocument()
    expect(within(b).queryByRole('button')).not.toBeInTheDocument()
    expect(within(b).getByRole('link', { name: 'See versions' })).toHaveAttribute('href', `${app}/versions`)
  })

  it('claims no problem when Ruum could not finish its watch', async () => {
    mockRelease('rollback_blocked', { signal: null })
    renderApp(app)
    const b = await banner("Ruum can't tell if version 4 works.")
    expect(within(b).queryByText(/Ruum saw a problem/)).not.toBeInTheDocument()
  })

  it('shows a state and a signal of a newer server in general words, with no button', async () => {
    mockRelease('suggested', { state: 'paused_by_ruum', signal: 'slow_answers' })
    renderApp(app)
    const b = await banner('Ruum has a message about version 4.')
    expect(within(b).getByText('Ruum saw a problem after version 4 went live.')).toBeInTheDocument()
    expect(within(b).queryByRole('button')).not.toBeInTheDocument()
  })

  it('gives no button without the right to publish, and nothing at all without edit', async () => {
    mockRelease('suggested')
    const s = appState(appIds.app)
    s.perms = { ...s.perms, publish: false, configure: false, share: false }
    const first = renderApp(app)
    const b = await banner('Version 4 has problems.')
    expect(within(b).queryByRole('button')).not.toBeInTheDocument()
    first.unmount()
    s.perms = { use: true, deploy: false, publish: false, read_telemetry: false, configure: false, share: false }
    renderApp(app)
    await overview()
    expect(screen.queryByText('Version 4 has problems.')).not.toBeInTheDocument()
  })

  it('offers no version whose files are gone', async () => {
    mockRelease('suggested')
    appState(appIds.app).deployments.find((d) => d.id === appIds.live2)!.reclaimed_at = '2026-11-06T10:00:00Z'
    renderApp(app)
    const b = await banner('Version 4 has problems.')
    expect(within(b).queryByRole('button')).not.toBeInTheDocument()
  })

  it('counts the versions between two versions', () => {
    const numbers = new Map([['a', 1], ['b', 2], ['c', 3], ['d', 4]])
    expect(skippedVersions(numbers, 'a', 'b')).toBeNull()
    expect(skippedVersions(numbers, 'a', 'c')).toEqual({ first: 2, last: 2, count: 1 })
    expect(skippedVersions(numbers, 'a', 'd')).toEqual({ first: 2, last: 3, count: 2 })
    expect(skippedVersions(numbers, null, 'd')).toBeNull()
    expect(skippedVersions(numbers, 'gone', 'd')).toBeNull()
  })
})

describe('the setting "Go back by itself" (card U-W3C)', () => {
  const card = () => screen.findByRole('region', { name: 'Go back by itself' })
  const label = 'Go back to an earlier version when errors go up after a publish'

  it('lets a person with manage turn it off, and sends only that', async () => {
    appState(appIds.app).settings.auto_rollback = { enabled: true, error_rate_factor: 2.5 }
    const seen = recordRequests()
    const { user } = renderApp(`${app}/settings`)
    const c = await card()
    expect(within(c).getByText(/errors are at least 2\.5 times higher/)).toBeInTheDocument()
    expect(within(c).getByRole('button', { name: 'Save this choice' })).toBeDisabled()
    await user.click(within(c).getByRole('checkbox', { name: label }))
    await user.click(within(c).getByRole('button', { name: 'Save this choice' }))
    expect(await screen.findByText('Saved.')).toBeInTheDocument()
    expect(seen.find((r) => r.method === 'PATCH')!.body).toEqual({ auto_rollback: { enabled: false } })
    expect(appState(appIds.app).settings.auto_rollback).toEqual({ enabled: false, error_rate_factor: 2.5 })
    await waitFor(async () => expect(within(await card()).getByRole('checkbox', { name: label })).not.toBeChecked())
  })

  it('is read only without manage', async () => {
    const s = appState(appIds.app)
    s.perms = { ...s.perms, configure: false }
    renderApp(`${app}/settings`)
    const c = await card()
    expect(within(c).getByRole('checkbox', { name: label })).toBeDisabled()
    expect(within(c).queryByRole('button')).not.toBeInTheDocument()
    expect(within(c).getByText('Only people who can manage Garden planner can change this.')).toBeInTheDocument()
  })

  it('says that a publish runs when the server cannot change it now', async () => {
    server.use(
      http.patch('*/v1/apps/:app/settings', () =>
        HttpResponse.json({ error: { code: 'conflict', message: 'another publish or rollback of this app is running' } }, { status: 409, headers: { 'Retry-After': '5' } }),
      ),
    )
    const { user } = renderApp(`${app}/settings`)
    const c = await card()
    await user.click(within(c).getByRole('checkbox', { name: label }))
    await user.click(within(c).getByRole('button', { name: 'Save this choice' }))
    expect(await within(c).findByText("A publish of this app is under way, so the setting didn't change. Try again in a minute.")).toBeInTheDocument()
    expect(within(c).getByRole('checkbox', { name: label })).not.toBeChecked()
  })
})

describe('the setting "Go back by itself", refused for a named reason', () => {
  it('says the reason that the server names, not that a publish runs', async () => {
    server.use(
      http.patch('*/v1/apps/:app/settings', () =>
        HttpResponse.json({ error: { code: 'conflict', message: 'busy', details: { reason: 'space_busy' } } }, { status: 409 }),
      ),
    )
    const { user } = renderApp(`${app}/settings`)
    const c = await screen.findByRole('region', { name: 'Go back by itself' })
    await user.click(within(c).getByRole('checkbox'))
    await user.click(within(c).getByRole('button', { name: 'Save this choice' }))
    expect(await within(c).findByText(/Another change in this space is under way/)).toBeInTheDocument()
    expect(within(c).queryByText(/A publish of this app is under way/)).not.toBeInTheDocument()
  })
})

describe('always-on apps (T-793)', () => {
  const show = async (state: 'ready' | 'degraded', reason: string, edit = true) => {
    const s = appState(appIds.app)
    s.alwaysOn = { state, reason, message: 'The English text of the server.' }
    if (!edit) s.perms = { use: true, deploy: false, publish: false, read_telemetry: false, configure: false, share: false }
    renderApp(app)
    await overview()
    expect(screen.queryByText('The English text of the server.')).not.toBeInTheDocument()
  }

  it.each([
    ['ready', 'always_on_waiting', true, 'The app should run all the time, but it may sleep now. It starts when somebody opens it.'],
    ['degraded', 'always_on_waiting', true, /other apps and previews use every place in this space/],
    ['degraded', 'always_on_backoff', true, /because it stopped several times/],
    ['ready', 'always_on_waiting', false, 'The app may sleep now. It starts when somebody opens it.'],
    ['degraded', 'always_on_backoff', false, "The app doesn't run now. Ruum starts it again by itself after a wait."],
  ] as const)('%s, %s, edit %s', async (state, reason, edit, text) => {
    await show(state, reason, edit)
    expect(await screen.findByText(text)).toBeInTheDocument()
  })

  it('says nothing for another reason', async () => {
    await show('degraded', 'error_rate_high')
    expect(screen.queryByText(/may sleep|doesn't run now/)).not.toBeInTheDocument()
  })

  it('says in the toast that the space is busy when Undo is refused', async () => {
    const { user } = renderApp(`${app}/versions`)
    await user.click(await screen.findByRole('button', { name: 'Go back to Version 1' }))
    const d = await dialog('Go back to Version 1?')
    await waitFor(() => expect(within(d).getByRole('button', { name: 'Go back' })).toBeEnabled())
    await user.click(within(d).getByRole('button', { name: 'Go back' }))
    const undo = await screen.findByRole('button', { name: 'Undo' })
    server.use(
      http.post('*/v1/apps/:app/deployments/:id/publish', () =>
        HttpResponse.json({ error: { code: 'conflict', message: 'busy', details: { reason: 'space_busy' } } }, { status: 409 }),
      ),
    )
    await user.click(undo)
    expect(await screen.findByText(/Another change in this space is under way, so nothing went live/)).toBeInTheDocument()
  })
})
