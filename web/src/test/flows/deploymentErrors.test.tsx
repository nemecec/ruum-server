// A failed step of a preview (card P-142): a plain message under the step (en and et), the code,
// the hint, the server's message and the preview's ID folded under "Technical details" with a copy
// button, the hint to give them to an agent only when the person has a connected agent in this
// space, and an unknown code with the generic message and the code.
import { screen, waitFor, within } from '@testing-library/react'
import { delay, http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import type { Schemas } from '../../api/client'
import { appIds, appState } from '../../mocks/apps'
import { db, ids } from '../../mocks/db'
import { server } from '../../mocks/node'
import { renderApp, team } from '../render'

type Deployment = Schemas['AppDeployment']
type Stage = Schemas['AppDeploymentStage']

const app = `${team}/apps/${appIds.app}`
const runId = '0190a000-0000-7000-8000-000000000799'
const at = (s: number) => new Date(Date.UTC(2026, 10, 6, 9, 0, s)).toISOString()

function stage(name: Stage['name'], state: Stage['state'], start?: number, end?: number): Stage {
  return { name, state, message: null, error: null, started_at: start === undefined ? null : at(start), finished_at: end === undefined ? null : at(end) }
}

/** A node22 preview of the seed app whose build step failed with `error`. */
function serveFailedBuild(error: Schemas['AppStageError'], message: string) {
  const base = appState(appIds.app).deployments.find((d) => d.id === appIds.preview)!
  const d: Deployment = {
    ...structuredClone(base),
    id: runId,
    state: 'failed',
    check: null,
    url: null,
    created_at: at(0),
    stages: [
      stage('unpack', 'done', 0, 1),
      stage('validate', 'done', 1, 2),
      { ...stage('build', 'failed', 3, 63), message, error },
      stage('test', 'skipped'),
      stage('bindings', 'skipped'),
      stage('image', 'skipped'),
      stage('start', 'skipped'),
      stage('check', 'skipped'),
    ],
  }
  server.use(
    http.get('*/v1/apps/:app/deployments/:id', async ({ params, request }) => {
      if (params.id !== runId) return undefined
      if (new URL(request.url).searchParams.get('wait')) await delay('infinite')
      return HttpResponse.json(d)
    }),
  )
  return d
}

const busy: Schemas['AppStageError'] = { code: 'internal', hint: 'try again in a few minutes', details: { runtime_error: 'runtime_unavailable' } }

function agent(over: Partial<Schemas['Agent']>): Schemas['Agent'] {
  return {
    id: '0190a000-0000-7000-8000-0000000a9e01',
    tenant_id: ids.team,
    owner_id: ids.ada,
    name: 'Claude Code',
    description: null,
    scope: { subtree: null, max_role: 'edit', expires_at: null },
    disabled_at: null,
    disabled_reason: null,
    created_at: at(0),
    last_used_at: null,
    ...over,
  }
}

/** The failed build step, once the deployment is read (the first frame has no build step). */
async function failedStep(step = 'Building'): Promise<HTMLElement> {
  const name = await screen.findByText(step, { selector: '.ui-step-name' })
  return name.closest('li')!
}

describe('failed deployment steps (card P-142)', () => {
  it('says in Estonian that building has no resources now, with the details folded', async () => {
    db.preferences = { locale: 'et' }
    serveFailedBuild(busy, 'the builder is unavailable: no free build slot within 60 s')
    renderApp(`${app}/versions/${runId}`)
    const step = await failedStep('Ehitamine')
    expect(await within(step).findByText('Ehitamiseks pole praegu piisavalt ressursse. Proovi mõne minuti pärast uuesti.')).toBeVisible()
    expect(within(step).queryByText(/agendile/)).not.toBeInTheDocument()
    expect(within(step).queryByText(/Veakood \(anna see/)).not.toBeInTheDocument()
    // The code, the hint, the server's message and the ID wait under "Tehniline info".
    expect(within(step).getByText('Tehniline info')).toBeVisible()
    const message = within(step).getByText('the builder is unavailable: no free build slot within 60 s')
    expect(message).not.toBeVisible()
    expect(within(step).getByText('Veakood')).not.toBeVisible()
    expect(within(step).getByText('Eelvaate ID')).not.toBeVisible()
    expect(within(step).getByText(runId)).not.toBeVisible()
  })

  it('opens "Technical details" and copies the step, the error and the ID as JSON', async () => {
    serveFailedBuild(busy, 'the builder is unavailable: no free build slot within 60 s')
    const { user } = renderApp(`${app}/versions/${runId}`)
    const step = await failedStep()
    expect(await within(step).findByText("There aren't enough resources for building right now. Try again in a few minutes.")).toBeVisible()
    await user.click(within(step).getByText('Technical details'))
    expect(within(step).getByText('Error code')).toBeVisible()
    expect(within(step).getByText('internal')).toBeVisible()
    expect(within(step).getByText('Hint')).toBeVisible()
    expect(within(step).getByText('try again in a few minutes')).toBeVisible()
    expect(within(step).getByText('Preview ID')).toBeVisible()
    expect(within(step).getByText(runId)).toBeVisible()
    expect(within(step).getByText("The server's message, in English")).toBeVisible()
    expect(within(step).getByText('the builder is unavailable: no free build slot within 60 s')).toBeVisible()
    // No agent in this space: no hint to give the details to one.
    expect(within(step).queryByText(/give them to your agent/)).not.toBeInTheDocument()
    await user.click(within(step).getByRole('button', { name: 'Copy technical details' }))
    expect(within(step).getByRole('button', { name: 'Copy technical details' })).toHaveTextContent('Copied')
    expect(JSON.parse(await navigator.clipboard.readText())).toEqual({
      deployment_id: runId,
      step: 'build',
      code: 'internal',
      hint: 'try again in a few minutes',
      message: 'the builder is unavailable: no free build slot within 60 s',
      details: { runtime_error: 'runtime_unavailable' },
    })
  })

  it('tells the person to give the details to their agent only when they have a connected agent here', async () => {
    db.agents.push(agent({}))
    serveFailedBuild(busy, 'the builder is unavailable')
    const { user } = renderApp(`${app}/versions/${runId}`)
    const step = await failedStep()
    await user.click(await within(step).findByText('Technical details'))
    expect(await within(step).findByText('Copy the technical details and give them to your agent. It can read them and help fix the app.')).toBeVisible()
  })

  it('gives no agent hint for a paused agent, or for an agent of someone else', async () => {
    db.agents.push(agent({ disabled_at: at(5), disabled_reason: 'by_owner' }))
    db.agents.push(agent({ id: '0190a000-0000-7000-8000-0000000a9e02', owner_id: ids.charles }))
    let listed = false
    server.use(
      http.get('*/v1/agents', () => {
        listed = true
        return undefined
      }),
    )
    serveFailedBuild(busy, 'the builder is unavailable')
    const { user } = renderApp(`${app}/versions/${runId}`)
    const step = await failedStep()
    await user.click(await within(step).findByText('Technical details'))
    await waitFor(() => expect(listed).toBe(true))
    expect(within(step).queryByText(/give them to your agent/)).not.toBeInTheDocument()
  })

  it('gives a code it does not know the generic message with the code', async () => {
    serveFailedBuild({ code: 'brand_new_code' as Schemas['ErrorCode'], hint: null, details: {} }, 'something new')
    renderApp(`${app}/versions/${runId}`)
    const step = await failedStep()
    expect(
      await within(step).findByText(
        "This step didn't work, and Ruum has no explanation for this error yet (code brand_new_code). Try again. If it keeps happening, send the technical details to support.",
      ),
    ).toBeVisible()
  })
})
