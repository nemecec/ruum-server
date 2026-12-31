// The step progress of a preview or a version (card UX-4, docs/ux/apps/components.md 4.30, rule
// R5 of the UX review): a numbered stepper with one summary line in a status region, the running
// step marked as current, a failed step that opens with what to do, the log oldest first and
// grouped by step, the steps shown at once before the first answer, and the source folder.
import { screen, waitFor, within } from '@testing-library/react'
import { delay, http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import type { Schemas } from '../../api/client'
import { appIds, appState } from '../../mocks/apps'
import { db } from '../../mocks/db'
import { server } from '../../mocks/node'
import { renderApp, team } from '../render'

type Deployment = Schemas['AppDeployment']
type Stage = Schemas['AppDeploymentStage']

const app = `${team}/apps/${appIds.app}`
const runId = '0190a000-0000-7000-8000-000000000699'
const at = (s: number) => new Date(Date.UTC(2026, 10, 6, 9, 0, s)).toISOString()

function stage(name: Stage['name'], state: Stage['state'], start?: number, end?: number): Stage {
  return { name, state, message: null, error: null, started_at: start === undefined ? null : at(start), finished_at: end === undefined ? null : at(end) }
}

/** A deployment of the seed app with these stages; the mock serves it as it is (no step further on a read). */
function serve(stages: Stage[], state: Deployment['state']) {
  const base = appState(appIds.app).deployments.find((d) => d.id === appIds.preview)!
  const d: Deployment = { ...structuredClone(base), id: runId, state, stages, check: null, url: null, created_at: at(0) }
  server.use(
    http.get('*/v1/apps/:app/deployments/:id', async ({ params, request }) => {
      if (params.id !== runId) return undefined
      // The waiting read holds while nothing changes, as on the server.
      if (new URL(request.url).searchParams.get('wait')) await delay('infinite')
      return HttpResponse.json(d)
    }),
  )
  return d
}

function line(d: Deployment, second: number, message: string, level: Schemas['LogLevel'] = 'info'): Schemas['AppLogRecord'] {
  return { at: at(second), level, origin: 'platform', deployment_id: d.id, template: null, message, fields: {}, trace_id: null, route: null }
}

describe('deployment steps (card UX-4)', () => {
  it.each([true, false])('shows only the migration names returned for a published version (edit %s)', async (edit) => {
    const state = appState(appIds.app)
    const live = state.deployments.find((d) => d.id === appIds.live2)!
    live.migrations = [{
      binding: 'garden', database_id: appIds.site, name: 'add_beds', status: 'applied', closed_to_public: ['table public.beds'],
    }]
    state.perms.deploy = edit
    renderApp(`${app}/versions/${live.id}`)
    await screen.findByText('This version is live: people who use the app get it.')
    const result = screen.queryByText('After migration garden/add_beds, only connected apps and people with access can use: table public.beds.')
    if (edit) expect(result).toBeInTheDocument()
    else expect(result).not.toBeInTheDocument()
  })

  it('numbers the steps, marks the running one and says "Samm 3/6" in a status region', async () => {
    db.preferences = { locale: 'et' }
    serve(
      [
        stage('unpack', 'done', 0, 1),
        stage('validate', 'done', 1, 2),
        stage('build', 'running', 3),
        stage('test', 'skipped'),
        stage('bindings', 'skipped'),
        stage('image', 'pending'),
        stage('start', 'pending'),
        stage('check', 'pending'),
      ],
      'running',
    )
    renderApp(`${app}/versions/${runId}`)
    const summary = await screen.findByText('Samm 3/6: Ehitamine...')
    expect(summary).toHaveAttribute('role', 'status')
    const steps = screen.getByRole('list', { name: 'Sammud' })
    const items = within(steps).getAllByRole('listitem')
    expect(items).toHaveLength(6)
    expect(items[2]).toHaveAttribute('aria-current', 'step')
    expect(items.filter((li) => li.hasAttribute('aria-current'))).toHaveLength(1)
    expect(within(items[0]).getByRole('img', { name: 'valmis' })).toBeInTheDocument()
    expect(within(items[2]).getByRole('img', { name: 'käib' })).toBeInTheDocument()
    expect(within(items[3]).getByRole('img', { name: 'ootel' })).toBeInTheDocument()
    // The new step names (C4) and the time of each done step.
    expect(within(items[1]).getByText('app.yaml kontrollimine')).toBeInTheDocument()
    expect(within(items[0]).getByText('1 s')).toBeInTheDocument()
    expect(within(items[2]).getByText(/^käib juba /)).toBeInTheDocument()
    expect(screen.getByText('Sammud tehakse üksteise järel: iga samm algab siis, kui eelmine on valmis.')).toBeInTheDocument()
  })

  it('says that a preview waits for a free build slot of the space, without an error (card LIM-1)', async () => {
    serve(
      [
        stage('unpack', 'done', 0, 1),
        stage('validate', 'done', 1, 2),
        {
          ...stage('build', 'pending'),
          message: 'this space runs 1 build(s) at a time; this one waits for a free build slot',
          error: { code: 'workspace_limit_reached', hint: 'builds', details: { limit: 1, waiting: true } },
        },
        stage('test', 'skipped'),
        stage('bindings', 'skipped'),
        stage('image', 'pending'),
        stage('start', 'pending'),
        stage('check', 'pending'),
      ],
      'running',
    )
    renderApp(`${app}/versions/${runId}`)
    const summary = await screen.findByText('Waiting for a free build slot')
    expect(summary).toHaveAttribute('role', 'status')
    const items = within(screen.getByRole('list', { name: 'Steps' })).getAllByRole('listitem')
    expect(items[2]).toHaveAttribute('aria-current', 'step')
    expect(within(items[2]).getByText('This space builds 1 app at a time. This build starts when another one has finished.')).toBeInTheDocument()
    // Not a failure: no failure copy, no technical details.
    expect(screen.queryByText('Technical details')).not.toBeInTheDocument()
    expect(screen.queryByText(/^Failed at step/)).not.toBeInTheDocument()
  })

  it('opens a failed step with what to do, says where it failed and unfolds the log at that step', async () => {
    const d = serve(
      [
        stage('unpack', 'done', 0, 1),
        stage('validate', 'done', 1, 2),
        stage('build', 'skipped'),
        stage('test', 'skipped'),
        stage('bindings', 'done', 3, 4),
        stage('image', 'done', 5, 6),
        { ...stage('start', 'failed', 7, 9), message: 'the app exited with code 1', error: { code: 'internal', hint: null, details: {} } },
        stage('check', 'pending'),
      ],
      'failed',
    )
    appState(appIds.app).logs.set(d.id, [line(d, 1, 'unpacked 2 files'), line(d, 8, 'listening on 8080'), line(d, 9, 'the app exited with code 1', 'error')])
    renderApp(`${app}/versions/${runId}`)
    expect(await screen.findByText('Failed at step 5: Starting')).toHaveAttribute('role', 'status')
    const items = within(screen.getByRole('list', { name: 'Steps' })).getAllByRole('listitem')
    expect(within(items[4]).getByRole('img', { name: "didn't work" })).toBeInTheDocument()
    expect(
      within(items[4]).getByText("The app didn't start, or didn't answer in time. The log below shows its last lines. If they show no error, try again."),
    ).toBeInTheDocument()
    // The log is open (no "Show log" press), its lines under the step that wrote them.
    const log = screen.getByRole('region', { name: 'Log of the steps' })
    expect(within(log).getByRole('button', { name: 'Hide log' })).toHaveAttribute('aria-expanded', 'true')
    const starting = await within(log).findByRole('list', { name: '5. Starting' })
    expect(within(starting).getByText('listening on 8080')).toBeInTheDocument()
    expect(within(starting).getByText('the app exited with code 1')).toBeInTheDocument()
    // The level shows only for warnings and errors.
    expect(within(starting).getAllByText('Error')).toHaveLength(1)
    expect(within(log).getByRole('list', { name: '1. Reading files' })).toBeInTheDocument()
  })

  it('lists the log oldest first, with seconds in the times, even when the records come out of order', async () => {
    const s = appState(appIds.app)
    const preview = s.deployments.find((d) => d.id === appIds.preview)!
    const start = Date.parse(preview.stages[0].started_at!)
    const rec = (millis: number, message: string) => ({ ...line(preview, 0, message), at: new Date(start + millis).toISOString() })
    s.logs.set(preview.id, [rec(1000, 'second'), rec(1500, 'third'), rec(7, 'first')])
    const { user } = renderApp(`${app}/versions/${appIds.preview}`)
    const log = await screen.findByRole('region', { name: 'Log of the steps' })
    await user.click(within(log).getByRole('button', { name: 'Show log' }))
    await waitFor(() => expect(within(log).getByText('third')).toBeInTheDocument())
    const order = within(log)
      .getAllByText(/^(first|second|third)$/)
      .map((el) => el.textContent)
    expect(order).toEqual(['first', 'second', 'third'])
    expect(within(log).getAllByText(/^\d{1,2}:\d{2}:\d{2}( [AP]M)?$/)).toHaveLength(3)
    expect(within(log).queryByText('Info')).not.toBeInTheDocument()
  })

  it('shows the steps, all waiting, before the first answer: no blank page', async () => {
    let release = () => {}
    const held = new Promise<void>((resolve) => (release = resolve))
    server.use(
      http.get('*/v1/apps/:app/deployments/:id', async () => {
        await held
        return undefined
      }),
    )
    renderApp(`${app}/versions/${appIds.preview}`)
    const steps = await screen.findByRole('list', { name: 'Steps' })
    const items = within(steps).getAllByRole('listitem')
    expect(items.length).toBeGreaterThan(0)
    for (const li of items) expect(within(li).getByRole('img', { name: 'waiting' })).toBeInTheDocument()
    release()
    expect(await screen.findByRole('heading', { name: 'Sortable plant list', level: 1 })).toBeInTheDocument()
  })

  it('says how long a ready preview took, and names its folder on the page and on the app overview', async () => {
    const { user } = renderApp(`${app}/versions/${appIds.preview}`)
    expect(await screen.findByText('Ready to try, took 17 s')).toHaveAttribute('role', 'status')
    const items = within(screen.getByRole('list', { name: 'Steps' })).getAllByRole('listitem')
    expect(within(items[0]).getByText('2 s')).toBeInTheDocument()
    // The ready note does not repeat the state; the access rule is the address hint.
    expect(screen.getByText("Only people who can edit the app can open the preview. It doesn't use real data.")).toBeInTheDocument()
    const folder = await screen.findByRole('link', { name: '/Garden site' })
    expect(folder).toHaveAttribute('href', `${team}/files/${appIds.site}`)
    await user.click(screen.getByRole('link', { name: 'Garden planner' }))
    expect(await screen.findByRole('heading', { name: 'Garden planner', level: 1 })).toBeInTheDocument()
    // The fact "Folder" comes first; the rows of the previews name their folders too (card APP-2).
    expect((await screen.findAllByRole('link', { name: '/Garden site' }))[0]).toHaveAttribute('href', `${team}/files/${appIds.site}`)
  })

  it('renders the deployment, overview and versions pages for a person without edit, who gets no source folder', async () => {
    const state = appState(appIds.app)
    state.perms.deploy = false
    state.perms.publish = false
    state.perms.read_telemetry = false
    const { user } = renderApp(`${app}/versions/${appIds.live2}`)
    expect(await screen.findByText('This version is live: people who use the app get it.')).toBeInTheDocument()
    expect(screen.getByText('A folder')).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: '/Garden site' })).not.toBeInTheDocument()
    await user.click(screen.getByRole('link', { name: 'Garden planner' }))
    expect(await screen.findByRole('heading', { name: 'Garden planner', level: 1 })).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: '/Garden site' })).not.toBeInTheDocument()
    await user.click(screen.getByRole('link', { name: 'Versions' }))
    expect(await screen.findByRole('heading', { name: 'Live versions' })).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: '/Garden site' })).not.toBeInTheDocument()
  })
})
