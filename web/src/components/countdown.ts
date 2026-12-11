// Countdowns of requests that wait for a person ("23 h 57 min left"): the database requests and the
// publish approvals of apps.

import { useEffect, useState } from 'react'
import { t } from '../i18n'

/** The time between now and `iso` as "23 h 57 min" (never below 0 min). */
export function timeLeft(iso: string, now: number): string {
  const total = Math.max(0, Math.floor((new Date(iso).getTime() - now) / 60000))
  return t('database.duration', { hours: Math.floor(total / 60), minutes: total % 60 })
}

/** The time now, renewed every `ms`, for countdowns ("58 min left"). */
export function useNow(ms = 30_000): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), ms)
    return () => clearInterval(id)
  }, [ms])
  return now
}
