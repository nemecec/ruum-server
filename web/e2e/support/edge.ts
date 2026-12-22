// A small TLS server that stands for the edge in front of the app gateway, and a Chromium that finds
// every app host behind it at port 443: the gateway's cookies are `Secure`, and app hosts are https.
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import http from 'node:http'
import https from 'node:https'
import type { AddressInfo } from 'node:net'
import path from 'node:path'
import { chromium, type Browser, type Page } from '@playwright/test'

/** `domain`: the apps domain, for example `ruumapps.localhost`; `work`: a folder for the key. */
export async function browserBehindEdge(
  gatewayPort: number,
  domain: string,
  work: string,
): Promise<{ browser: Browser; close: () => Promise<void> }> {
  fs.mkdirSync(work, { recursive: true })
  const [key, cert] = [path.join(work, 'key.pem'), path.join(work, 'cert.pem')]
  execFileSync(
    'openssl',
    ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '2', '-subj', '/CN=localhost', '-keyout', key, '-out', cert],
    { stdio: 'ignore' },
  )
  const edge = https.createServer({ key: fs.readFileSync(key), cert: fs.readFileSync(cert) }, (req, res) => {
    const to = http.request(
      { host: '127.0.0.1', port: gatewayPort, method: req.method, path: req.url, headers: req.headers },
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
  })
  await new Promise<void>((done) => edge.listen(0, '127.0.0.1', done))
  const browser = await chromium.launch({
    args: [
      '--ignore-certificate-errors',
      `--host-resolver-rules=MAP *.${domain} 127.0.0.1:${(edge.address() as AddressInfo).port}`,
    ],
  })
  return {
    browser,
    close: async () => {
      await browser.close()
      edge.closeAllConnections()
      edge.close()
    },
  }
}

/** What the page's origin keeps in the browser, by name. */
export async function kept(page: Page): Promise<string[]> {
  const cookies = (await page.context().cookies(page.url())).map((c) => `cookie ${c.name}`)
  const rest = await page.evaluate(async () => [
    ...Object.keys(localStorage).map((k) => `localStorage ${k}`),
    ...Object.keys(sessionStorage).map((k) => `sessionStorage ${k}`),
    ...(await indexedDB.databases()).map((d) => `database ${d.name}`),
    ...(await caches.keys()).map((k) => `cache ${k}`),
    ...(await navigator.serviceWorker.getRegistrations()).map((r) => `worker ${r.scope}`),
  ])
  return [...cookies, ...rest]
}
