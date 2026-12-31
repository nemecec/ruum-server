// The receipt page (`/r#<token>`, card U-4b, docs/ux/apps/screens.md A14, journeys.md J21).
//
// Public, reduced shell, no sign-in required. Reads the receipt token strictly from the URL
// fragment (`#`), sends it only in POST bodies (`resolveIssueReceipt`, `decideIssueReveal`),
// never puts it in a URL path, query string, `document.title`, or log, and sets `no-referrer`.
// The page keeps the token in memory and at once replaces the address with a bare `/r`, so the
// token is not kept in the browser history for the receipt's lifetime (review of U-4b): the link
// in the email or the one the reporter saved still opens the receipt later.
// Shows the report's status stepper, any open reveal requests from the team (with Allow / Don't
// allow per field), and the reporter's current choices (with "Allow after all" while the raw
// copy hold is active).

import { useCallback, useEffect, useState } from 'react'
import { useLocation, useNavigate } from 'react-router'
import { RuumApiError } from '../../api/client'
import { formatDay, formatWhenInline } from '../../components/format'
import { t } from '../../i18n'
import {
  Actions,
  AppMain,
  Badge,
  Brand,
  Button,
  Card,
  Code,
  ErrorNote,
  List,
  ListRow,
  Loading,
  Note,
  Notice,
  Page,
  Row,
  Stack,
  Step,
  Stepper,
  Text,
  Toolbar,
  TopBar,
  type BadgeTone,
  type StepState,
  revealHidden,
  shownName,
} from '../../ui'
import {
  decideIssueReveal,
  readFragmentToken,
  resolveIssueReceipt,
  useNoReferrer,
  type IssueReceipt,
} from './api'

type ReceiptState =
  | { step: 'loading' }
  | { step: 'notFound' }
  | { step: 'rateLimited' }
  | { step: 'failed'; error: unknown }
  | { step: 'ready'; receipt: IssueReceipt }

function statusBadgeTone(status: IssueReceipt['status']): BadgeTone {
  switch (status) {
    case 'closed':
      return 'success'
    case 'in_progress':
    case 'regressed':
      return 'primary'
    default:
      return 'neutral'
  }
}

function stepStates(status: IssueReceipt['status']): [StepState, StepState, StepState] {
  if (status === 'closed') return ['done', 'done', 'done']
  if (status === 'in_progress' || status === 'regressed') return ['done', 'running', 'pending']
  return ['running', 'pending', 'pending']
}

function decisionErrorText(err: unknown): string | undefined {
  if (!(err instanceof RuumApiError)) return undefined
  if (err.status === 429 || err.code === 'rate_limited') return t('receipt.rateLimited.text')
  if (err.code === 'conflict') {
    if (err.hint === 'decision_changed') return t('receipt.error.decisionChanged')
    if (err.hint === 'raw_copy_gone') return t('receipt.valuesGone')
    if (err.hint === 'field_removed') return t('receipt.error.fieldRemoved')
  }
  return undefined
}

export function ReceiptPage() {
  useNoReferrer()
  // The token comes from the URL fragment only: never from a URL path or query, never logged.
  const { hash } = useLocation()
  const navigate = useNavigate()
  const [token, setToken] = useState(() => readFragmentToken(hash))
  const [tokenHash, setTokenHash] = useState(hash)
  // Another receipt link opened in this tab (a new fragment) replaces the token.
  if (hash && hash !== tokenHash) {
    setTokenHash(hash)
    setToken(readFragmentToken(hash))
  }
  useEffect(() => {
    // The address loses the fragment without a new history entry.
    if (hash) navigate({ pathname: '/r', search: '', hash: '' }, { replace: true })
  }, [hash, navigate])
  // A new token mounts a new receipt view: answers that arrive late for the old token (a load, a
  // retry, a decision) go to the unmounted view and are dropped, so receipts never mix.
  return <ReceiptForToken key={token} token={token} />
}

function ReceiptForToken({ token }: { token: string }) {
  const validToken = token.length >= 20 && token.length <= 200

  const [state, setState] = useState<ReceiptState>(validToken ? { step: 'loading' } : { step: 'notFound' })

  const load = useCallback(() => {
    if (!validToken) {
      setState({ step: 'notFound' })
      return () => {}
    }
    setState({ step: 'loading' })
    let cancelled = false
    void resolveIssueReceipt(token).then(
      (receipt) => {
        if (!cancelled) setState({ step: 'ready', receipt })
      },
      (err) => {
        if (cancelled) return
        if (err instanceof RuumApiError) {
          if (err.status === 404) {
            setState({ step: 'notFound' })
            return
          }
          if (err.status === 429) {
            setState({ step: 'rateLimited' })
            return
          }
        }
        setState({ step: 'failed', error: err })
      },
    )
    return () => {
      cancelled = true
    }
  }, [token, validToken])

  useEffect(() => load(), [load])

  return (
    <>
      <TopBar>
        <Brand>{t('app.name')}</Brand>
      </TopBar>
      <AppMain>
        <Page narrow as="div">
          {state.step === 'loading' && <Loading label={t('receipt.loading')} />}

          {state.step === 'notFound' && (
            <Stack gap={3}>
              <h1>{t('receipt.notFound.title')}</h1>
              <Text tone="muted">{t('receipt.notFound.text')}</Text>
            </Stack>
          )}

          {state.step === 'rateLimited' && (
            <Stack gap={3}>
              <h1>{t('receipt.rateLimited.title')}</h1>
              <Text tone="muted">{t('receipt.rateLimited.text')}</Text>
              <Actions align="start">
                <Button onClick={() => load()}>{t('common.tryAgain')}</Button>
              </Actions>
            </Stack>
          )}

          {state.step === 'failed' && (
            <Stack gap={3}>
              <h1>{t('receipt.failed.title')}</h1>
              <ErrorNote error={state.error} />
              <Actions align="start">
                <Button onClick={() => load()}>{t('common.tryAgain')}</Button>
              </Actions>
            </Stack>
          )}

          {state.step === 'ready' && (
            <ReceiptView
              token={token}
              receipt={state.receipt}
              onUpdated={(next) => setState({ step: 'ready', receipt: next })}
              onNotFound={() => setState({ step: 'notFound' })}
              onReload={() => load()}
            />
          )}
        </Page>
      </AppMain>
    </>
  )
}

function ReceiptView({
  token,
  receipt,
  onUpdated,
  onNotFound,
  onReload,
}: {
  token: string
  receipt: IssueReceipt
  onUpdated: (next: IssueReceipt) => void
  onNotFound: () => void
  onReload: () => void
}) {
  const [busyField, setBusyField] = useState<string | null>(null)
  const [decisionError, setDecisionError] = useState<unknown>()
  const [decisionNotice, setDecisionNotice] = useState<string | null>(null)
  const [editingChoices, setEditingChoices] = useState(false)

  const rawCopyUntil = receipt.raw_copy_until
  const rawCopyAvailable = Boolean(rawCopyUntil && Date.parse(rawCopyUntil) > Date.now())
  const hasChangeableChoices = receipt.choices.some((c) => c.choice === 'pseudonymise')
  const [s1, s2, s3] = stepStates(receipt.status)

  async function decide(requestId: string | undefined, field: string, choice: 'allow' | 'refuse') {
    setBusyField(`${requestId ?? 'self'}:${field}`)
    setDecisionError(undefined)
    setDecisionNotice(null)
    try {
      const updated = await decideIssueReveal({
        token,
        ...(requestId ? { request_id: requestId } : {}),
        fields: [{ field, choice }],
      })
      onUpdated(updated)
      setDecisionNotice(
        choice === 'allow'
          ? t('receipt.requests.afterAllow', { field: shownName(field) })
          : t('receipt.requests.afterRefuse', { field: shownName(field) }),
      )
    } catch (err) {
      if (err instanceof RuumApiError && err.status === 404) {
        onNotFound()
        return
      }
      setDecisionError(err)
      if (err instanceof RuumApiError && err.code === 'conflict' && (err.hint === 'decision_changed' || err.hint === 'raw_copy_gone')) {
        onReload()
      }
    } finally {
      setBusyField(null)
    }
  }

  const busy = busyField !== null

  return (
    <Stack gap={5}>
      <Stack gap={1}>
        <h1>{t('receipt.title', { title: revealHidden(receipt.issue_title) })}</h1>
        <Text tone="muted" size="sm">
          {t('receipt.subtitle')}
        </Text>
      </Stack>

      <Card aria-labelledby="receipt-status-heading">
        <Stack gap={3}>
          <Toolbar>
            <h2 id="receipt-status-heading">{t('receipt.status.heading')}</h2>
            <Badge tone={statusBadgeTone(receipt.status)}>
              {t('receipt.status.label', { status: shownName(receipt.status) })}
            </Badge>
          </Toolbar>

          <Stepper label={t('receipt.status.stepperLabel')}>
            <Step
              n={1}
              state={s1}
              stateLabel={t('receipt.stepState', { state: s1 })}
              name={t('receipt.status.received')}
              current={receipt.status === 'open'}
            />
            <Step
              n={2}
              state={s2}
              stateLabel={t('receipt.stepState', { state: s2 })}
              name={t('receipt.status.inProgress')}
              current={receipt.status === 'in_progress' || receipt.status === 'regressed'}
            />
            <Step
              n={3}
              state={s3}
              stateLabel={t('receipt.stepState', { state: s3 })}
              name={t('receipt.status.closed')}
              current={receipt.status === 'closed'}
            />
          </Stepper>

          {receipt.status === 'closed' && <Note tone="success">{t('receipt.status.closedNote')}</Note>}
        </Stack>
      </Card>

      {decisionNotice && <Notice text={decisionNotice} />}
      {decisionError !== undefined && (
        <ErrorNote error={decisionError} text={decisionErrorText(decisionError)} onRetry={onReload} />
      )}

      {receipt.reveal_requests.length > 0 && (
        <Card aria-labelledby="receipt-requests-heading">
          <Stack gap={4}>
            <h2 id="receipt-requests-heading">{t('receipt.requests.heading')}</h2>
            {receipt.reveal_requests.map((req) => (
              <Stack key={req.id} gap={3}>
                <Text size="sm" tone="muted">
                  {t('receipt.requests.asked', { when: formatWhenInline(req.created_at) })}
                </Text>
                <Stack gap={1}>
                  <Text size="sm" weight="strong">
                    {t('receipt.requests.reasonLabel')}
                  </Text>
                  <Note tone="info">
                    <Text size="sm">{revealHidden(req.reason)}</Text>
                  </Note>
                </Stack>
                <List aria-label={t('receipt.requests.fieldsLabel')}>
                  {req.fields.map((f) => (
                    <ListRow key={f.field}>
                      <Row justify="between" gap={2}>
                        <Code>{shownName(f.field)}</Code>
                        {f.state === 'pending' ? (
                          <Actions>
                            <Button
                              size="sm"
                              disabled={busy}
                              busy={busyField === `${req.id}:${f.field}`}
                              onClick={() => void decide(req.id, f.field, 'refuse')}
                            >
                              {t('receipt.requests.refuse')}
                            </Button>
                            <Button
                              size="sm"
                              variant="primary"
                              disabled={busy || !rawCopyAvailable}
                              busy={busyField === `${req.id}:${f.field}`}
                              onClick={() => void decide(req.id, f.field, 'allow')}
                            >
                              {t('receipt.requests.allow')}
                            </Button>
                          </Actions>
                        ) : f.state === 'allowed' ? (
                          <Badge tone="success">{t('receipt.requests.allowed')}</Badge>
                        ) : (
                          <Badge tone="neutral">{t('receipt.requests.refused')}</Badge>
                        )}
                      </Row>
                    </ListRow>
                  ))}
                </List>
                {!rawCopyAvailable && (
                  <Text size="sm" tone="muted">
                    {t('receipt.valuesGone')}
                  </Text>
                )}
              </Stack>
            ))}
          </Stack>
        </Card>
      )}

      <Card aria-labelledby="receipt-shared-heading">
        <Stack gap={3}>
          <Toolbar>
            <h2 id="receipt-shared-heading">{t('receipt.shared.heading')}</h2>
            {rawCopyAvailable && hasChangeableChoices && (
              <Button size="sm" disabled={busy} onClick={() => setEditingChoices((v) => !v)}>
                {editingChoices ? t('receipt.shared.done') : t('receipt.shared.change')}
              </Button>
            )}
          </Toolbar>

          {receipt.choices.length === 0 ? (
            <Text tone="muted" size="sm">
              {t('receipt.shared.none')}
            </Text>
          ) : (
            <List aria-label={t('receipt.shared.heading')}>
              {receipt.choices.map((c) => (
                <ListRow key={c.field}>
                  <Row justify="between" gap={2}>
                    <Row gap={2}>
                      <Code>{shownName(c.field)}</Code>
                      <Badge tone={c.choice === 'include' ? 'primary' : 'neutral'}>
                        {t('receipt.choice.label', { choice: shownName(c.choice) })}
                      </Badge>
                    </Row>
                    {editingChoices && rawCopyAvailable && c.choice === 'pseudonymise' && (
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={busy}
                        busy={busyField === `self:${c.field}`}
                        onClick={() => void decide(undefined, c.field, 'allow')}
                      >
                        {t('receipt.shared.allowField', { field: shownName(c.field) })}
                      </Button>
                    )}
                  </Row>
                </ListRow>
              ))}
            </List>
          )}

          {rawCopyAvailable && rawCopyUntil ? (
            <Text size="sm" tone="muted">
              {t('receipt.changeWindow', { date: formatDay(rawCopyUntil) })}
            </Text>
          ) : (
            <Text size="sm" tone="muted">
              {t('receipt.valuesGone')}
            </Text>
          )}
        </Stack>
      </Card>
    </Stack>
  )
}
