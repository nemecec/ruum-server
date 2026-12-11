// Flow tests for the app Domains tab (W-5) and API keys tab (B-3a), card U-4c.
import { screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import type { Schemas } from '../../api/client'
import { appIds, appState } from '../../mocks/apps'
import { db, ids } from '../../mocks/db'
import { dialog, renderApp, team } from '../render'
import { recordRequests } from '../requests'

const app = `${team}/apps/${appIds.app}`

function setCustomDomainsApproval(on: boolean) {
  const m = db.tenants.find((x) => x.tenant.id === ids.team)!
  m.tenant.app_approval = { public_apps: false, custom_domains: on } as Schemas['AppTenantApproval']
}

function addExternalApiToLive() {
  const s = appState(appIds.app)
  const live = s.deployments.find((d) => d.id === appIds.live2)!
  live.manifest = {
    runtime: 'node22',
    apis: {
      orders: {
        visibility: 'external',
        protocol: 'http',
        audience: ['partners'],
        scopes: { 'orders.read': 'Read orders', 'orders.write': 'Create orders' },
      },
    },
  }
}

describe('app Domains tab (W-5, card U-4c)', () => {
  it('says custom domains are off for the space when not approved and hides the add form', async () => {
    setCustomDomainsApproval(false)
    renderApp(`${app}/domains`)
    expect(await screen.findByText("Ruum's team must turn this on for Analytical Engines first.")).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Add domain' })).not.toBeInTheDocument()
    expect(screen.getByText('Just the Ruum address for now.')).toBeInTheDocument()
  })

  it('adds a custom domain, displays DNS records and status, and removes it with confirmation', async () => {
    setCustomDomainsApproval(true)
    const seen = recordRequests()
    const { user } = renderApp(`${app}/domains`)
    const input = await screen.findByLabelText('Domain name')
    await user.type(input, 'Plants.Example.EE')
    await user.click(screen.getByRole('button', { name: 'Add domain' }))

    expect(await screen.findByText('Added plants.example.ee. Create the DNS records below to finish setup.')).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path.endsWith('/domains'))
    expect(post?.body).toEqual({ host: 'plants.example.ee' })

    expect(await screen.findByText('Waiting for DNS')).toBeInTheDocument()
    expect(screen.getByText('Add these DNS records at your domain provider:')).toBeInTheDocument()
    expect(screen.getByRole('textbox', { name: 'CNAME value' })).toHaveValue('edge.ruumapps.net')
    expect((screen.getByRole('textbox', { name: 'TXT value' }) as HTMLInputElement).value).toMatch(/^ruum-verify=/)

    await user.click(screen.getByRole('button', { name: 'Remove domain plants.example.ee' }))
    const d = await dialog('Remove plants.example.ee?')
    await user.click(within(d).getByRole('button', { name: 'Remove domain' }))
    expect(await screen.findByText('Removed plants.example.ee.')).toBeInTheDocument()
    await waitFor(() => expect(screen.queryByText('Waiting for DNS')).not.toBeInTheDocument())
  })

  it('hides add and remove actions when the person cannot manage the app', async () => {
    setCustomDomainsApproval(true)
    const s = appState(appIds.app)
    s.perms = { ...s.perms, configure: false }
    s.domains.push({
      id: crypto.randomUUID(),
      host: 'garden.example.ee',
      state: 'active',
      dns_records: [],
      error: null,
      created_at: '2026-11-06T09:00:00Z',
    })
    renderApp(`${app}/domains`)
    expect(await screen.findByText('garden.example.ee')).toBeInTheDocument()
    expect(screen.getByText('Active')).toBeInTheDocument()
    expect(screen.getByText('Only people who can manage Garden planner can add or remove domains.')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Add domain' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /Remove domain/ })).not.toBeInTheDocument()
  })

  it('shows friendly error when the server feature switch for custom domains is off', async () => {
    setCustomDomainsApproval(true)
    appState(appIds.app).customDomainsEnabled = false
    const { user } = renderApp(`${app}/domains`)
    await user.type(await screen.findByLabelText('Domain name'), 'shop.example.ee')
    await user.click(screen.getByRole('button', { name: 'Add domain' }))
    expect(await screen.findByText("Ruum's team must turn this on for Analytical Engines first.")).toBeInTheDocument()
  })
})

describe('app API keys tab (B-3a, card U-4c)', () => {
  it('creates an API key, shows the secret once without logging or storing it, and revokes it', async () => {
    addExternalApiToLive()
    const logSpy = vi.spyOn(console, 'log').mockImplementation(() => {})
    const infoSpy = vi.spyOn(console, 'info').mockImplementation(() => {})
    const seen = recordRequests()

    const { user } = renderApp(`${app}/api-keys`)
    expect(await screen.findByText("No API keys yet. Partners use them to call this app's API.")).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'New API key' }))
    const d = await dialog('New API key')
    await user.type(within(d).getByLabelText('Name (who uses it)'), 'Acme Billing')
    await user.click(within(d).getByRole('checkbox', { name: 'orders.write' }))
    await user.click(within(d).getByRole('button', { name: 'Create API key' }))

    const secretInput = (await within(d).findByLabelText('API key')) as HTMLInputElement
    const secret = secretInput.value
    expect(secret).toMatch(/^ruum_appkey_/)
    expect(within(d).getByText('Copy the key now. Ruum shows it only once.')).toBeInTheDocument()

    // Close the dialog: the secret must be completely gone from the DOM, storage and logs.
    await user.click(within(d).getByRole('button', { name: 'Done' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(document.body.innerHTML).not.toContain(secret)
    expect(JSON.stringify(localStorage)).not.toContain(secret)
    expect(JSON.stringify(sessionStorage)).not.toContain(secret)
    expect(logSpy.mock.calls.flat().join(' ')).not.toContain(secret)
    expect(infoSpy.mock.calls.flat().join(' ')).not.toContain(secret)
    logSpy.mockRestore()
    infoSpy.mockRestore()

    // The list shows the key name and prefix, never the secret.
    expect(await screen.findByText('Acme Billing')).toBeInTheDocument()
    expect(screen.getByText('Active')).toBeInTheDocument()

    // Revoke the key with confirmation.
    await user.click(screen.getByRole('button', { name: 'Turn off API key Acme Billing' }))
    const confirm = await dialog('Turn off the API key for Acme Billing?')
    await user.click(within(confirm).getByRole('button', { name: 'Turn off key' }))
    expect(await screen.findByText('Turned off the API key for Acme Billing.')).toBeInTheDocument()
    expect(seen.some((r) => r.method === 'DELETE' && r.path.includes('/api-keys/'))).toBe(true)
    expect(await screen.findByText('Turned off')).toBeInTheDocument()
  })

  it('hides the API keys tab and makes no request when the person cannot manage the app', async () => {
    appState(appIds.app).perms = { use: true, deploy: true, publish: true, read_telemetry: true, configure: false, share: false }
    const seen = recordRequests()
    renderApp(`${app}/api-keys`)
    expect(await screen.findByText('Only people who can manage Garden planner can view and create API keys.')).toBeInTheDocument()
    const tabs = screen.getByRole('navigation', { name: 'App sections' })
    expect(within(tabs).queryByRole('link', { name: 'API keys' })).not.toBeInTheDocument()
    expect(seen.some((r) => r.path.includes('/api-keys'))).toBe(false)
  })

  it('explains when the live manifest has no external partner APIs', async () => {
    const { user } = renderApp(`${app}/api-keys`)
    await user.click(await screen.findByRole('button', { name: 'New API key' }))
    const d = await dialog('New API key')
    expect(
      within(d).getByText(
        'This app has no live external API that accepts partner keys. Declare an external API with partners in app.yaml and publish first.',
      ),
    ).toBeInTheDocument()
    expect(within(d).queryByRole('button', { name: 'Create API key' })).not.toBeInTheDocument()
  })
})
