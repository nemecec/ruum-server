import '@testing-library/jest-dom/vitest'
import { cleanup } from '@testing-library/react'
import { afterAll, afterEach, beforeAll, beforeEach, expect } from 'vitest'
import { resetPlatformAccess } from '../api/admin'
import { setSigningOut, setTenant } from '../api/client'
import { forgetSpaceNames } from '../app/sharedSpaces'
import { resetDb } from '../mocks/db'
import { contractViolations, setRequestCheck } from '../mocks/handlers'
import { server } from '../mocks/node'
import { contractCheck } from './contract'

/**
 * Replaces the English of each error in a server answer (an HTTP error, or the error of a deploy
 * step in a `200`): the message, and a hint that is a sentence. Codes and details stay.
 */
function reword(value: unknown): boolean {
  if (!value || typeof value !== 'object') return false
  let changed = false
  const o = value as Record<string, unknown>
  if (typeof o.code === 'string' && typeof o.message === 'string') {
    o.message = 'The server has reworded this response.'
    if (typeof o.hint === 'string' && o.hint.includes(' ')) o.hint = 'a reworded hint'
    changed = true
  }
  for (const v of Object.values(o)) changed = reword(v) || changed
  return changed
}

let interceptedFetch: typeof fetch
beforeAll(() => {
  server.listen({ onUnhandledRequest: 'error' })
  setRequestCheck(contractCheck)
  interceptedFetch = globalThis.fetch
  // `npm run test:reworded`: the same flows with other server sentences, also those of per-test handlers.
  if (import.meta.env.VITE_REWORD_TEST_ERRORS !== '1') return
  globalThis.fetch = async (input, init) => {
    const response = await interceptedFetch(input, init)
    if (!response.headers.get('content-type')?.includes('application/json')) return response
    const body = await response.clone().json().catch(() => null)
    if (!reword(body)) return response
    return Response.json(body, { status: response.status, statusText: response.statusText, headers: response.headers })
  }
})
beforeEach(() => {
  // The session cookie is HttpOnly; the CSRF cookie is readable by the page (double submit).
  document.cookie = 'ruum_csrf=test-csrf-token; path=/'
  contractViolations.length = 0
})
afterEach(() => {
  // Every request of the test must be one that the real server takes (contracts/openapi.yaml).
  const violations = contractViolations.splice(0)
  expect(violations, 'requests that break the contract').toEqual([])
  cleanup()
  server.resetHandlers()
  server.events.removeAllListeners()
  resetDb()
  setTenant(null)
  setSigningOut(false)
  resetPlatformAccess()
  forgetSpaceNames()
  localStorage.clear()
})
afterAll(() => {
  globalThis.fetch = interceptedFetch
  server.close()
})

// jsdom has no modal dialogs yet; this is enough for the tests (the browser traps the focus).
if (!HTMLDialogElement.prototype.showModal) {
  HTMLDialogElement.prototype.showModal = function showModal(this: HTMLDialogElement) {
    this.setAttribute('open', '')
  }
  HTMLDialogElement.prototype.close = function close(this: HTMLDialogElement) {
    this.removeAttribute('open')
  }
}
