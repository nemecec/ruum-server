// The report page (`/report` and `/report/callback`, card U-4b, docs/ux/apps/screens.md A13,
// journeys.md J21, backlog P-201).
//
// Runs on the platform origin in a top-level window so app code can never script the consent
// step or read the reporter's personal values. Handles:
// 1. Handoff initiation from `?app_origin=<origin>` (known Ruum app hosts proceed at once;
//    custom domains ask confirmation so arbitrary origins are never a silent open redirect).
// 2. Callback redemption (`/report/callback?code=...&state=...`): strips `code` and `state` from
//    the address bar immediately, sends `no-referrer`, and redeems the one-time code via
//    `POST /.ruum-report/v1/session`.
// 3. Preview (`GET /.ruum-report/v1/preview`), per-field privacy choices (explicit per shown
//    field, never `"*": "include"`), explicit notice that screenshots/drawings are not stored
//    yet and that backend records of the visit's traces may carry stand-ins for other people's
//    fields, and submission (`POST /.ruum-report/v1/reports`).
// 4. Confirmation handling both receipt shapes (`issue_id` for reporters who can see the issue;
//    `receipt_token` in `/r#<token>` otherwise).

import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type FormEvent } from 'react'
import { useLocation, useNavigate } from 'react-router'
import { RuumApiError } from '../../api/client'
import { browser } from '../../app/browser'
import { formatShortDate } from '../../components/format'
import { t } from '../../i18n'
import {
  Actions,
  AppMain,
  Badge,
  Brand,
  Button,
  ButtonLink,
  Card,
  Code,
  ErrorNote,
  Field,
  Fieldset,
  List,
  ListRow,
  Loading,
  Note,
  Page,
  Radio,
  Row,
  SecretBox,
  Select,
  Skeleton,
  Stack,
  Text,
  TextArea,
  TextInput,
  Toolbar,
  TopBar,
} from '../../ui'
import {
  buildExplicitChoices,
  buildHandoffUrl,
  clearHandoffStateCookie,
  createAppReport,
  createReportSession,
  detectReportContext,
  ERROR_REFERENCE_RE,
  generateHandoffState,
  HANDOFF_STATE_RE,
  previewAppReport,
  receiptUrlForToken,
  sanitizeRoute,
  setHandoffStateCookie,
  summarizePreviewFields,
  useNoReferrer,
  validateAppOrigin,
  type AppReportReceipt,
  type ReportChoice,
  type ReportContext,
  type ReportPreview,
  type ReportSession,
} from './api'

const HANDOFF_CTX_KEY = 'ruum.report.handoffCtx'

type StoredHandoffCtx = {
  route?: string
  appVersion?: string
  errorReference?: string
}

function saveHandoffCtx(ctx: StoredHandoffCtx): void {
  try {
    if (ctx.route || ctx.appVersion || ctx.errorReference) {
      sessionStorage.setItem(HANDOFF_CTX_KEY, JSON.stringify(ctx))
    } else {
      sessionStorage.removeItem(HANDOFF_CTX_KEY)
    }
  } catch {
    // Storage may be unavailable in private browsing; details still include browser and screen.
  }
}

function takeHandoffCtx(): StoredHandoffCtx {
  try {
    const raw = sessionStorage.getItem(HANDOFF_CTX_KEY)
    sessionStorage.removeItem(HANDOFF_CTX_KEY)
    if (!raw) return {}
    const parsed = JSON.parse(raw) as Record<string, unknown>
    const route = typeof parsed.route === 'string' ? sanitizeRoute(parsed.route) : undefined
    const appVersion = typeof parsed.appVersion === 'string' ? parsed.appVersion.trim().slice(0, 100) : undefined
    const errorReference =
      typeof parsed.errorReference === 'string' && ERROR_REFERENCE_RE.test(parsed.errorReference.trim())
        ? parsed.errorReference.trim()
        : undefined
    return { route, appVersion, errorReference }
  } catch {
    return {}
  }
}

function subscribeOnline(onChange: () => void) {
  window.addEventListener('online', onChange)
  window.addEventListener('offline', onChange)
  return () => {
    window.removeEventListener('online', onChange)
    window.removeEventListener('offline', onChange)
  }
}

function useOnline(): boolean {
  return useSyncExternalStore(
    subscribeOnline,
    () => navigator.onLine,
    () => true,
  )
}

type PageState =
  | { step: 'guide' }
  | { step: 'confirmOrigin'; origin: string; host: string; ctx: StoredHandoffCtx }
  | { step: 'starting' }
  | { step: 'redeeming' }
  | { step: 'ended'; appName?: string }
  | { step: 'rateLimited' }
  | { step: 'failed'; error: unknown }
  | { step: 'ready'; session: ReportSession; initialCtx: StoredHandoffCtx }
  | { step: 'done'; appName: string; receipt: AppReportReceipt }

export function ReportPage() {
  useNoReferrer()
  const location = useLocation()
  const navigate = useNavigate()
  const [state, setState] = useState<PageState>(() => {
    if (location.pathname === '/report/callback') return { step: 'redeeming' }
    const params = new URLSearchParams(location.search)
    const appOrigin = params.get('app_origin')
    if (!appOrigin) return { step: 'guide' }
    const check = validateAppOrigin(appOrigin)
    if (check.kind === 'invalid') return { step: 'guide' }
    const ctx: StoredHandoffCtx = {
      route: sanitizeRoute(params.get('route')),
      appVersion: params.get('app_version')?.trim().slice(0, 100) || undefined,
      errorReference:
        params.get('error_reference') && ERROR_REFERENCE_RE.test(params.get('error_reference')!.trim())
          ? params.get('error_reference')!.trim()
          : undefined,
    }
    if (check.kind === 'confirm') return { step: 'confirmOrigin', origin: check.origin, host: check.host, ctx }
    return { step: 'starting' }
  })

  const startedRef = useRef(false)
  // Whether the page is still shown. The redemption must survive the effect's re-run after
  // `navigate('/report')` (and StrictMode's second run): the code is spent on the first try, so a
  // cancelled first answer would leave the page waiting forever.
  const mountedRef = useRef(true)
  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  const beginHandoff = useCallback((origin: string, ctx: StoredHandoffCtx) => {
    saveHandoffCtx(ctx)
    const handoffState = generateHandoffState()
    setHandoffStateCookie(handoffState)
    browser.assign(buildHandoffUrl(origin, handoffState))
  }, [])

  useEffect(() => {
    if (startedRef.current) return

    if (location.pathname === '/report/callback') {
      startedRef.current = true
      const params = new URLSearchParams(location.search)
      const code = params.get('code') ?? ''
      const handoffState = params.get('state') ?? ''
      const initialCtx = takeHandoffCtx()

      // Remove `code` and `state` from the URL immediately (backlog P-201).
      if (typeof window !== 'undefined' && window.location.pathname.startsWith('/report') && window.location.search) {
        window.history.replaceState(null, '', '/report')
      }
      navigate('/report', { replace: true })

      if (!code || !HANDOFF_STATE_RE.test(handoffState)) {
        clearHandoffStateCookie()
        setState({ step: 'ended' })
        return
      }

      void createReportSession(code, handoffState).then(
        (session) => {
          if (mountedRef.current) setState({ step: 'ready', session, initialCtx })
        },
        (err) => {
          clearHandoffStateCookie()
          if (!mountedRef.current) return
          if (err instanceof RuumApiError) {
            if (err.status === 400 || err.status === 401 || err.status === 403) {
              setState({ step: 'ended' })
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
      return
    }

    if (state.step === 'starting') {
      startedRef.current = true
      const params = new URLSearchParams(location.search)
      const check = validateAppOrigin(params.get('app_origin'))
      if (check.kind === 'trusted') {
        const ctx: StoredHandoffCtx = {
          route: sanitizeRoute(params.get('route')),
          appVersion: params.get('app_version')?.trim().slice(0, 100) || undefined,
          errorReference:
            params.get('error_reference') && ERROR_REFERENCE_RE.test(params.get('error_reference')!.trim())
              ? params.get('error_reference')!.trim()
              : undefined,
        }
        beginHandoff(check.origin, ctx)
      } else {
        setState({ step: 'guide' })
      }
    }
  }, [location.pathname, location.search, navigate, state.step, beginHandoff])

  return (
    <>
      <TopBar>
        <Brand>{t('app.name')}</Brand>
      </TopBar>
      <AppMain>
        <Page narrow as="div">
          {state.step === 'guide' && (
            <Stack gap={3}>
              <h1>{t('report.guide.title')}</h1>
              <Text tone="muted">{t('report.guide.text')}</Text>
              <Actions align="start">
                <Button onClick={() => window.close()}>{t('report.done.close')}</Button>
              </Actions>
            </Stack>
          )}

          {state.step === 'confirmOrigin' && (
            <Card>
              <Stack gap={3}>
                <h1>{t('report.confirmOrigin.title')}</h1>
                <Text>{t('report.confirmOrigin.text', { host: state.host })}</Text>
                <Actions align="start">
                  <Button
                    variant="primary"
                    onClick={() => {
                      startedRef.current = true
                      setState({ step: 'starting' })
                      beginHandoff(state.origin, state.ctx)
                    }}
                  >
                    {t('report.confirmOrigin.continue')}
                  </Button>
                  <Button onClick={() => window.close()}>{t('report.done.close')}</Button>
                </Actions>
              </Stack>
            </Card>
          )}

          {(state.step === 'starting' || state.step === 'redeeming') && (
            <Loading label={state.step === 'starting' ? t('report.starting') : t('report.redeeming')} />
          )}

          {state.step === 'ended' && (
            <Stack gap={3}>
              <h1>{t('report.ended.title')}</h1>
              <Text tone="muted">
                {state.appName
                  ? t('report.ended.textApp', { app: state.appName })
                  : t('report.ended.text')}
              </Text>
              <Actions align="start">
                <Button onClick={() => window.close()}>{t('report.done.close')}</Button>
              </Actions>
            </Stack>
          )}

          {state.step === 'rateLimited' && (
            <Stack gap={3}>
              <h1>{t('report.rateLimited.title')}</h1>
              <Text tone="muted">{t('report.rateLimited.text')}</Text>
              <Actions align="start">
                <Button onClick={() => window.close()}>{t('report.done.close')}</Button>
              </Actions>
            </Stack>
          )}

          {state.step === 'failed' && (
            <Stack gap={3}>
              <h1>{t('report.failed.title')}</h1>
              <ErrorNote error={state.error} />
              <Actions align="start">
                <Button onClick={() => window.close()}>{t('report.done.close')}</Button>
              </Actions>
            </Stack>
          )}

          {state.step === 'ready' && (
            <ReportForm
              session={state.session}
              initialCtx={state.initialCtx}
              onEnded={() => setState({ step: 'ended', appName: state.session.app_name })}
              onRateLimited={() => setState({ step: 'rateLimited' })}
              onDone={(receipt) => setState({ step: 'done', appName: state.session.app_name, receipt })}
            />
          )}

          {state.step === 'done' && <ReportConfirmation appName={state.appName} receipt={state.receipt} />}
        </Page>
      </AppMain>
    </>
  )
}

function ReportForm({
  session,
  initialCtx,
  onEnded,
  onRateLimited,
  onDone,
}: {
  session: ReportSession
  initialCtx: StoredHandoffCtx
  onEnded: () => void
  onRateLimited: () => void
  onDone: (receipt: AppReportReceipt) => void
}) {
  const online = useOnline()
  const [description, setDescription] = useState('')
  const [descriptionError, setDescriptionError] = useState<string>()
  const [email, setEmail] = useState('')
  const [emailError, setEmailError] = useState<string>()
  const [errorRef, setErrorRef] = useState(initialCtx.errorReference ?? '')
  const [errorRefError, setErrorRefError] = useState<string>()

  const context = useMemo<ReportContext>(
    () => detectReportContext({ route: initialCtx.route, appVersion: initialCtx.appVersion }),
    [initialCtx.route, initialCtx.appVersion],
  )
  const hasContext = Object.keys(context).length > 0
  const [includeContext, setIncludeContext] = useState(hasContext)
  const [attachLogs, setAttachLogs] = useState(true)

  const [preview, setPreview] = useState<ReportPreview | null>(null)
  const [previewLoading, setPreviewLoading] = useState(true)
  const [previewError, setPreviewError] = useState<unknown>()
  const [chosen, setChosen] = useState<Map<string, ReportChoice>>(() => new Map())

  const [busy, setBusy] = useState(false)
  const [submitError, setSubmitError] = useState<unknown>()

  // The parent passes new callbacks on each render; the preview must not load again for that
  // (each load counts against the session's preview limit).
  const onEndedRef = useRef(onEnded)
  const onRateLimitedRef = useRef(onRateLimited)
  useEffect(() => {
    onEndedRef.current = onEnded
    onRateLimitedRef.current = onRateLimited
  })

  const loadPreview = useCallback(() => {
    setPreviewLoading(true)
    setPreviewError(undefined)
    let cancelled = false
    void previewAppReport(session.csrf_token).then(
      (data) => {
        if (cancelled) return
        setPreview(data)
        setPreviewLoading(false)
        // Initialise every shown personal field explicitly to the safe default (`pseudonymise`).
        const fields = summarizePreviewFields(data)
        setChosen((prev) => {
          const next = new Map<string, ReportChoice>()
          for (const f of fields) {
            const existing = prev.get(f.field)
            next.set(f.field, existing === 'include' && !f.canInclude ? 'pseudonymise' : existing ?? 'pseudonymise')
          }
          return next
        })
      },
      (err) => {
        if (cancelled) return
        setPreviewLoading(false)
        if (err instanceof RuumApiError) {
          if (err.status === 401 || err.status === 403) {
            onEndedRef.current()
            return
          }
          if (err.status === 429) {
            onRateLimitedRef.current()
            return
          }
        }
        setPreviewError(err)
      },
    )
    return () => {
      cancelled = true
    }
  }, [session.csrf_token])

  useEffect(() => loadPreview(), [loadPreview])

  const fields = useMemo(() => (preview ? summarizePreviewFields(preview) : []), [preview])
  const anyCanInclude = fields.some((f) => f.canInclude)
  const totalRecords = preview ? preview.records.length + preview.records_without_personal_fields : 0

  const allChoiceValue = useMemo<'' | ReportChoice>(() => {
    if (fields.length === 0) return ''
    const first = chosen.get(fields[0].field) ?? 'pseudonymise'
    return fields.every((f) => (chosen.get(f.field) ?? 'pseudonymise') === first) ? first : ''
  }, [fields, chosen])

  function applyChoiceToAll(value: string) {
    if (value !== 'include' && value !== 'pseudonymise' && value !== 'remove') return
    const next = new Map<string, ReportChoice>()
    for (const f of fields) {
      next.set(f.field, value === 'include' && !f.canInclude ? 'pseudonymise' : value)
    }
    setChosen(next)
  }

  function setFieldChoice(field: string, value: ReportChoice) {
    setChosen((prev) => {
      const next = new Map(prev)
      next.set(field, value)
      return next
    })
  }

  async function submit(e: FormEvent) {
    e.preventDefault()
    setDescriptionError(undefined)
    setEmailError(undefined)
    setErrorRefError(undefined)
    setSubmitError(undefined)

    const cleanDesc = description.trim()
    if (!cleanDesc) {
      setDescriptionError(t('report.description.empty'))
      return
    }
    if (cleanDesc.length > 5000) {
      setDescriptionError(t('report.description.tooLong'))
      return
    }
    const cleanEmail = email.trim()
    if (cleanEmail && !/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(cleanEmail)) {
      setEmailError(t('report.email.invalid'))
      return
    }
    // i18n-ignore: Crockford base32 error reference code (card ERR-1), uppercase ASCII only
    const cleanRef = errorRef.trim().toUpperCase()
    if (cleanRef && !ERROR_REFERENCE_RE.test(cleanRef)) {
      setErrorRefError(t('report.errorRef.invalid'))
      return
    }

    setBusy(true)
    try {
      const explicitChoices = attachLogs && fields.length > 0 ? buildExplicitChoices(fields, chosen) : undefined
      const receipt = await createAppReport(session.csrf_token, {
        description: cleanDesc,
        attachLogs,
        choices: explicitChoices,
        context: includeContext && hasContext ? context : null,
        email: cleanEmail || undefined,
        errorReference: cleanRef || undefined,
      })
      onDone(receipt)
    } catch (err) {
      setBusy(false)
      if (err instanceof RuumApiError) {
        if (err.status === 401 || err.status === 403) {
          onEnded()
          return
        }
        if (err.status === 429) {
          onRateLimited()
          return
        }
      }
      setSubmitError(err)
    }
  }

  const contextParts: string[] = []
  if (context.route) contextParts.push(t('report.details.page', { route: context.route }))
  if (context.browser) contextParts.push(context.browser)
  if (context.screen) contextParts.push(context.screen)
  if (context.app_version) contextParts.push(t('report.details.version', { version: context.app_version }))

  return (
    <Stack as="form" gap={5} noValidate onSubmit={(e) => void submit(e)}>
      <Stack gap={1}>
        <h1>{t('report.title', { app: session.app_name })}</h1>
        <Text tone="muted">{t('report.subtitle', { app: session.app_name })}</Text>
      </Stack>

      <Card aria-labelledby="report-step-1">
        <Stack gap={3}>
          <h2 id="report-step-1">{t('report.step1.heading')}</h2>
          <Field label={t('report.description.label')} error={descriptionError}>
            <TextArea
              required
              rows={5}
              maxLength={5000}
              placeholder={t('report.description.placeholder')}
              value={description}
              disabled={busy}
              onChange={(e) => {
                setDescription(e.target.value)
                if (descriptionError) setDescriptionError(undefined)
              }}
            />
          </Field>
          <Field label={t('report.errorRef.label')} hint={t('report.errorRef.hint')} error={errorRefError}>
            <TextInput
              width="sm"
              mono
              maxLength={10}
              placeholder={t('report.errorRef.placeholder')}
              value={errorRef}
              disabled={busy}
              onChange={(e) => {
                setErrorRef(e.target.value)
                if (errorRefError) setErrorRefError(undefined)
              }}
            />
          </Field>
        </Stack>
      </Card>

      <Card aria-labelledby="report-step-2">
        <Stack gap={4}>
          <Stack gap={1}>
            <h2 id="report-step-2">{t('report.step2.heading')}</h2>
            <Text tone="muted" size="sm">
              {t('report.step2.intro')}
            </Text>
          </Stack>

          <List>
            <ListRow block>
              <Text weight="strong" size="sm">
                {t('report.screenshot.label')}
              </Text>
              <Text tone="muted" size="sm">
                {t('report.screenshot.unavailable')}
              </Text>
            </ListRow>

            {hasContext && (
              <ListRow block>
                {includeContext ? (
                  <Toolbar>
                    <Stack gap={1}>
                      <Text weight="strong" size="sm">
                        {t('report.details.label')}
                      </Text>
                      <Text size="sm" tone="muted">
                        {contextParts.join(' · ')}
                      </Text>
                    </Stack>
                    <Button
                      size="sm"
                      disabled={busy}
                      aria-label={t('report.details.remove')}
                      onClick={() => setIncludeContext(false)}
                    >
                      {t('report.remove')}
                    </Button>
                  </Toolbar>
                ) : (
                  <Toolbar>
                    <Text size="sm" tone="muted">
                      {t('report.details.removed')}
                    </Text>
                    <Button size="sm" disabled={busy} onClick={() => setIncludeContext(true)}>
                      {t('report.putBack')}
                    </Button>
                  </Toolbar>
                )}
              </ListRow>
            )}

            <ListRow block>
              {!attachLogs ? (
                <Toolbar>
                  <Text size="sm" tone="muted">
                    {t('report.records.removed')}
                  </Text>
                  <Button size="sm" disabled={busy} onClick={() => setAttachLogs(true)}>
                    {t('report.putBack')}
                  </Button>
                </Toolbar>
              ) : (
                <Stack gap={3}>
                  <Toolbar>
                    <Text weight="strong" size="sm">
                      {t('report.records.label')}
                    </Text>
                    <Button
                      size="sm"
                      disabled={busy}
                      aria-label={t('report.records.remove')}
                      onClick={() => setAttachLogs(false)}
                    >
                      {t('report.remove')}
                    </Button>
                  </Toolbar>

                  {previewLoading && <Skeleton lines={3} label={t('report.records.loading')} />}

                  {!previewLoading && previewError !== undefined && (
                    <ErrorNote error={previewError} onRetry={() => loadPreview()} />
                  )}

                  {!previewLoading && preview && (
                    <Stack gap={3}>
                      <Text size="sm">
                        {totalRecords === 0
                          ? t('report.records.none')
                          : preview.records.length === 0
                            ? t('report.records.noPersonal', { total: totalRecords })
                            : t('report.records.summary', {
                                total: totalRecords,
                                personal: preview.records.length,
                              })}
                      </Text>

                      <Note tone="info">
                        <Stack gap={1}>
                          <Text size="sm">{t('report.records.ownVisit')}</Text>
                          <Text size="sm">{t('report.records.backendStandIns')}</Text>
                        </Stack>
                      </Note>

                      {fields.length > 0 && (
                        <Stack gap={3}>
                          {!preview.raw_copy && (
                            <Text size="sm" tone="muted">
                              {t('report.records.notKeptReason', { app: session.app_name })}
                            </Text>
                          )}

                          <Field label={t('report.records.forAll')}>
                            <Select
                              width="auto"
                              value={allChoiceValue}
                              disabled={busy}
                              onChange={(e) => applyChoiceToAll(e.target.value)}
                            >
                              <option value="">{t('report.records.forAllMixed')}</option>
                              <option value="include" disabled={!anyCanInclude}>
                                {t('report.choice.include')}
                              </option>
                              <option value="pseudonymise">{t('report.choice.pseudonymise')}</option>
                              <option value="remove">{t('report.choice.remove')}</option>
                            </Select>
                          </Field>

                          <Text size="sm" tone="muted">
                            {t('report.choice.help')}
                          </Text>

                          <List aria-label={t('report.records.personalFields')}>
                            {fields.map((f) => {
                              const picked = chosen.get(f.field) ?? 'pseudonymise'
                              return (
                                <ListRow key={f.field} block>
                                  <Stack gap={2}>
                                    <Row justify="between" gap={2}>
                                      <Code>{f.field}</Code>
                                      {f.values.length > 0 ? (
                                        <Text as="span" size="sm">
                                          {f.values.join(', ')}
                                        </Text>
                                      ) : (
                                        <Text as="span" size="sm" tone="muted">
                                          {t('report.field.notKept')}
                                        </Text>
                                      )}
                                    </Row>
                                    <Fieldset plain legend={t('report.field.legend', { field: f.field })}>
                                      <Row gap={3}>
                                        <Radio
                                          name={`choice-${f.field}`}
                                          value="include"
                                          checked={picked === 'include'}
                                          disabled={!f.canInclude || busy}
                                          label={t('report.choice.include')}
                                          onChange={() => setFieldChoice(f.field, 'include')}
                                        />
                                        <Radio
                                          name={`choice-${f.field}`}
                                          value="pseudonymise"
                                          checked={picked === 'pseudonymise'}
                                          disabled={busy}
                                          label={t('report.choice.pseudonymise')}
                                          onChange={() => setFieldChoice(f.field, 'pseudonymise')}
                                        />
                                        <Radio
                                          name={`choice-${f.field}`}
                                          value="remove"
                                          checked={picked === 'remove'}
                                          disabled={busy}
                                          label={t('report.choice.remove')}
                                          onChange={() => setFieldChoice(f.field, 'remove')}
                                        />
                                      </Row>
                                    </Fieldset>
                                    {preview.raw_copy && !f.canInclude && (
                                      <Text size="sm" tone="muted">
                                        {t('report.field.noRawCopy')}
                                      </Text>
                                    )}
                                  </Stack>
                                </ListRow>
                              )
                            })}
                          </List>
                        </Stack>
                      )}

                      {preview.records.length > 0 && (
                        <details>
                          <summary>{t('report.records.showPreview', { n: preview.records.length })}</summary>
                          <List aria-label={t('report.records.previewList')}>
                            {preview.records.map((rec, idx) => (
                              <ListRow key={`${rec.at}-${idx}`} block>
                                <Row gap={2}>
                                  <Text as="span" size="sm" tone="muted">
                                    {formatShortDate(rec.at)}
                                  </Text>
                                  <Badge tone={rec.level === 'error' || rec.level === 'fatal' ? 'danger' : 'neutral'}>
                                    {rec.level}
                                  </Badge>
                                </Row>
                                {rec.template && <Text size="sm">{rec.template}</Text>}
                                <Row gap={2}>
                                  {rec.personal_fields.map((pf) => (
                                    <Code key={pf.field}>{pf.field}</Code>
                                  ))}
                                </Row>
                              </ListRow>
                            ))}
                          </List>
                        </details>
                      )}
                    </Stack>
                  )}
                </Stack>
              )}
            </ListRow>
          </List>
        </Stack>
      </Card>

      <Card aria-labelledby="report-step-3">
        <Stack gap={3}>
          <h2 id="report-step-3">{t('report.step3.heading')}</h2>
          <Field label={t('report.email.label')} hint={t('report.email.hint')} error={emailError}>
            <TextInput
              type="email"
              autoComplete="email"
              placeholder={t('report.email.placeholder')}
              value={email}
              disabled={busy}
              onChange={(e) => {
                setEmail(e.target.value)
                if (emailError) setEmailError(undefined)
              }}
            />
          </Field>

          {!online && (
            <Note tone="warning" role="status">
              {t('report.offline')}
            </Note>
          )}

          {submitError !== undefined && <ErrorNote error={submitError} />}

          <Actions>
            <Button
              type="submit"
              variant="primary"
              disabled={busy || !online || (attachLogs && previewLoading)}
              busy={busy}
            >
              {busy ? t('report.sending') : t('report.send')}
            </Button>
          </Actions>
        </Stack>
      </Card>
    </Stack>
  )
}

function ReportConfirmation({ appName, receipt }: { appName: string; receipt: AppReportReceipt }) {
  const issueId = typeof receipt.issue_id === 'string' && receipt.issue_id ? receipt.issue_id : null
  const receiptToken = typeof receipt.receipt_token === 'string' && receipt.receipt_token ? receipt.receipt_token : null

  return (
    <Card>
      <Stack gap={4}>
        <h1>{t('report.done.title')}</h1>

        {issueId ? (
          <>
            <Text>{t('report.done.member', { app: appName })}</Text>
            <Actions align="start">
              <ButtonLink variant="primary" to={`/issues/${encodeURIComponent(issueId)}`}>
                {t('report.done.openIssue')}
              </ButtonLink>
              <Button onClick={() => window.close()}>{t('report.done.close')}</Button>
            </Actions>
          </>
        ) : receiptToken ? (
          <>
            <Text>{t('report.done.visitor')}</Text>
            <SecretBox
              label={t('report.done.receiptLink')}
              secret={receiptUrlForToken(receiptToken)}
              note={t('report.done.receiptOnce')}
            />
            <Actions align="start">
              <ButtonLink variant="primary" to={`/r#${encodeURIComponent(receiptToken)}`}>
                {t('report.done.openReceipt')}
              </ButtonLink>
              <Button onClick={() => window.close()}>{t('report.done.close')}</Button>
            </Actions>
          </>
        ) : (
          <>
            <Text>{t('report.done.generic')}</Text>
            <Actions align="start">
              <Button onClick={() => window.close()}>{t('report.done.close')}</Button>
            </Actions>
          </>
        )}
      </Stack>
    </Card>
  )
}
