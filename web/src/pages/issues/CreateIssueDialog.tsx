// Dialog to file a new issue (card U-4a, copy.md 3.9 "New issue dialog").
// Respects X-1 permissions: comment-only filers (including guests with `comment`) can file an
// issue, but cannot set assignee or app_id (those fields are hidden and omitted from the request).

import { useId, useRef, useState, type FormEvent } from 'react'
import type { Schemas } from '../../api/client'
import { useApi } from '../../api/useApi'
import { useSession } from '../../app/useSession'
import { useTenant } from '../../app/tenant'
import { t } from '../../i18n'
import { Actions, Button, Dialog, ErrorNote, Field, Note, Select, shownName, Stack, Text, TextArea, TextInput, useToast } from '../../ui'
import { createIssue, listIssueTemplates, loadAssignees, type Issue } from './api'
import {
  availableTemplates,
  canSetAdvancedOnCreate,
  fieldLabel,
  fieldOptionLabel,
  issueErrorText,
  type IssueTemplateDef,
} from './helpers'

export function CreateIssueDialog(props: {
  parentId: string
  folderName?: string
  folderRole: Schemas['Role'] | null | undefined
  appId?: string
  appName?: string
  onClose: () => void
  onCreated: (issue: Issue) => void
}) {
  const { tenant, role } = useTenant()
  const { me } = useSession()
  const { toast } = useToast()
  const canSetAdvanced = canSetAdvancedOnCreate(props.folderRole)

  const templatesApi = useApi(() => listIssueTemplates().catch(() => ({ items: [], next_cursor: null })), [tenant.id])
  const templates = availableTemplates(templatesApi.data?.items)

  const assigneesApi = useApi(
    () =>
      canSetAdvanced
        ? loadAssignees(tenant.id, role !== 'guest', { id: me.user.id, name: me.user.display_name })
        : Promise.resolve([]),
    [tenant.id, role, me.user.id, me.user.display_name, canSetAdvanced],
  )

  const [templateId, setTemplateId] = useState(templates[0].id)
  const selected: IssueTemplateDef = templates.find((tpl) => tpl.id === templateId) ?? templates[0]

  const [title, setTitle] = useState('')
  const [titleError, setTitleError] = useState(false)
  const [fields, setFields] = useState<Record<string, string>>({})
  const [fieldErrors, setFieldErrors] = useState<Record<string, boolean>>({})
  const [body, setBody] = useState('')
  const [assignee, setAssignee] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()

  const titleRef = useRef<HTMLInputElement>(null)
  const titleErrorId = useId()

  function fieldValue(key: string) {
    return Object.hasOwn(fields, key) ? fields[key] : ''
  }

  function templateTitle(tpl: IssueTemplateDef): string {
    return tpl.nameKey ? t(tpl.nameKey) : shownName(tpl.name ?? tpl.id)
  }

  function changeTemplate(nextId: string) {
    setTemplateId(nextId)
    setFields({})
    setFieldErrors({})
    setError(undefined)
  }

  async function submit(e: FormEvent) {
    e.preventDefault()
    const cleanTitle = title.trim()
    if (!cleanTitle) {
      setTitleError(true)
      titleRef.current?.focus()
      return
    }
    const missing: Record<string, boolean> = Object.create(null)
    for (const f of selected.fields) {
      if (f.required && !fieldValue(f.key).trim()) {
        missing[f.key] = true
      }
    }
    if (Object.keys(missing).length > 0) {
      setFieldErrors(missing)
      return
    }

    const cleanFields: Record<string, unknown> = Object.create(null)
    for (const f of selected.fields) {
      const v = fieldValue(f.key).trim()
      if (v) cleanFields[f.key] = v
    }

    setBusy(true)
    setError(undefined)
    try {
      const res = await createIssue({
        parent_id: props.parentId,
        template_id: selected.id,
        title: cleanTitle,
        fields: cleanFields,
        ...(body.trim() ? { body: body.trim() } : {}),
        ...(canSetAdvanced && assignee ? { assignee } : {}),
        ...(canSetAdvanced && props.appId ? { app_id: props.appId } : {}),
      })
      toast(t('issues.create.done', { title: shownName(res.issue.content.title) }))
      props.onClose()
      props.onCreated(res.issue)
    } catch (err) {
      setError(err)
      setBusy(false)
    }
  }

  return (
    <Dialog title={t('issues.create.title')} open size="md" onClose={() => !busy && props.onClose()}>
      <Stack as="form" gap={4} onSubmit={(e) => void submit(e)}>
        {props.folderName && (
          <Text tone="muted" size="sm">
            {t('issues.create.inFolder', { folder: shownName(props.folderName) })}
          </Text>
        )}
        {canSetAdvanced && props.appName && (
          <Text tone="muted" size="sm">
            {t('issues.create.linkedApp', { app: shownName(props.appName) })}
          </Text>
        )}
        {!canSetAdvanced && <Note>{t('issues.create.commenterNote')}</Note>}

        <Field label={t('issues.create.kind')}>
          <Select value={selected.id} disabled={busy} onChange={(e) => changeTemplate(e.target.value)}>
            {templates.map((tpl) => (
              <option key={tpl.id} value={tpl.id}>
                {templateTitle(tpl)}
              </option>
            ))}
          </Select>
        </Field>

        <Field
          label={t('issues.create.titleField')}
          error={titleError ? t('issues.create.titleMissing') : undefined}
          errorId={titleErrorId}
        >
          <TextInput
            ref={titleRef}
            maxLength={300}
            value={title}
            disabled={busy}
            aria-invalid={titleError || undefined}
            aria-describedby={titleError ? titleErrorId : undefined}
            placeholder={t('issues.create.titlePlaceholder')}
            onChange={(e) => {
              setTitle(e.target.value)
              if (e.target.value.trim()) setTitleError(false)
            }}
          />
        </Field>

        {selected.fields.map((f) => {
          const label = fieldLabel(f.key, f)
          const val = fieldValue(f.key)
          const hasErr = Object.hasOwn(fieldErrors, f.key) && fieldErrors[f.key]
          return (
            <Field key={f.key} label={label} error={hasErr ? t('issues.create.fieldRequired', { field: label }) : undefined}>
              {f.widget === 'select' && f.options ? (
                <Select
                  value={val}
                  disabled={busy}
                  onChange={(e) => {
                    setFields((prev) => ({ ...prev, [f.key]: e.target.value }))
                    if (e.target.value) setFieldErrors((prev) => ({ ...prev, [f.key]: false }))
                  }}
                >
                  <option value="">{t('issues.create.selectNone')}</option>
                  {f.options.map((opt) => (
                    <option key={opt} value={opt}>
                      {fieldOptionLabel(f.key, opt) ?? shownName(opt)}
                    </option>
                  ))}
                </Select>
              ) : f.widget === 'textarea' ? (
                <TextArea
                  rows={3}
                  maxLength={f.maxLength}
                  value={val}
                  disabled={busy}
                  aria-invalid={hasErr || undefined}
                  onChange={(e) => {
                    setFields((prev) => ({ ...prev, [f.key]: e.target.value }))
                    if (e.target.value.trim()) setFieldErrors((prev) => ({ ...prev, [f.key]: false }))
                  }}
                />
              ) : (
                <TextInput
                  maxLength={f.maxLength}
                  value={val}
                  disabled={busy}
                  aria-invalid={hasErr || undefined}
                  onChange={(e) => {
                    setFields((prev) => ({ ...prev, [f.key]: e.target.value }))
                    if (e.target.value.trim()) setFieldErrors((prev) => ({ ...prev, [f.key]: false }))
                  }}
                />
              )}
            </Field>
          )
        })}

        <Field label={t('issues.create.body')} hint={t('issues.create.bodyHint')}>
          <TextArea rows={3} maxLength={100000} value={body} disabled={busy} onChange={(e) => setBody(e.target.value)} />
        </Field>

        {canSetAdvanced && (
          <Field label={t('issues.field.assignee')}>
            <Select value={assignee} disabled={busy} onChange={(e) => setAssignee(e.target.value)}>
              <option value="">{t('issues.assignee.none')}</option>
              {(assigneesApi.data ?? []).map((opt) => (
                <option key={opt.id} value={opt.id}>
                  {opt.kind === 'agent'
                    ? opt.ownerName
                      ? t('actor.agentOf', { name: shownName(opt.name), person: shownName(opt.ownerName) })
                      : shownName(opt.name)
                    : shownName(opt.name)}
                </option>
              ))}
            </Select>
          </Field>
        )}

        <ErrorNote error={error} text={issueErrorText(error)} />

        <Actions>
          <Button onClick={props.onClose} disabled={busy}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" variant="primary" busy={busy} disabled={busy}>
            {t('issues.create.submit')}
          </Button>
        </Actions>
      </Stack>
    </Dialog>
  )
}
