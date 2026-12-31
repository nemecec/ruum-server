// Template setup progress page (cards L-2, U-4c; docs/ux/apps/screens.md A2):
// polls `getTemplateSetup?wait=30` while the setup runs, renders each step in a Stepper,
// links to the created project and app when done (listing any open role placeholders), and
// shows a clear failure state with what was created when a step fails.

import { useEffect, useState } from 'react'
import { Link, useLocation, useParams } from 'react-router'
import { useApi } from '../../api/useApi'
import { tenantPath, useTenant } from '../../app/tenant'
import { t } from '../../i18n'
import {
  Actions,
  Badge,
  Breadcrumbs,
  ButtonLink,
  Card,
  Crumb,
  CurrentCrumb,
  ErrorNote,
  List,
  ListRow,
  Note,
  PageBody,
  revealHidden,
  Row,
  shownName,
  Skeleton,
  Stack,
  Step,
  Stepper,
  Text,
  Toolbar,
  type BadgeTone,
} from '../../ui'
import { getTemplateSetup, shownTemplateVersion, templatesPath, type TemplateSetup, type TemplateSetupStep } from './api'

export type TemplateSetupPageState = {
  setup?: TemplateSetup
  templateName?: string
  projectName?: string
}

const stateTone: Record<TemplateSetup['state'], BadgeTone> = {
  running: 'primary',
  done: 'success',
  failed: 'danger',
}

function stepLabel(step: TemplateSetupStep): string {
  return t('templates.setup.step', { kind: step.kind, name: shownName(step.name) })
}

function useLiveSetup(setupId: string, initial: TemplateSetup | undefined) {
  const state = useApi(() => getTemplateSetup(setupId), [setupId])
  const own = state.data?.id === setupId ? state.data : undefined
  const [latest, setLatest] = useState<{ base: TemplateSetup | undefined; setup: TemplateSetup } | undefined>()
  const shown = latest && latest.base === own && latest.setup.id === setupId ? latest.setup : (own ?? initial)
  const running = shown?.state === 'running'
  const [pollError, setPollError] = useState<unknown>()

  useEffect(() => {
    if (!running) return
    const controller = new AbortController()
    let stop = false
    void (async () => {
      while (!stop) {
        try {
          const next = await getTemplateSetup(setupId, 30, controller.signal)
          if (stop) return
          setPollError(undefined)
          setLatest({ base: own, setup: next })
          if (next.state !== 'running') return
        } catch (err) {
          if (stop || controller.signal.aborted) return
          setPollError(err)
          await new Promise((r) => setTimeout(r, 3000))
        }
      }
    })()
    return () => {
      stop = true
      controller.abort()
    }
  }, [setupId, running, own])

  return { setup: shown, error: state.error, pollError, reload: state.reload }
}

export function TemplateSetupPage() {
  const { setupId = '' } = useParams()
  const { tenant } = useTenant()
  const passed = useLocation().state as TemplateSetupPageState | null
  const initial = passed?.setup?.id === setupId ? passed.setup : undefined
  const live = useLiveSetup(setupId, initial)
  const setup = live.setup

  const givenName = passed?.projectName ?? setup?.steps.find((s) => s.kind === 'folder')?.name
  const projectName = givenName === undefined ? t('templates.setup.defaultProject') : shownName(givenName)
  const templateLabel = shownName(passed?.templateName ?? setup?.template_id ?? '')

  if (!setup && live.error) {
    return (
      <PageBody>
        <ErrorNote error={live.error} onRetry={live.reload} />
      </PageBody>
    )
  }

  if (!setup) {
    return (
      <PageBody>
        <Skeleton lines={5} />
      </PageBody>
    )
  }

  const appStep = setup.steps.find((s) => s.kind === 'app' && s.node_id)
  const heading =
    setup.state === 'done'
      ? t('templates.setup.doneTitle', { name: projectName })
      : setup.state === 'failed'
        ? t('templates.setup.failedTitle', { name: projectName })
        : t('templates.setup.runningTitle', { name: projectName })

  return (
    <PageBody>
      <Stack gap={4}>
        <Breadcrumbs>
          <Crumb>
            <Link to={tenantPath(tenant.id, 'files')}>{t('shell.nav.files')}</Link>
          </Crumb>
          <Crumb>
            <Link to={templatesPath(tenant.id)}>{t('templates.title')}</Link>
          </Crumb>
          <CurrentCrumb>{projectName}</CurrentCrumb>
        </Breadcrumbs>

        <Toolbar>
          <Row gap={3}>
            <h1>{heading}</h1>
            <span role="status">
              <Badge tone={stateTone[setup.state]}>{t('templates.setup.state', { state: shownName(setup.state) })}</Badge>
            </span>
          </Row>
        </Toolbar>

        <Text tone="muted" size="sm">
          {t('templates.setup.subtitle', { template: templateLabel, version: shownTemplateVersion(setup.template_version) })}
        </Text>

        <ErrorNote error={live.pollError} />

        <Card aria-labelledby="setup-steps-heading">
          <Stack gap={4}>
            <h2 id="setup-steps-heading">{t('templates.setup.stepsLabel')}</h2>
            <Stepper label={t('templates.setup.stepsLabel')}>
              {setup.steps.map((step, idx) => (
                <Step
                  key={`${step.kind}-${step.name}-${idx}`}
                  n={idx + 1}
                  state={step.state}
                  stateLabel={t('templates.setup.stepState', { state: shownName(step.state) })}
                  name={stepLabel(step)}
                  current={step.state === 'running'}
                >
                  {step.message && (
                    <Note tone={step.state === 'failed' ? 'danger' : 'info'}>{revealHidden(step.message)}</Note>
                  )}
                </Step>
              ))}
            </Stepper>

            {setup.state === 'running' && (
              <Text tone="muted" size="sm">
                {t('templates.setup.leaveNote')}
              </Text>
            )}

            {setup.state === 'done' && (
              <Stack gap={3}>
                <Note tone="success">{t('templates.setup.doneNote')}</Note>
                {setup.open_placeholders.length > 0 && (
                  <Note tone="warning">
                    <Stack gap={2}>
                      <List aria-label={t('templates.setup.openPlaceholdersLabel')}>
                        {setup.open_placeholders.map((role) => (
                          <ListRow key={role}>
                            <Text as="span">{t('templates.setup.openPlaceholder', { role: shownName(role) })}</Text>
                          </ListRow>
                        ))}
                      </List>
                      {appStep?.node_id && (
                        <Actions align="start">
                          <ButtonLink size="sm" to={tenantPath(tenant.id, 'apps', appStep.node_id, 'settings')}>
                            {t('templates.setup.choosePeople')}
                          </ButtonLink>
                        </Actions>
                      )}
                    </Stack>
                  </Note>
                )}
                <Actions align="start">
                  {appStep?.node_id && (
                    <ButtonLink variant="primary" to={tenantPath(tenant.id, 'apps', appStep.node_id)}>
                      {t('templates.setup.openApp')}
                    </ButtonLink>
                  )}
                  <ButtonLink
                    variant={appStep?.node_id ? 'secondary' : 'primary'}
                    to={tenantPath(tenant.id, 'files', setup.project_id)}
                  >
                    {t('templates.setup.goToProject')}
                  </ButtonLink>
                </Actions>
              </Stack>
            )}

            {setup.state === 'failed' && (
              <Stack gap={3}>
                <Note tone="danger">{t('templates.setup.failedNote', { name: projectName })}</Note>
                <Actions align="start">
                  <ButtonLink to={templatesPath(tenant.id)}>{t('templates.setup.tryAgain')}</ButtonLink>
                  <ButtonLink variant="primary" to={tenantPath(tenant.id, 'files', setup.project_id)}>
                    {t('templates.setup.goToProject')}
                  </ButtonLink>
                </Actions>
              </Stack>
            )}
          </Stack>
        </Card>
      </Stack>
    </PageBody>
  )
}
