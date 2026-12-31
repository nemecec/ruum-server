// "New project from template" screen (cards L-2, U-4c; docs/ux/apps/screens.md A1):
// lets the person browse gallery and space project templates, pick a destination folder,
// name the project, optionally fill in role placeholders, and start template setup.

import { useState, type FormEvent } from 'react'
import { Link, useNavigate, useSearchParams } from 'react-router'
import type { Schemas } from '../../api/client'
import { useApi } from '../../api/useApi'
import { tenantPath, useTenant } from '../../app/tenant'
import { currentIntl, t } from '../../i18n'
import {
  Actions,
  Badge,
  Breadcrumbs,
  Button,
  Card,
  Columns,
  Crumb,
  CurrentCrumb,
  Dialog,
  EmptyState,
  ErrorNote,
  Field,
  Loaded,
  Note,
  PageBody,
  revealHidden,
  Row,
  shownName,
  Stack,
  Text,
  TextInput,
  Toolbar,
} from '../../ui'
import { loadFolder, type Node } from '../files/api'
import { FolderPicker } from '../files/dialogs'
import { getTemplate, instantiateTemplate, listProjectTemplates, shownTemplateVersion, templateSetupPath, type Template } from './api'
import type { TemplateSetupPageState } from './TemplateSetupPage'

type PlaceholderSpec = { name: string; description?: string }

/** The most people per placeholder (`maxItems` of `InstantiateTemplateRequest.placeholders`). */
const MAX_PEOPLE = 50
const PLACEHOLDER_NAME = /^[a-z][a-z0-9_]{0,31}$/
/** A loose address check before the request; the server checks it again. */
const EMAIL = /^[^@\s,]+@[^@\s,]+\.[^@\s,]+$/

/**
 * The role placeholders of a `template.yaml`: an object keyed by the placeholder name
 * (template.schema.json, `placeholders`). The description is the template author's text: shown
 * as plain text only.
 */
function readPlaceholders(manifest: Record<string, unknown>): PlaceholderSpec[] {
  const raw = manifest.placeholders
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return []
  const out: PlaceholderSpec[] = []
  for (const [name, spec] of Object.entries(raw as Record<string, unknown>)) {
    if (!PLACEHOLDER_NAME.test(name)) continue
    const description = spec && typeof spec === 'object' ? (spec as { description?: unknown }).description : undefined
    out.push({ name, description: typeof description === 'string' && description.trim() ? description.trim() : undefined })
  }
  return out
}

type SetupKind = 'app' | 'database' | 'folder'

/** "1 app, 1 database and 1 folder": what the setup of a project template makes (its `setup` steps). */
function templateSummary(tpl: Template): string | null {
  const setup = tpl.manifest.setup
  if (!Array.isArray(setup)) return null
  const counts: Record<SetupKind, number> = { app: 0, database: 0, folder: 0 }
  for (const step of setup) {
    if (!step || typeof step !== 'object') continue
    for (const kind of Object.keys(counts) as SetupKind[]) {
      if (kind in step) counts[kind] += 1
    }
  }
  const parts = (Object.keys(counts) as SetupKind[])
    .filter((kind) => counts[kind] > 0)
    .map((kind) => t('templates.youGetPart', { kind, n: counts[kind] }))
  return parts.length > 0 ? currentIntl().formatList(parts, { type: 'conjunction' }) : null
}

/** The addresses typed for one placeholder (comma separated), or the problem with them. */
function parsePeople(raw: string): { emails: string[] } | { problem: string } {
  const emails = raw
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)
  const bad = emails.find((e) => !EMAIL.test(e))
  if (bad) return { problem: t('templates.placeholderBadEmail', { email: shownName(bad) }) }
  if (emails.length > MAX_PEOPLE) return { problem: t('templates.placeholderTooMany', { max: MAX_PEOPLE }) }
  return { emails: [...new Set(emails)] }
}

export function TemplatesPage() {
  const { tenant, role } = useTenant()
  const [params] = useSearchParams()
  const parentParam = params.get('parent') || undefined

  const templates = useApi(() => listProjectTemplates({ limit: 100 }), [tenant.id])
  const initialFolder = useApi(() => loadFolder(parentParam), [tenant.id, parentParam])
  const [pickedFolder, setPickedFolder] = useState<Node | null>(null)
  const [pickingFolder, setPickingFolder] = useState(false)
  const [chosen, setChosen] = useState<Template | null>(null)

  const guestBlocked = role === 'guest' && !tenant.policy.guests_create_resources
  const targetFolder = pickedFolder ?? initialFolder.data?.folder ?? null
  const folderName = targetFolder ? (targetFolder.parent_id ? targetFolder.name : t('shell.nav.files')) : t('shell.nav.files')
  const canCreateInFolder =
    !guestBlocked && Boolean(targetFolder && (targetFolder.my_role === 'edit' || targetFolder.my_role === 'manage'))

  return (
    <PageBody>
      <Stack gap={4}>
        <Breadcrumbs>
          <Crumb>
            <Link to={tenantPath(tenant.id, 'files')}>{t('shell.nav.files')}</Link>
          </Crumb>
          <CurrentCrumb>{t('templates.title')}</CurrentCrumb>
        </Breadcrumbs>

        <Toolbar>
          <h1>{chosen ? shownName(chosen.name) : t('templates.title')}</h1>
          {chosen && (
            <Actions>
              <Button onClick={() => setChosen(null)}>{t('templates.back')}</Button>
            </Actions>
          )}
        </Toolbar>

        {guestBlocked && <Note tone="warning">{t('templates.guestBlocked')}</Note>}

        <Row gap={2}>
          <Text as="span" tone="muted">
            {t('templates.inFolder', { folder: shownName(folderName) })}
          </Text>
          {!guestBlocked && (
            <Button size="sm" variant="quiet" onClick={() => setPickingFolder(true)}>
              {t('templates.changeFolder')}
            </Button>
          )}
        </Row>

        {!guestBlocked && targetFolder && !canCreateInFolder && (
          <Note tone="warning">{t('templates.folderReadOnly', { folder: shownName(folderName) })}</Note>
        )}

        {chosen ? (
          <ConfigureTemplateForm
            template={chosen}
            folder={targetFolder}
            folderName={folderName}
            disabled={!canCreateInFolder}
            onBack={() => setChosen(null)}
          />
        ) : (
          <Loaded state={templates} skeleton={3}>
            {({ items }) => {
              const gallery = items.filter((x) => x.source === 'gallery')
              const space = items.filter((x) => x.source === 'tenant')
              if (items.length === 0) {
                return <EmptyState title={t('templates.empty.title')} text={t('templates.empty.text')} />
              }
              return (
                <Stack gap={5}>
                  {gallery.length > 0 && (
                    <TemplateGroup
                      id="templates-gallery"
                      heading={t('templates.group.gallery')}
                      items={gallery}
                      disabled={guestBlocked}
                      onChoose={setChosen}
                    />
                  )}
                  {space.length > 0 && (
                    <TemplateGroup
                      id="templates-space"
                      heading={t('templates.group.space', { space: shownName(tenant.name) })}
                      items={space}
                      disabled={guestBlocked}
                      onChoose={setChosen}
                    />
                  )}
                </Stack>
              )
            }}
          </Loaded>
        )}

        {pickingFolder && (
          <Dialog title={t('templates.pickFolderTitle')} open size="md" onClose={() => setPickingFolder(false)}>
            <FolderPicker
              tenantId={tenant.id}
              startId={targetFolder?.id}
              onPick={(folder) => {
                setPickedFolder(folder)
                setPickingFolder(false)
              }}
              pickLabel={(name) => t('templates.useFolder', { name })}
            />
          </Dialog>
        )}
      </Stack>
    </PageBody>
  )
}

function TemplateGroup({
  id,
  heading,
  items,
  disabled,
  onChoose,
}: {
  id: string
  heading: string
  items: Template[]
  disabled: boolean
  onChoose: (tpl: Template) => void
}) {
  return (
    <section aria-labelledby={id}>
      <Stack gap={3}>
        <h2 id={id}>{heading}</h2>
        <Columns>
          {items.map((tpl) => {
            const summary = templateSummary(tpl)
            const tplName = shownName(tpl.name)
            return (
              <Card key={tpl.id} aria-label={tplName}>
                <Stack gap={3}>
                  <Row justify="between">
                    <h3>{tplName}</h3>
                    <Badge>{shownName(shownTemplateVersion(tpl.version))}</Badge>
                  </Row>
                  <Text tone="muted" size="sm">
                    {revealHidden(tpl.description)}
                  </Text>
                  {summary && (
                    <Text size="sm">
                      {t('templates.youGet', { items: summary })}
                    </Text>
                  )}
                  <Actions align="start">
                    <Button variant="primary" disabled={disabled} onClick={() => onChoose(tpl)}>
                      {t('templates.choose')}
                    </Button>
                  </Actions>
                </Stack>
              </Card>
            )
          })}
        </Columns>
      </Stack>
    </section>
  )
}

function ConfigureTemplateForm({
  template,
  folder,
  folderName,
  disabled,
  onBack,
}: {
  template: Template
  folder: Node | null
  folderName: string
  disabled: boolean
  onBack: () => void
}) {
  const { tenant } = useTenant()
  const navigate = useNavigate()
  const detail = useApi(() => getTemplate(template.id).catch(() => template), [template.id])
  const full = detail.data ?? template
  const placeholders = readPlaceholders(full.manifest)

  const [name, setName] = useState('')
  const [emails, setEmails] = useState<Record<string, string>>({})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const problems: Record<string, string | undefined> = {}
  for (const p of placeholders) {
    const parsed = parsePeople(emails[p.name] ?? '')
    if ('problem' in parsed) problems[p.name] = parsed.problem
  }
  const hasProblem = Object.values(problems).some(Boolean)

  async function submit(e: FormEvent) {
    e.preventDefault()
    const trimmed = name.trim()
    if (!trimmed || !folder || disabled || hasProblem) return
    setBusy(true)
    setError(undefined)
    try {
      const mapped: Record<string, Schemas['Grantee'][]> = {}
      for (const p of placeholders) {
        const parsed = parsePeople(emails[p.name] ?? '')
        if ('emails' in parsed && parsed.emails.length > 0) {
          mapped[p.name] = parsed.emails.map((email) => ({ type: 'email', email }))
        }
      }
      const setup = await instantiateTemplate(full.id, {
        parent_id: folder.id,
        name: trimmed,
        version: full.version,
        ...(Object.keys(mapped).length > 0 ? { placeholders: mapped } : {}),
      })
      navigate(templateSetupPath(tenant.id, setup.id), {
        state: {
          setup,
          templateName: full.name,
          projectName: trimmed,
        } satisfies TemplateSetupPageState,
      })
    } catch (err) {
      setError(err)
      setBusy(false)
    }
  }

  return (
    <Card aria-labelledby="template-configure-title">
      <Stack as="form" gap={4} onSubmit={submit}>
        <h2 id="template-configure-title">{t('templates.configureTitle')}</h2>
        <Text tone="muted" size="sm">
          {revealHidden(full.description)}
        </Text>
        <Field label={t('templates.projectName')}>
          <TextInput
            required
            maxLength={255}
            value={name}
            disabled={busy || disabled}
            onChange={(e) => setName(e.target.value)}
            placeholder={t('templates.projectNamePlaceholder')}
          />
        </Field>

        {placeholders.map((p) => (
          <Field
            key={p.name}
            label={t('templates.placeholderLabel', { role: shownName(p.name) })}
            hint={p.description ? `${revealHidden(p.description)} — ${t('templates.placeholderHint')}` : t('templates.placeholderHint')}
            error={problems[p.name]}
          >
            <TextInput
              type="email"
              multiple
              autoComplete="off"
              value={emails[p.name] ?? ''}
              disabled={busy || disabled}
              aria-invalid={problems[p.name] ? true : undefined}
              onChange={(e) => setEmails((prev) => ({ ...prev, [p.name]: e.target.value }))}
              placeholder={t('templates.placeholderInput')}
            />
          </Field>
        ))}

        <Note>{t('templates.accessNote', { folder: shownName(folderName) })}</Note>
        <ErrorNote error={error} context={{ name: name.trim(), space: tenant.name }} />

        <Actions>
          <Button onClick={onBack} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" variant="primary" busy={busy} disabled={busy || disabled || hasProblem || !name.trim() || !folder}>
            {t('templates.createButton')}
          </Button>
        </Actions>
      </Stack>
    </Card>
  )
}
