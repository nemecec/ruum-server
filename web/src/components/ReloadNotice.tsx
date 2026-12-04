import { useEffect, useRef, useState } from 'react'
import { useLocation } from 'react-router'
import { browser } from '../app/browser'
import { fetchLiveVersion, reloadHeld, WEB_VERSION } from '../app/version'
import { Banner, Button } from '../ui'
import { t } from '../i18n'

/** How often an open tab asks for the live version (also when the tab comes back into view). */
export const CHECK_EVERY_MS = 5 * 60_000
/** The shortest time between two checks (focus and visibility come in bursts). */
const MIN_GAP_MS = 5_000

/**
 * The reload notice (design 12.7, decision 42; card APP-1): when the edge serves another release of
 * the web app than the one in this tab, "A new version of Ruum is ready" with Reload. Nothing is
 * forced: the tab reloads by itself only at the next page change, and not while uploads run
 * ([`holdReload`]). The check runs every few minutes and when the tab comes back into view, never
 * at the start (the page that just loaded is the live one).
 */
export function ReloadNotice() {
  const [ready, setReady] = useState(false)
  const { pathname } = useLocation()
  const seen = useRef(pathname)

  useEffect(() => {
    if (ready) return
    let stopped = false
    let last = 0
    const check = () => {
      const now = Date.now()
      if (now - last < MIN_GAP_MS) return
      last = now
      void fetchLiveVersion().then((live) => {
        if (!stopped && live !== null && live !== WEB_VERSION) setReady(true)
      })
    }
    const onVisible = () => {
      if (document.visibilityState === 'visible') check()
    }
    const timer = window.setInterval(check, CHECK_EVERY_MS)
    window.addEventListener('focus', onVisible)
    document.addEventListener('visibilitychange', onVisible)
    return () => {
      stopped = true
      window.clearInterval(timer)
      window.removeEventListener('focus', onVisible)
      document.removeEventListener('visibilitychange', onVisible)
    }
  }, [ready])

  // The next page change loads the new release (the new address is already in the location).
  useEffect(() => {
    if (pathname === seen.current) return
    seen.current = pathname
    if (ready && !reloadHeld()) browser.reload()
  }, [pathname, ready])

  if (!ready) return null
  return (
    <Banner>
      {t('shell.newVersion')}{' '}
      <Button size="sm" onClick={() => browser.reload()}>
        {t('shell.newVersion.reload')}
      </Button>
    </Banner>
  )
}
