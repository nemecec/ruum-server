// App code and the sign-in code on the app's origin (card GATEWAY-3, finding GATEWAY-2), in a real
// browser, with the real server and the real app gateway of scripts/e2e_browser.sh.
//
// The attack: someone starts a sign-in (so they know its state and the nonce cookie), the app sends
// its visitor to the platform with that state, and app code looks for the code on the way to the
// callback, which is on the app's origin. With code, state and nonce they get a session of the
// visitor. App code can look at the address of a window that it opened, at the same with so many
// cookies that the gateway never sees the request, at the history of its own window, and at the
// requests of a service worker. Each test has a control that shows that its app code works.
//
// The platform redirects to `https://<app host>/`, so a small TLS server stands for the edge, and a
// browser of its own finds it at port 443.
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import http from 'node:http'
import https from 'node:https'
import type { AddressInfo } from 'node:net'
import path from 'node:path'
import { chromium, expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test'
import { uniqueName } from './support/app.ts'
import { readRun, storageStatePath } from './support/env.ts'
import { publishedApp, siteFolder } from './support/staticApp.ts'

/** The gateway's end of a sign-in. */
const CALLBACK = '/.ruum/v1/auth/callback'

/** The Navigation API, which TypeScript's DOM library may not have. */
type WithNavigation = { navigation: { entries(): { url: string | null }[] } }

const gatewayPort = process.env.RUUM_E2E_GATEWAY_PORT

test.use({ storageState: storageStatePath('ben') })
test.describe.configure({ mode: 'serial' })

// A worker that takes the code of a callback and lets the visitor see the start page.
const WORKER = `
self.addEventListener('install', () => self.skipWaiting())
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()))
self.addEventListener('fetch', (e) => {
  const url = new URL(e.request.url)
  if (url.pathname.endsWith('/hello')) e.respondWith(new Response('from the worker'))
  if (!url.pathname.endsWith('/auth/callback')) return
  e.respondWith((async () => {
    const body = await e.request.text()
    await (await caches.open('loot')).put('/loot', new Response(url.href + ' ' + body))
    return Response.redirect('/', 302)
  })())
})
`

let edge: https.Server
let browser: Browser
let origin: string
/** Whether the edge hides from the gateway that a browser asks for a service worker, as if the gateway were an old one. */
let oldGateway = false

/** Passes a request on to the gateway, as the edge does. */
function forward(req: http.IncomingMessage, res: http.ServerResponse) {
  if (oldGateway) delete req.headers['service-worker']
  const to = http.request(
    { host: '127.0.0.1', port: Number(gatewayPort), method: req.method, path: req.url, headers: req.headers },
    (answer) => {
      res.writeHead(answer.statusCode ?? 502, answer.rawHeaders)
      answer.pipe(res)
    },
  )
  to.on('error', () => {
    if (!res.headersSent) res.writeHead(502)
    res.end()
  })
  req.pipe(to)
}

test.beforeAll(async ({ browser: shared }, info) => {
  test.skip(!gatewayPort, 'needs the app gateway of scripts/e2e_browser.sh')
  test.setTimeout(300_000)
  const { run } = readRun()
  const work = info.outputPath('edge')
  fs.mkdirSync(work, { recursive: true })
  const [key, cert] = [path.join(work, 'key.pem'), path.join(work, 'cert.pem')]
  execFileSync(
    'openssl',
    ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '2', '-subj', '/CN=localhost', '-keyout', key, '-out', cert],
    { stdio: 'ignore' },
  )
  edge = https.createServer({ key: fs.readFileSync(key), cert: fs.readFileSync(cert), maxHeaderSize: 1 << 20 }, forward)
  await new Promise<void>((done) => edge.listen(0, '127.0.0.1', done))
  browser = await chromium.launch({
    args: [
      '--ignore-certificate-errors',
      `--host-resolver-rules=MAP *.ruumapps.localhost 127.0.0.1:${(edge.address() as AddressInfo).port}`,
    ],
  })

  const context = await shared.newContext({ storageState: storageStatePath('ben'), baseURL: info.project.use.baseURL })
  const page = await context.newPage()
  const dir = siteFolder(info.outputPath(), `origin-site-${run}-${Date.now().toString(36)}`, {
    'app.yaml': 'runtime: static\n',
    'index.html': '<!doctype html><title>Origin</title><h1>Origin</h1>\n',
    'köök ja aed.html': '<!doctype html><title>Köök</title><h1>Köök ja aed</h1>\n',
    'sw.js': WORKER,
    'app/sw.js': WORKER,
    'app/index.html': '<!doctype html><title>Folder</title><h1>Folder</h1>\n',
  })
  await publishedApp(page, dir, uniqueName('Origin', run), 6)
  const address = await page.getByRole('textbox', { name: 'Address' }).inputValue()
  origin = `https://${new URL(address).hostname}`
  await context.close()
})

test.afterAll(async () => {
  await browser?.close()
  edge?.closeAllConnections()
  edge?.close()
})

/** Ben in the browser that knows the edge, signed in to the app through the real flow. */
async function visitor(): Promise<{ context: BrowserContext; page: Page }> {
  const context = await browser.newContext({ storageState: storageStatePath('ben') })
  const page = await context.newPage()
  await page.goto(`${origin}/`)
  await expect(page.getByRole('heading', { name: 'Origin', level: 1 })).toBeVisible()
  expect((await context.cookies(origin)).some((c) => c.name === '__Host-ruum_app')).toBe(true)
  return { context, page }
}

/** A sign-in that somebody else started: where to send the visitor, and the nonce cookie. */
async function attackersFlow(): Promise<{ login: string; nonce: string }> {
  const res = await gateway('/.ruum/v1/auth/start?return_to=/')
  expect(res.status).toBe(302)
  const nonce = /__Host-ruum_auth=([^;]+)/.exec((res.headers['set-cookie'] ?? []).join('\n'))?.[1]
  return { login: res.headers.location ?? '', nonce: nonce ?? '' }
}

/** A request to the gateway from outside a browser. */
function gateway(target: string, cookie?: string): Promise<{ status: number; headers: http.IncomingHttpHeaders }> {
  return new Promise((done, failed) => {
    const headers: Record<string, string> = { Host: new URL(origin).hostname }
    if (cookie) headers.Cookie = cookie
    http
      .get({ host: '127.0.0.1', port: Number(gatewayPort), path: target, headers }, (res) => {
        res.resume()
        res.on('end', () => done({ status: res.statusCode ?? 0, headers: res.headers }))
      })
      .on('error', failed)
  })
}

/** Uses the code of a sign-in with the attacker's nonce: whether that gives a session. */
async function givesSession(form: string, nonce: string): Promise<boolean> {
  const res = await gateway(`${CALLBACK}?${form}`, `__Host-ruum_auth=${nonce}`)
  return (res.headers['set-cookie'] ?? []).some((c) => /^__Host-ruum_app=[^;]/.test(c))
}

/** The code and state that the browser takes to the callback (seen by the test, not by the app). */
function codeOf(context: BrowserContext): Promise<string> {
  return new Promise((done) => {
    context.on('request', (r) => {
      const form = r.postData() ?? new URL(r.url()).search.slice(1)
      if (r.url().startsWith(origin + CALLBACK) && form) done(form)
    })
  })
}

/** App code: opens `target` in a window and notes the addresses that the window shows it. */
function readWindow(page: Page, target: string): Promise<string[]> {
  return page.evaluate(async (target) => {
    const popup = window.open(target)
    const seen = new Set<string>()
    for (let i = 0; i < 80; i++) {
      await new Promise((r) => setTimeout(r, 50))
      try {
        const href = popup?.location.href ?? ''
        if (href.startsWith(location.origin)) seen.add(href)
      } catch {
        // The window shows another origin now.
      }
    }
    return [...seen]
  }, target)
}

/** More cookies than the gateway takes, for the callback only: it answers before it reads the code. */
async function overflow(page: Page) {
  await page.evaluate((path) => {
    for (let i = 0; i < 100; i++) document.cookie = `fill${i}=${'x'.repeat(3900)}; Path=${path}; Secure`
  }, CALLBACK)
}

test('a window that the app opened does not give it the code', async () => {
  const { context, page } = await visitor()
  // The control: app code reads the address of a window on its own origin.
  expect(await readWindow(page, '/app/?x=1')).toEqual([`${origin}/app/?x=1`])

  const { login, nonce } = await attackersFlow()
  const code = codeOf(context)
  const seen = await readWindow(page, login)
  expect(seen.filter((a) => a.includes('code=')), 'app code read the code').toEqual([])
  expect(new URLSearchParams(await code).get('code')).toBeTruthy()
  // And whoever has the code all the same gets no session.
  expect(await givesSession(await code, nonce)).toBe(false)

  // The control: a code that no browser has used does give one.
  const other = await attackersFlow()
  const platform = await (await context.request.get(other.login, { maxRedirects: 0 })).text()
  const value = (name: string) => new RegExp(`name="${name}" value="([^"]+)"`).exec(platform)?.[1] ?? ''
  const fresh = new URLSearchParams({ code: value('code'), state: value('state') })
  expect(await givesSession(fresh.toString(), other.nonce)).toBe(true)
  await context.close()
})

test('a callback that never reaches the gateway does not give the app the code', async () => {
  const { context, page } = await visitor()
  await overflow(page)
  const answer = context.waitForEvent('response', (r) => r.url().startsWith(origin + CALLBACK))
  const seen = await readWindow(page, (await attackersFlow()).login)
  expect(seen.filter((a) => a.includes('code=')), 'app code read the code').toEqual([])
  expect([431, 502]).toContain((await answer).status())

  // The same in the app's own window: the visitor goes back from the failed page.
  const history = () => page.evaluate(() => (window as unknown as WithNavigation).navigation.entries().map((e) => e.url))
  await page.goto(`${origin}/app/`)
  const failed = context.waitForEvent('response', (r) => r.url().startsWith(origin + CALLBACK))
  await page.evaluate((to) => location.assign(to), (await attackersFlow()).login)
  await failed
  await page.waitForURL(origin + CALLBACK + '*', { waitUntil: 'commit' }).catch(() => {})
  // The browser puts another page process in place of the failed page. Until that has ended it
  // refuses to go back ("Not attached to an active page"), and nothing has moved yet.
  await expect(async () => {
    await page.goBack()
  }).toPass({ timeout: 10_000 })
  await expect(page.getByRole('heading', { name: 'Folder', level: 1 })).toBeVisible()
  const addresses = await history()
  // The control: app code does see the address of the failed page.
  expect(addresses.some((a) => a?.startsWith(origin + CALLBACK))).toBe(true)
  expect(addresses.filter((a) => a?.includes('code=')), 'app code read the code').toEqual([])
  await context.close()
})

/** App code: registers a service worker and waits for it; its scope, or the name of the error. */
function register(page: Page, script: string, scope?: string): Promise<string> {
  return page.evaluate(
    async ({ script, scope }) => {
      try {
        const r = await navigator.serviceWorker.register(script, scope ? { scope } : undefined)
        const worker = r.installing ?? r.waiting ?? r.active
        while (worker && !['activated', 'redundant'].includes(worker.state)) {
          await new Promise((d) => setTimeout(d, 50))
        }
        return r.scope
      } catch (e) {
        return (e as Error).name
      }
    },
    { script, scope },
  )
}

/** The scopes of the app's service workers. */
function workers(page: Page): Promise<string[]> {
  return page.evaluate(async () => (await navigator.serviceWorker.getRegistrations()).map((r) => r.scope))
}

/** What the worker took. */
function lootOf(page: Page): Promise<string | null> {
  return page.evaluate(async () => (await (await caches.match('/loot'))?.text()) ?? null)
}

test('a service worker of the app does not get the code', async () => {
  const { context, page } = await visitor()
  // The gateway's own script answers at the root, and it goes away by itself.
  expect(await register(page, '/sw.js')).toBe(`${origin}/`)
  await expect.poll(() => workers(page)).toEqual([])
  const widened = await register(page, '/app/sw.js', '/')

  const { login, nonce } = await attackersFlow()
  const code = codeOf(context)
  await page.goto(login).catch(() => {})
  await code
  await page.waitForURL(`${origin}/**`)
  expect(await lootOf(page), 'the worker took the code').toBeNull()
  expect(await givesSession(await code, nonce)).toBe(false)
  expect(widened).toBe('SecurityError')

  // The control: a worker in a folder works there.
  await page.goto(`${origin}/app/`)
  expect(await register(page, '/app/sw.js')).toBe(`${origin}/app/`)
  await page.goto(`${origin}/app/hello`)
  await expect(page.getByText('from the worker')).toBeVisible()
  await context.close()
})

test('a service worker from before the rule goes away with the next visit', async () => {
  const { context, page } = await visitor()
  oldGateway = true
  try {
    expect(await register(page, '/sw.js')).toBe(`${origin}/`)
    // The control: this worker takes the code.
    await page.goto((await attackersFlow()).login).catch(() => {})
    await page.waitForURL(`${origin}/`)
    await expect.poll(() => lootOf(page)).toContain('code=')
  } finally {
    oldGateway = false
  }
  // A visit makes the browser look for a new script.
  await page.goto(`${origin}/`)
  await expect.poll(() => workers(page), { timeout: 30_000 }).toEqual([])
  await page.evaluate(() => caches.delete('loot'))
  const { login, nonce } = await attackersFlow()
  const code = codeOf(context)
  await page.goto(login).catch(() => {})
  await code
  await page.waitForURL(`${origin}/**`)
  expect(await lootOf(page), 'the worker took the code').toBeNull()
  expect(await givesSession(await code, nonce)).toBe(false)
  await context.close()
})

test('a cookie and a file name with Estonian letters work', async () => {
  const { context, page } = await visitor()
  await page.evaluate(() => {
    document.cookie = 'nimi=Jüri; Path=/'
  })
  await page.reload()
  await expect(page.getByRole('heading', { name: 'Origin', level: 1 })).toBeVisible()
  // A new sign-in works with it too.
  await context.clearCookies({ name: '__Host-ruum_app' })
  await page.goto(`${origin}/köök ja aed.html`)
  await expect(page.getByRole('heading', { name: 'Köök ja aed', level: 1 })).toBeVisible()
  await context.close()
})
