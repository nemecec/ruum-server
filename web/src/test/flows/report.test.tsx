// @vitest-environment-options {"url": "https://ruum.localhost/"}
// The report origin uses `__Host-` cookies, which need a secure origin (jsdom's default is http).
import { act, screen, waitFor, within } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { db } from '../../mocks/db'
import { demoReceiptToken, issueIds, mockIssue } from '../../mocks/issues'
import { server } from '../../mocks/node'
import { DEMO_REPORT_CODE, DEMO_REPORT_STATE, mockReportState } from '../../mocks/reports'
import { REPORT_STATE_COOKIE } from '../../pages/report/api'
import { renderApp, team } from '../render'
import { recordRequests } from '../requests'

function setStateCookie(state = DEMO_REPORT_STATE) {
  document.cookie = `${REPORT_STATE_COOKIE}=${state}; Path=/; Secure`
}

function clearStateCookie() {
  document.cookie = `${REPORT_STATE_COOKIE}=; Path=/; Secure; Max-Age=0`
}

afterEach(() => {
  clearStateCookie()
  sessionStorage.clear()
  vi.restoreAllMocks()
})

describe('report page (/report and /report/callback, card U-4b)', () => {
  it('guides direct visitors without an app_origin and refuses unsafe origins', async () => {
    db.signedIn = false
    const first = renderApp('/report')
    expect(await screen.findByRole('heading', { name: 'Report a problem', level: 1 })).toBeInTheDocument()
    expect(first.assign).not.toHaveBeenCalled()
    first.unmount()

    const bad = renderApp('/report?app_origin=javascript:alert(1)')
    expect(await screen.findByRole('heading', { name: 'Report a problem', level: 1 })).toBeInTheDocument()
    expect(bad.assign).not.toHaveBeenCalled()
  })

  it('asks confirmation before redirecting to a custom domain app origin', async () => {
    db.signedIn = false
    const { user, assign } = renderApp('/report?app_origin=https://tracker.studiolinn.example')
    expect(await screen.findByRole('heading', { name: 'Prepare a report?', level: 1 })).toBeInTheDocument()
    expect(screen.getByText(/tracker\.studiolinn\.example/)).toBeInTheDocument()
    expect(assign).not.toHaveBeenCalled()

    await user.click(screen.getByRole('button', { name: 'Continue' }))
    await waitFor(() => expect(assign).toHaveBeenCalledTimes(1))
    const target = assign.mock.calls[0][0]
    expect(target).toMatch(/^https:\/\/tracker\.studiolinn\.example\/\.ruum\/v1\/reports\/handoff\?state=[A-Za-z0-9_-]{32,64}$/)
    expect(document.cookie).toContain(`${REPORT_STATE_COOKIE}=`)
  })

  // Card CONSENT-1: each window carries the reference to its own page, also over the question.
  it('passes the reference to the page on to the handoff', async () => {
    db.signedIn = false
    const ref = 'Ab_-'.repeat(20)
    const known = renderApp(`/report?app_origin=https://garden.acme.ruumapps.net#page=${ref}`)
    await waitFor(() => expect(known.assign).toHaveBeenCalledTimes(1))
    expect(known.assign.mock.calls[0][0]).toMatch(new RegExp(`/handoff\\?state=[A-Za-z0-9_-]{32,64}&page=${ref}$`))
    known.unmount()

    const own = renderApp(`/report?app_origin=https://tracker.studiolinn.example#page=${ref}`)
    await own.user.click(await screen.findByRole('button', { name: 'Continue' }))
    await waitFor(() => expect(own.assign).toHaveBeenCalled())
    expect(own.assign.mock.lastCall?.[0]).toMatch(new RegExp(`^https://tracker\\.studiolinn\\.example/.*&page=${ref}$`))
  })

  it('auto-starts handoff for trusted Ruum app origins and takes no other facts from the link', async () => {
    db.signedIn = false
    const { assign } = renderApp(
      '/report?app_origin=https://garden.acme.ruumapps.net&route=%2Forders&app_version=9.9&error_reference=7K3Q9M2X4B',
    )
    await waitFor(() => expect(assign).toHaveBeenCalledTimes(1))
    expect(assign.mock.calls[0][0]).toMatch(
      /^https:\/\/garden\.acme\.ruumapps\.net\/\.ruum\/v1\/reports\/handoff\?state=[A-Za-z0-9_-]{32,64}$/,
    )
    // A crafted link cannot prefill route, version or error reference (review of U-4b).
    expect(sessionStorage.length).toBe(0)
  })

  it('redeems handoff code, removes code from URL, previews choices, submits without screenshots, and opens the receipt', async () => {
    db.signedIn = false
    setStateCookie()
    const { user, router } = renderApp(
      `/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`,
    )

    expect(await screen.findByRole('heading', { name: 'Report a problem with Garden planner', level: 1 })).toBeInTheDocument()
    // The app's address, so a name such as "Ruum" fools nobody (backlog T-243).
    expect(screen.getByText("The app's address is garden.acme.ruumapps.net. Ruum didn't make this app.")).toBeInTheDocument()
    // The one-time handoff code and state must be removed from the URL immediately (backlog P-201).
    expect(router.state.location.pathname).toBe('/report')
    expect(router.state.location.search).toBe('')
    // Referrer policy meta tag is set to no-referrer.
    expect(document.head.querySelector('meta[name="referrer"]')?.getAttribute('content')).toBe('no-referrer')
    // Reduced shell: no signed-in navigation rail.
    expect(screen.queryByRole('navigation', { name: 'Main' })).not.toBeInTheDocument()

    // Screenshots/drawings are honestly marked unavailable with no upload or drawing controls.
    expect(screen.getByText("Screenshots and drawings aren't available yet, so none are attached.")).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /draw|blur|screenshot/i })).not.toBeInTheDocument()

    // Preview summary and both privacy notices (own visit + backend stand-ins, backlog P-201).
    expect(await screen.findByText('Ruum found 13 records of your visit. 2 of them may hold personal details.')).toBeInTheDocument()
    expect(
      screen.getByText(
        'Only records of your own visit are attached. They can hold details of other people whose data you worked with, and “Share as it is” shows those to the team too.',
      ),
    ).toBeInTheDocument()
    expect(
      screen.getByText("Records from the app's server can hold stand-ins for other people, and text that this page doesn't show."),
    ).toBeInTheDocument()

    // Shows the reporter's own values for fields with raw copy and "(not kept)" otherwise.
    expect(screen.getByText('helena@example.com')).toBeInTheDocument()
    expect(screen.getByText('ORD-42')).toBeInTheDocument()
    expect(screen.getByText('(not kept)')).toBeInTheDocument()

    // Default choice is "Use a stand-in" for every personal field; `phone` cannot be included.
    const emailGroup = screen.getByRole('group', { name: 'email: what to share' })
    const orderGroup = screen.getByRole('group', { name: 'order_id: what to share' })
    const phoneGroup = screen.getByRole('group', { name: 'phone: what to share' })
    expect(within(emailGroup).getByRole('radio', { name: 'Use a stand-in' })).toBeChecked()
    expect(within(phoneGroup).getByRole('radio', { name: 'Share as it is' })).toBeDisabled()

    // Reporter picks explicit per-field choices.
    await user.click(within(emailGroup).getByRole('radio', { name: 'Share as it is' }))
    await user.click(within(orderGroup).getByRole('radio', { name: 'Remove' }))

    await user.type(screen.getByLabelText('What were you doing, and what went wrong?'), 'Saving notes cleared the form.')
    await user.type(screen.getByLabelText('Error reference (optional)'), '7K3Q9M2X4B')
    await user.type(screen.getByLabelText('Email for an answer (optional)'), 'helena@example.com')

    await user.click(screen.getByRole('button', { name: 'Send report' }))

    // Visitor confirmation: receipt link shown once with token strictly in `#` fragment.
    expect(await screen.findByRole('heading', { name: 'Thanks, your report is in', level: 1 })).toBeInTheDocument()
    const linkInput = screen.getByLabelText('Your private status link') as HTMLInputElement
    expect(linkInput.value).toMatch(/\/r#ruum_rcpt_[0-9a-f]+$/)
    expect(linkInput.value).not.toContain('?token=')

    // Verify what was actually sent to the report origin.
    const filed = mockReportState().filed
    expect(filed).toHaveLength(1)
    expect(filed[0].description).toBe('Saving notes cleared the form.')
    expect(filed[0].attachLogs).toBe(true)
    expect(filed[0].choices).toEqual({
      email: 'include',
      order_id: 'remove',
      phone: 'pseudonymise',
    })
    expect('*' in filed[0].choices).toBe(false)
    expect(filed[0].email).toBe('helena@example.com')
    expect(filed[0].errorReference).toBe('7K3Q9M2X4B')

    // Opening the receipt link navigates to `/r#<token>` and resolves the newly filed report.
    await user.click(screen.getByRole('link', { name: 'Open status link' }))
    expect(await screen.findByRole('heading', { name: 'Your report: Saving notes cleared the form.', level: 1 })).toBeInTheDocument()
    expect(screen.getAllByText('Received').length).toBeGreaterThanOrEqual(1)
  })

  it('handles the member receipt shape (issue_id present, receipt_token null) and opens the issue in Ruum', async () => {
    db.signedIn = true
    const st = mockReportState()
    st.codes.set(DEMO_REPORT_CODE, {
      state: DEMO_REPORT_STATE,
      appName: 'Garden planner',
      canSeeIssue: true,
    })
    setStateCookie()

    const { user } = renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`)
    expect(await screen.findByRole('heading', { name: 'Report a problem with Garden planner', level: 1 })).toBeInTheDocument()
    await screen.findByText(/Ruum found 13 records/)

    await user.type(screen.getByLabelText('What were you doing, and what went wrong?'), 'Chart did not render.')
    await user.type(screen.getByLabelText('Error reference (optional)'), '7K3Q9M2X4B')
    await user.click(screen.getByRole('button', { name: 'Send report' }))

    expect(await screen.findByRole('heading', { name: 'Thanks, your report is in', level: 1 })).toBeInTheDocument()
    expect(screen.getByText('The team sees your report about Garden planner in Ruum.')).toBeInTheDocument()
    expect(screen.queryByLabelText('Your private status link')).not.toBeInTheDocument()

    await user.click(screen.getByRole('link', { name: 'Open the report' }))
    expect(await screen.findByRole('heading', { name: 'Chart did not render.', level: 1 })).toBeInTheDocument()
    expect(screen.getByText('7K3Q9M2X4B')).toBeInTheDocument()
  })

  it('says when the visit can have more records than the page shows', async () => {
    db.signedIn = false
    mockReportState().preview.may_have_more = true
    setStateCookie()
    renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`)
    await screen.findByText(/Ruum found 13 records/)
    expect(screen.getByText(/This visit can have more records/)).toBeInTheDocument()
  })

  it('lets the reporter remove Details and Records, and disables Share as it is when raw_copy is false', async () => {
    db.signedIn = false
    const st = mockReportState()
    st.preview = {
      raw_copy: false,
      records_without_personal_fields: 2,
      records: [
        {
          at: '2026-12-12T10:15:00Z',
          level: 'error',
          template: 'Failed for {email}',
          personal_fields: [{ field: 'email', value: null }],
        },
      ],
    }
    setStateCookie()

    const { user } = renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`)
    expect(
      await screen.findByText("Garden planner doesn't keep original values, so Ruum can only use a stand-in or remove them."),
    ).toBeInTheDocument()
    const emailGroup = screen.getByRole('group', { name: 'email: what to share' })
    expect(within(emailGroup).getByRole('radio', { name: 'Share as it is' })).toBeDisabled()

    // Remove records of this visit and submit.
    await user.click(screen.getByRole('button', { name: 'Remove records of this visit' }))
    expect(screen.getByText('Records of this visit removed.')).toBeInTheDocument()
    await user.type(screen.getByLabelText('What were you doing, and what went wrong?'), 'Button stays grey.')
    await user.click(screen.getByRole('button', { name: 'Send report' }))

    expect(await screen.findByRole('heading', { name: 'Thanks, your report is in', level: 1 })).toBeInTheDocument()
    expect(mockReportState().filed[0].attachLogs).toBe(false)
    expect(mockReportState().filed[0].choices).toEqual({})
  })

  it('shows the stored free text and sends the IDs of the records that it showed (review T-5, PV-4)', async () => {
    db.signedIn = false
    const st = mockReportState()
    st.preview = {
      raw_copy: false,
      records_without_personal_fields: 1,
      records: [
        {
          id: 'rec-text',
          at: '2026-12-12T10:15:00Z',
          level: 'error',
          template: null,
          personal_fields: [{ field: 'text', value: null, stored: 'Could not save hours for Mari Tamm' }],
        },
      ],
    }
    setStateCookie()
    const { user } = renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`)
    expect(
      await screen.findByText('Ruum found 2 records of your visit. 1 of them may hold personal details.'),
    ).toBeInTheDocument()
    expect(screen.queryByText(/gone for good/)).not.toBeInTheDocument()
    await user.click(screen.getByText('Show 1 record that may hold personal details'))
    expect(screen.getByText("In the app's logs: Could not save hours for Mari Tamm")).toBeInTheDocument()
    await user.type(screen.getByLabelText('What were you doing, and what went wrong?'), 'Hours are lost.')
    await user.click(screen.getByRole('button', { name: 'Send report' }))
    expect(await screen.findByRole('heading', { name: 'Thanks, your report is in', level: 1 })).toBeInTheDocument()
    expect(mockReportState().filed[0].records).toEqual(['rec-text'])
  })

  it('shows hidden characters of the app\'s name and log records as marks, and sends the fields as they are', async () => {
    db.signedIn = false
    const st = mockReportState()
    for (const c of st.codes.values()) c.appName = 'Gar\u202Eden'
    st.appName = 'Gar\u202Eden'
    st.preview = {
      raw_copy: true,
      records_without_personal_fields: 0,
      records: [
        {
          id: 'rec-1',
          at: '2026-12-12T10:15:00Z',
          level: 'error',
          template: 'Lost \u2067{email}',
          personal_fields: [{ field: 'e\u200Bmail', value: 'helena\u202E@example.com' }],
        },
      ],
    }
    setStateCookie()
    const { user } = renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`)
    await user.click(await screen.findByText('Show 1 record that may hold personal details'))
    expect(document.body.textContent).toContain('Gar⟨U+202E⟩den')
    expect(screen.getByText('Lost ⟨U+2067⟩{email}')).toBeInTheDocument()
    expect(screen.getAllByText('e⟨U+200B⟩mail').length).toBeGreaterThan(0)
    expect(document.body.textContent).toContain('helena⟨U+202E⟩@example.com')
    expect(document.body.textContent).not.toMatch(/[\u200B\u202E\u2067]/)
    await user.type(screen.getByLabelText('What were you doing, and what went wrong?'), 'Lost.')
    await user.click(screen.getByRole('button', { name: 'Send report' }))
    expect(await screen.findByRole('heading', { name: 'Thanks, your report is in', level: 1 })).toBeInTheDocument()
    expect(Object.keys(mockReportState().filed[0].choices)).toEqual(['e\u200Bmail'])
  })

  it('never shows a preview field named "*" (the wildcard of the choices)', async () => {
    db.signedIn = false
    const st = mockReportState()
    st.preview = {
      raw_copy: true,
      records_without_personal_fields: 0,
      records: [
        {
          at: '2026-12-12T10:15:00Z',
          level: 'error',
          template: 'Failed for {email}',
          personal_fields: [
            { field: '*', value: 'all' },
            { field: 'email', value: 'helena@example.com' },
          ],
        },
      ],
    }
    setStateCookie()
    const { user } = renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`)
    expect(await screen.findByRole('group', { name: 'email: what to share' })).toBeInTheDocument()
    await user.click(screen.getByText(/^Show /))
    expect(screen.queryByText('*')).not.toBeInTheDocument()
    expect(screen.queryByRole('group', { name: '*: what to share' })).not.toBeInTheDocument()

    await user.type(screen.getByLabelText('What were you doing, and what went wrong?'), 'Wildcard check.')
    await user.click(screen.getByRole('button', { name: 'Send report' }))
    expect(await screen.findByRole('heading', { name: 'Thanks, your report is in', level: 1 })).toBeInTheDocument()
    expect(mockReportState().filed[0].choices).toEqual({ email: 'pseudonymise' })
  })

  it('shows the ended state when the handoff code or state cookie is invalid', async () => {
    db.signedIn = false
    renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`)
    expect(await screen.findByRole('heading', { name: 'This report page has ended', level: 1 })).toBeInTheDocument()
  })

  it('shows the rate-limited state when the gateway answers 429', async () => {
    db.signedIn = false
    setStateCookie()
    server.use(
      http.post('/.ruum-report/v1/session', () =>
        HttpResponse.json({ error: { code: 'rate_limited', message: 'Too many report sessions.' } }, { status: 429 }),
      ),
    )
    renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`)
    expect(await screen.findByRole('heading', { name: 'Too many reports', level: 1 })).toBeInTheDocument()
  })

  it('keeps the report after a 503 and lets the visitor send it again', async () => {
    db.signedIn = false
    setStateCookie()
    server.use(http.post('/.ruum-report/v1/reports', () =>
      HttpResponse.json({ error: { code: 'unavailable', message: 'No admission slot.' } }, { status: 503 }), { once: true }))
    const { user } = renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`)
    const description = await screen.findByLabelText('What were you doing, and what went wrong?')
    await user.type(description, 'The form froze.')
    await screen.findByText('Ruum found 13 records of your visit. 2 of them may hold personal details.')
    const send = screen.getByRole('button', { name: 'Send report' })
    await user.click(send)
    expect(await screen.findByText(/Reports are temporarily unavailable/)).toBeInTheDocument()
    expect(description).toHaveValue('The form froze.')
    await user.click(send)
    expect(await screen.findByRole('heading', { name: 'Thanks, your report is in' })).toBeInTheDocument()
  })

  it('sends no records the reporter has not seen when the preview fails (fails closed)', async () => {
    db.signedIn = false
    setStateCookie()
    server.use(
      http.get('/.ruum-report/v1/preview', () =>
        HttpResponse.json({ error: { code: 'internal', message: 'Preview failed.' } }, { status: 500 }),
      ),
    )
    const { user } = renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`)
    expect(await screen.findByRole('heading', { name: 'Report a problem with Garden planner', level: 1 })).toBeInTheDocument()
    expect(
      await screen.findByText(
        'Ruum sends the records of your visit only after you have seen them. Try again, or remove the records to send the report without them.',
      ),
    ).toBeInTheDocument()
    // No details prefilled from the link: the error reference starts empty.
    expect(screen.getByLabelText('Error reference (optional)')).toHaveValue('')

    await user.type(screen.getByLabelText('What were you doing, and what went wrong?'), 'Page froze.')
    const send = screen.getByRole('button', { name: 'Send report' })
    expect(send).toBeDisabled()
    expect(mockReportState().filed).toHaveLength(0)

    await user.click(screen.getByRole('button', { name: 'Remove records of this visit' }))
    expect(send).toBeEnabled()
    await user.click(send)
    expect(await screen.findByRole('heading', { name: 'Thanks, your report is in', level: 1 })).toBeInTheDocument()
    expect(mockReportState().filed).toHaveLength(1)
    expect(mockReportState().filed[0].attachLogs).toBe(false)
  })
})

describe('receipt page (/r#token) and reveal requests (X-2, card U-4b)', () => {
  it('resolves a receipt from the URL fragment without sending cookies, tenant headers, or token in any URL', async () => {
    db.signedIn = false
    const seen = recordRequests()
    const { user, router } = renderApp(`/r#${demoReceiptToken}`)

    expect(await screen.findByRole('heading', { name: 'Your report: Plant notes did not save', level: 1 })).toBeInTheDocument()
    // The token leaves the address at once, by a replace, so no history entry keeps it.
    expect(router.state.location.pathname).toBe('/r')
    expect(router.state.location.hash).toBe('')
    expect(router.state.historyAction).toBe('REPLACE')
    expect(document.head.querySelector('meta[name="referrer"]')?.getAttribute('content')).toBe('no-referrer')
    expect(screen.queryByRole('navigation', { name: 'Main' })).not.toBeInTheDocument()

    // `regressed` maps to "Being worked on" on the receipt page (docs/ux/apps/screens.md A14).
    expect(screen.getAllByText('Being worked on').length).toBeGreaterThanOrEqual(1)

    // Open reveal request shows untrusted reason clearly attributed to the team.
    expect(screen.getByRole('heading', { name: 'The team asks', level: 2 })).toBeInTheDocument()
    expect(screen.getByText('Their reason (written by the team):')).toBeInTheDocument()
    expect(screen.getByText('We could not find which account ran into the blank card.')).toBeInTheDocument()

    // Token stays in POST body only, never in any URL, and no Ruum-Tenant header is sent.
    const resolveReq = seen.find((r) => r.path === '/v1/issue-receipts/resolve')
    expect(resolveReq).toBeDefined()
    expect(resolveReq?.body).toEqual({ token: demoReceiptToken })
    expect(resolveReq?.headers.has('Ruum-Tenant')).toBe(false)
    expect(seen.some((r) => r.path.includes(demoReceiptToken))).toBe(false)

    // Refuse the team's request for `email`.
    await user.click(screen.getByRole('button', { name: "Don't allow" }))
    expect(
      await screen.findByText("The team can't ask about email again. You can still allow it here later."),
    ).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'The team asks', level: 2 })).not.toBeInTheDocument()

    const refuseReq = seen.find((r) => r.path === '/v1/issue-receipts/decision')
    expect(refuseReq?.body).toEqual({
      token: demoReceiptToken,
      request_id: issueIds.revealReq,
      fields: [{ field: 'email', choice: 'refuse' }],
    })

    // "Allow after all": open Change under What you shared and allow `email` (no request_id).
    await user.click(screen.getByRole('button', { name: 'Change' }))
    expect(screen.queryByRole('button', { name: 'Share name as it is' })).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Share email as it is' }))
    expect(await screen.findByText('You allowed email. The team can see it now.')).toBeInTheDocument()

    const decisions = seen.filter((r) => r.path === '/v1/issue-receipts/decision')
    expect(decisions[1]?.body).toEqual({
      token: demoReceiptToken,
      fields: [{ field: 'email', choice: 'allow' }],
    })
  })

  it('shows hidden characters of the title, the reason and the fields as marks', async () => {
    db.signedIn = false
    server.use(
      http.post('*/v1/issue-receipts/resolve', () =>
        HttpResponse.json({
          issue_title: 'Plant\u202E notes',
          status: 'open',
          choices: [{ field: 'na\u200Bme', choice: 'remove' }],
          reveal_requests: [{ id: issueIds.revealReq, reason: 'We \u2066ask', fields: [{ field: 'e\u200Bmail', state: 'pending' }], requested_at: '2026-12-12T10:15:00Z' }],
          raw_copy_until: new Date(Date.now() + 86_400_000).toISOString(),
        }),
      ),
    )
    renderApp(`/r#${demoReceiptToken}`)
    expect(await screen.findByRole('heading', { name: 'Your report: Plant⟨U+202E⟩ notes', level: 1 })).toBeInTheDocument()
    expect(screen.getByText('We ⟨U+2066⟩ask')).toBeInTheDocument()
    expect(screen.getAllByText('e⟨U+200B⟩mail').length).toBeGreaterThan(0)
    expect(document.body.textContent).not.toMatch(/[\u200B\u202E\u2066]/)
  })

  it('drops a late answer for the previous token when another receipt link opens in the same tab', async () => {
    db.signedIn = false
    let release!: () => void
    const gate = new Promise<void>((resolve) => {
      release = resolve
    })
    let calls = 0
    // Token A: the first resolve fails, the retry (a button, not the effect) waits; later ones
    // fall through to the normal mock handler.
    server.use(
      http.post('/v1/issue-receipts/resolve', async () => {
        calls += 1
        if (calls === 1) return HttpResponse.json({ error: { code: 'internal', message: 'Boom.' } }, { status: 500 })
        if (calls === 2) await gate
        return undefined
      }),
    )
    const { router, user } = renderApp(`/r#${demoReceiptToken}`)
    await user.click(await screen.findByRole('button', { name: 'Try again' }))
    await waitFor(() => expect(calls).toBe(2))
    expect(router.state.location.hash).toBe('')

    await act(() => router.navigate('/r#ruum_rcpt_unknown_token_000000000000000000'))
    expect(await screen.findByRole('heading', { name: "This link doesn't work", level: 1 })).toBeInTheDocument()

    // Token A's answer arrives late: it must not replace token B's state.
    release()
    await act(() => new Promise((r) => setTimeout(r, 50)))
    expect(screen.getByRole('heading', { name: "This link doesn't work", level: 1 })).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Your report: Plant notes did not save', level: 1 })).not.toBeInTheDocument()
  })

  it('shows a calm not-found state for missing, short, or unknown receipt tokens', async () => {
    db.signedIn = false
    const short = renderApp('/r#too-short')
    expect(await screen.findByRole('heading', { name: "This link doesn't work", level: 1 })).toBeInTheDocument()
    short.unmount()

    renderApp('/r#ruum_rcpt_unknown_token_000000000000000000')
    expect(await screen.findByRole('heading', { name: "This link doesn't work", level: 1 })).toBeInTheDocument()
  })

  it('lets an editor ask the reporter to reveal a pseudonymised field and shows refusal conflicts cleanly', async () => {
    db.signedIn = true
    const seen = recordRequests()
    const { user } = renderApp(`${team}/issues/${issueIds.report}`)
    expect(await screen.findByRole('heading', { name: 'Plant notes did not save', level: 1 })).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Ask to see more' }))
    await user.click(screen.getByLabelText('order_id'))
    await user.type(screen.getByLabelText('Reason'), 'Needed to check the failed order record.')
    await user.click(screen.getByRole('button', { name: 'Send request' }))

    expect(await screen.findByText('Asked the reporter to see order_id.')).toBeInTheDocument()
    const post = seen.find((r) => r.method === 'POST' && r.path === `/v1/issues/${issueIds.report}/reveal-requests`)
    expect(post?.body).toEqual({
      fields: ['order_id'],
      reason: 'Needed to check the failed order record.',
    })

    // If the reporter refused `email`, asking for it shows the calm refusal copy.
    mockIssue(issueIds.report).refusedFields = ['email']
    await user.click(screen.getByRole('button', { name: 'Ask to see more' }))
    await user.click(screen.getByLabelText('email'))
    await user.type(screen.getByLabelText('Reason'), 'Trying again.')
    await user.click(screen.getByRole('button', { name: 'Send request' }))
    expect(
      await screen.findByText("The reporter didn't allow email. You can't ask about them again."),
    ).toBeInTheDocument()
  })

  it('renders the report and receipt pages in Estonian without missing keys', async () => {
    db.signedIn = false
    vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['et-EE', 'et'])
    const r1 = renderApp(`/r#${demoReceiptToken}`, { locale: 'et' })
    expect(await screen.findByRole('heading', { name: 'Sinu teade: Plant notes did not save', level: 1 })).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Meeskond küsib', level: 2 })).toBeInTheDocument()
    r1.unmount()

    setStateCookie()
    renderApp(`/report/callback?code=${DEMO_REPORT_CODE}&state=${DEMO_REPORT_STATE}`, { locale: 'et' })
    expect(await screen.findByRole('heading', { name: 'Teata rakenduse Garden planner probleemist', level: 1 })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Saada teade' })).toBeInTheDocument()
  })
})
