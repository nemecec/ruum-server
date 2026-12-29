// Flow tests for "New project from template" and template setup progress (L-2, card U-4c).
import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { db, ids } from '../../mocks/db'
import { failNextTemplateSetup, templateState } from '../../mocks/templates'
import { renderApp, team } from '../render'
import { recordRequests } from '../requests'

describe('new project from template (L-2, card U-4c)', () => {
  it('picks a template, runs setup steps to completion, and flags open role placeholders', async () => {
    const seen = recordRequests()
    const { user, router } = renderApp(`${team}/apps`)

    await user.click(await screen.findByRole('link', { name: 'New project from template' }))
    expect(await screen.findByRole('heading', { name: 'New project from template', level: 1 })).toBeInTheDocument()

    // Shows both Ruum gallery templates and team space templates.
    expect(await screen.findByRole('heading', { name: 'From Ruum', level: 2 })).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'From Analytical Engines', level: 2 })).toBeInTheDocument()
    const internalCard = screen.getByRole('region', { name: 'Internal tool' })
    await user.click(within(internalCard).getByRole('button', { name: 'Choose' }))

    // Step 2: configure project name and leave optional role placeholder empty.
    expect(await screen.findByRole('heading', { name: 'Internal tool', level: 1 })).toBeInTheDocument()
    expect(screen.getByLabelText('Who is the approver? (optional)')).toBeInTheDocument()
    await user.type(screen.getByLabelText('Project name'), 'Plant tracker')
    await user.click(screen.getByRole('button', { name: 'Create project' }))

    const post = seen.find((r) => r.method === 'POST' && r.path.includes('/instantiate'))
    expect(post?.body).toMatchObject({ name: 'Plant tracker' })

    // Setup progress page polls until done, shows open placeholder and links.
    await waitFor(() => expect(router.state.location.pathname).toMatch(/\/templates\/setups\//))
    expect(await screen.findByRole('heading', { name: 'Plant tracker is ready to try!', level: 1 }, { timeout: 5000 })).toBeInTheDocument()
    expect(screen.getByText('Everything in the template is ready.')).toBeInTheDocument()
    expect(screen.getByText('Nobody is the approver yet.')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Go to the project' })).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Open app page' })).toBeInTheDocument()
    await user.click(within(screen.getByRole('navigation', { name: 'Main' })).getByRole('link', { name: 'Files' }))
    const project = await screen.findByRole('link', { name: 'Plant tracker' })
    expect(within(project.closest('tr')!).getByText('Project folder')).toBeInTheDocument()
  })

  it('shows what a template makes, refuses a bad address, and sends two people for a placeholder', async () => {
    const seen = recordRequests()
    const { user, router } = renderApp(`${team}/templates`)

    const card = await screen.findByRole('region', { name: 'Internal tool' })
    expect(within(card).getByText('You get: 1 app and 1 database.')).toBeInTheDocument()
    await user.click(within(card).getByRole('button', { name: 'Choose' }))
    await user.type(await screen.findByLabelText('Project name'), 'Orders')

    const people = screen.getByLabelText('Who is the approver? (optional)')
    expect(screen.getByText('Can approve requests — Separate addresses with commas. You can do this later.')).toBeInTheDocument()
    await user.type(people, 'ada@example.com, not-an-address')
    expect(screen.getByText('not-an-address is not an email address.')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Create project' })).toBeDisabled()

    await user.clear(people)
    await user.type(people, 'ada@example.com, grace@example.org')
    expect(screen.queryByText(/is not an email address/)).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Create project' }))

    await waitFor(() => expect(router.state.location.pathname).toMatch(/\/templates\/setups\//))
    const post = seen.find((r) => r.method === 'POST' && r.path.includes('/instantiate'))
    expect(post?.body).toMatchObject({
      name: 'Orders',
      placeholders: {
        approver: [
          { type: 'email', email: 'ada@example.com' },
          { type: 'email', email: 'grace@example.org' },
        ],
      },
    })
  })

  it("shows only the end of the long version of a space's own template, and sends all of it", async () => {
    const version = '01979d3c-5a10-7c3e-9f42-0a1b2c3d4e5f.Zm9vYmFyYmF6cXV4Zm9vYmFyYmF6cXV4Zm9vYmFyeHl'
    expect(version).toHaveLength(80)
    templateState().templates.find((tpl) => tpl.name === 'Client project kit')!.version = version
    const seen = recordRequests()
    const { user } = renderApp(`${team}/templates`)

    const card = await screen.findByRole('region', { name: 'Client project kit' })
    expect(within(card).getByText(`…${version.slice(-8)}`)).toBeInTheDocument()
    expect(within(await screen.findByRole('region', { name: 'Internal tool' })).getByText('1.2.0')).toBeInTheDocument()
    await user.click(within(card).getByRole('button', { name: 'Choose' }))
    await user.type(await screen.findByLabelText('Project name'), 'Kit')
    await user.click(screen.getByRole('button', { name: 'Create project' }))

    expect(await screen.findByText(`From template Client project kit …${version.slice(-8)}`)).toBeInTheDocument()
    expect(document.body).not.toHaveTextContent(version)
    expect(seen.find((r) => r.method === 'POST' && r.path.includes('/instantiate'))?.body).toMatchObject({ version })
  })

  it('shows the failure state and failed step message when a setup step fails', async () => {
    failNextTemplateSetup(1, 'Database quota exceeded for this space.')
    const { user } = renderApp(`${team}/templates`)

    const card = await screen.findByRole('region', { name: 'Web app with a database and sign-in' })
    await user.click(within(card).getByRole('button', { name: 'Choose' }))
    await user.type(await screen.findByLabelText('Project name'), 'Broken project')
    await user.click(screen.getByRole('button', { name: 'Create project' }))

    expect(await screen.findByRole('heading', { name: "Setup of Broken project didn't finish", level: 1 }, { timeout: 5000 })).toBeInTheDocument()
    expect(screen.getByText('Database quota exceeded for this space.')).toBeInTheDocument()
    expect(screen.getByText("Part of the setup didn't work. What Ruum made stays in Broken project.")).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Try again' })).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Go to the project' })).toBeInTheDocument()
  })

  it('blocks a guest without guests_create_resources from creating a project', async () => {
    const guest = db.tenants.find((m) => m.tenant.id === ids.guest)!
    guest.tenant.policy = { ...guest.tenant.policy, guests_create_resources: false }
    renderApp(`/t/${ids.guest}/templates`)
    expect(
      await screen.findByText("Guests can't create projects in this space. An admin can turn this on in Sharing rules."),
    ).toBeInTheDocument()
    const chooseBtns = await screen.findAllByRole('button', { name: 'Choose' })
    for (const btn of chooseBtns) expect(btn).toBeDisabled()
  })
})
