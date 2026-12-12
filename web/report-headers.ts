// Response headers of the report page and the receipt page when Vite serves them (`npm run
// dev:server`, `npm run preview`, card U-4b). Caddy sets the same headers on the laptop stack and on
// staging (deploy/dev/caddy/Caddyfile, backlog T-238), but direct Vite serving skips Caddy: without
// these, the callback page's own script and style requests could send the full
// `/report/callback?code=...&state=...` address as `Referer` before React sets its `no-referrer`
// meta tag, and the pages could be framed.

/** The headers, the same as the Caddy route of `/report`, `/report/*` and `/r`. */
export const REPORT_PAGE_HEADERS: Readonly<Record<string, string>> = {
  'Referrer-Policy': 'no-referrer',
  'Content-Security-Policy': "frame-ancestors 'none'",
}

/** Whether a request path (with or without query) is `/report`, `/report/*` or `/r`. */
export function isReportPagePath(url: string | undefined): boolean {
  const path = (url ?? '').split(/[?#]/)[0]
  return path === '/report' || path.startsWith('/report/') || path === '/r'
}

/** A Connect middleware that adds {@link REPORT_PAGE_HEADERS} to the report and receipt pages. */
export function reportPageHeaders(
  req: { url?: string },
  res: { setHeader(name: string, value: string): unknown },
  next: () => void,
): void {
  if (isReportPagePath(req.url)) {
    for (const [name, value] of Object.entries(REPORT_PAGE_HEADERS)) res.setHeader(name, value)
  }
  next()
}
