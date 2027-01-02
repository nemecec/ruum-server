// Starts the mock API in the browser (`npm run dev`). Wave B runs the UI against the real server
// with `npm run dev:server`.
//
// The mock wraps `fetch` (the API client looks it up on each call) instead of using the MSW
// service worker: it needs no generated worker file and works in browsers that block service
// workers on localhost.

import { getResponse } from 'msw'
import { db } from './db'
import { appHandlers, setMockStepMs } from './apps'
import { handlers, setMockLatency } from './handlers'
import { issueHandlers } from './issues'
import { setPlatformAdmin } from './platform'
import { MOCK_RELEASES, mockRelease } from './release'
import { reportHandlers } from './reports'
import { templateHandlers } from './templates'

export function startMockApi(): void {
  // The sign-in redirects are full page loads, which `fetch` does not see. The dev server answers
  // them (mock-auth.ts) and sets this cookie; the mock API reads it here.
  db.signedIn = document.cookie.split('; ').includes('ruum_mock_session=1')
  // The CSRF cookie of the session (double submit); the mock API checks the Ruum-Csrf header.
  if (db.signedIn && !document.cookie.split('; ').some((c) => c.startsWith('ruum_csrf='))) {
    document.cookie = `ruum_csrf=${crypto.randomUUID()}; Path=/; SameSite=Lax`
  }
  setMockLatency(150)
  // `?mockPlatformAdmin=1` on a page load: the person is a Ruum platform admin (card ADMIN-1).
  if (new URLSearchParams(location.search).get('mockPlatformAdmin') === '1') setPlatformAdmin(true)
  // `?mockRelease=suggested` on a page load: what Ruum found after the last publish of "Garden
  // planner" (card U-W3C).
  const release = MOCK_RELEASES.find((r) => r === new URLSearchParams(location.search).get('mockRelease'))
  if (release) mockRelease(release)
  // `?mockStepMs=1500` on a page load: each app deployment step takes that long, for UX checks of
  // a running step. It holds for this tab (sessionStorage); `?mockStepMs=0` turns it off.
  try {
    const asked = new URLSearchParams(location.search).get('mockStepMs')
    if (asked !== null) sessionStorage.setItem('ruum.mock.stepMs', asked)
    setMockStepMs(Number(sessionStorage.getItem('ruum.mock.stepMs')) || 0)
  } catch {
    // Storage may be off: the steps run at the normal mock speed.
  }
  const realFetch = globalThis.fetch.bind(globalThis)
  globalThis.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init)
    const pathname = new URL(request.url).pathname
    if (pathname.startsWith('/v1/') || pathname.startsWith('/.ruum-report/')) {
      const response = await getResponse([...appHandlers, ...issueHandlers, ...reportHandlers, ...templateHandlers, ...handlers], request)
      if (response) return response
      console.warn(`[mock API] no handler for ${request.method} ${request.url}`)
      return Response.json({ error: { code: 'not_implemented', message: 'The mock API has no handler for this call.' } }, { status: 501 })
    }
    return realFetch(input, init)
  }
  console.info('[mock API] on: the UI runs without the server. Use `npm run dev:server` for the real one.')
}
