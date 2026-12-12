// Redirects `/issues/:issueId` (from the report confirmation page for signed-in reporters who
// can see the issue in Ruum) to `/t/<tenantId>/issues/:issueId` by finding which of the caller's
// spaces holds the issue.

import { useEffect, useState } from 'react'
import { Navigate, useParams } from 'react-router'
import { client, RuumApiError, unwrap } from '../../api/client'
import { tenantPath } from '../../app/tenant'
import { useSession } from '../../app/useSession'
import { t } from '../../i18n'
import { ErrorNote, Loading, Page } from '../../ui'
import { NotFoundPage } from '../NotFound'

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

type State =
  | { step: 'finding' }
  | { step: 'found'; tenantId: string }
  | { step: 'notFound' }
  | { step: 'failed'; error: unknown }

export function IssueRedirectPage() {
  const { issueId = '' } = useParams()
  const { tenants } = useSession()
  const valid = UUID_RE.test(issueId)
  const [state, setState] = useState<State>(valid ? { step: 'finding' } : { step: 'notFound' })

  useEffect(() => {
    if (!valid) return
    let cancelled = false
    void (async () => {
      for (const m of tenants) {
        try {
          await unwrap(
            client.GET('/v1/issues/{node_id}', {
              params: {
                path: { node_id: issueId },
                header: { 'Ruum-Tenant': m.tenant.id },
              },
            }),
          )
          if (!cancelled) setState({ step: 'found', tenantId: m.tenant.id })
          return
        } catch (err) {
          if (err instanceof RuumApiError && (err.status === 404 || err.status === 403)) {
            continue
          }
          if (!cancelled) setState({ step: 'failed', error: err })
          return
        }
      }
      if (!cancelled) setState({ step: 'notFound' })
    })()
    return () => {
      cancelled = true
    }
  }, [issueId, tenants, valid])

  if (state.step === 'found') {
    return <Navigate to={tenantPath(state.tenantId, 'issues', issueId)} replace />
  }
  if (state.step === 'notFound') return <NotFoundPage />
  if (state.step === 'failed') {
    return (
      <Page narrow>
        <ErrorNote error={state.error} />
      </Page>
    )
  }
  return (
    <Page narrow>
      <Loading label={t('issues.opening')} />
    </Page>
  )
}
