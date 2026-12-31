import { useEffect, useState } from 'react'
import { publicClient, RuumApiError, unwrap, type Schemas } from '../api/client'
import { fragmentToken } from '../app/auth'

export type InvitationPreview = Schemas['InvitationPreview']

/** What the page knows of an invitation token (`previewInvitation`, C-9, decision 0003-6). */
export type PreviewState =
  | { kind: 'loading' }
  | { kind: 'found'; preview: InvitationPreview }
  /** The server does not know the token (`404`): it never existed, or it ended long ago. */
  | { kind: 'unknown' }
  /** The preview did not answer (network, `429`): the page works without it. */
  | { kind: 'failed' }

/**
 * The token of an invitation link in an address: the fragment (`#token=`), or `?token=` of old
 * mails. An empty string when the address has none.
 */
export function addressToken(address: { search: string; hash: string }): string {
  return fragmentToken(address.hash) || new URLSearchParams(address.search).get('token') || ''
}

/** Asks the server what the invitation of `token` is for. It needs no sign-in and changes nothing. */
export function useInvitationPreview(token: string): PreviewState {
  const [state, setState] = useState<{ token: string; value: PreviewState }>()
  useEffect(() => {
    if (!token) return
    let active = true
    unwrap(publicClient.POST('/v1/invitations/preview', { body: { token } }))
      .then((preview) => active && setState({ token, value: { kind: 'found', preview } }))
      .catch((e: unknown) => {
        if (!active) return
        const unknown = e instanceof RuumApiError && e.status === 404
        setState({ token, value: { kind: unknown ? 'unknown' : 'failed' } })
      })
    return () => {
      active = false
    }
  }, [token])
  if (!token) return { kind: 'unknown' }
  return state?.token === token ? state.value : { kind: 'loading' }
}

/**
 * The masked form of an email, as the server masks it (`k***@e***.ee`), to tell whether the
 * invitation went to the signed-in address.
 */
export function maskEmail(email: string): string {
  const first = (s: string) => {
    const c = [...s][0]
    return c ? `${c}***` : '***'
  }
  const at = email.trim().lastIndexOf('@')
  if (at < 0) return '***'
  const name = email.trim().slice(0, at)
  const domain = email.trim().slice(at + 1)
  const dot = domain.lastIndexOf('.')
  const host = dot >= 0 && dot < domain.length - 1 ? `${first(domain.slice(0, dot))}.${domain.slice(dot + 1)}` : first(domain)
  return `${first(name)}@${host}`
}
