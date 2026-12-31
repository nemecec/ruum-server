// One new telemetry field in the approval of an agent's publish (card APPROVER; design 8.5, 9.6).
// It offers only what the server takes (`confirmable_classes`): a log field or span attribute gets a
// class, a name on the platform deny-list only Secret, and a metric label is recorded as it is or not
// at all. A label without a suggestion starts as not recorded, so nobody has to choose Normal to
// approve. Names and reasons come from an agent's archive: they render as text only.

import { t } from '../../i18n'
import { Fieldset, Note, Radio, Row, shownName, Text } from '../../ui'
import type { DataClass } from '../databases/api'
import { ClassChoice } from '../databases/ClassChoice'
import type { TelemetryField } from './api'

/** The class that the person records for a field; `null` leaves it out of the decision. */
export type FieldChoice = DataClass | null

const isLabel = (f: TelemetryField) => f.kind === 'metric_label'

/** The classes that the server takes for `f`; worked out here for an answer of an older server. */
export function confirmable(f: TelemetryField): readonly DataClass[] {
  if (f.confirmable_classes) return f.confirmable_classes
  // Secret is a name on the deny-list or a suggestion, and such an answer does not say which: offer
  // only what works for both.
  if (isLabel(f)) return f.class === 'secret' ? [] : ['normal']
  if (f.class === 'secret') return ['secret']
  return ['normal', 'personal', 'secret']
}

/**
 * True when a suggestion that came after the confirmation may be the class that counts: a stricter
 * suggestion counts at once, and the answer does not name the class that the person confirmed.
 * A confirmation clears the suggestion, and Normal is never stricter. When the class of now is the
 * only one that a person can confirm, the person confirmed that class.
 */
export function suggestionCounts(f: TelemetryField): boolean {
  if (!f.confirmed || !f.suggested_class || f.suggested_class === 'normal' || f.suggested_class !== f.class) return false
  const ok = confirmable(f)
  return !(ok.length === 1 && ok[0] === f.class)
}

/** What a field starts with: the suggestion when the server takes it, never a guess of Normal. */
export function firstChoice(f: TelemetryField): FieldChoice {
  const ok = confirmable(f)
  if (f.suggested_class && ok.includes(f.suggested_class)) return f.suggested_class
  if (isLabel(f)) return null
  if (ok.includes(f.class)) return f.class
  return ok.includes('secret') ? 'secret' : null
}

export function TelemetryFieldChoice(props: {
  f: TelemetryField
  name: string
  value: FieldChoice
  disabled: boolean
  onChange: (v: FieldChoice) => void
}) {
  const { f, value } = props
  const field = shownName(f.field)
  const ok = confirmable(f)
  if (!isLabel(f)) {
    return (
      <ClassChoice
        legend={field}
        name={props.name}
        warnings={{ normal: t('apps.fields.warnNormal', { field }), personal: t('apps.fields.warnPersonal', { field }) }}
        suggested={f.suggested_class}
        reason={f.suggestion_reason}
        confirmed={f.confirmed}
        current={f.class}
        classes={ok}
        detail={ok.length === 1 && ok[0] === 'secret' ? t('apps.approvals.telemetryAlwaysSecret') : undefined}
        value={value ?? 'personal'}
        disabled={props.disabled}
        onChange={props.onChange}
      />
    )
  }
  return (
    <Fieldset legend={field}>
      <Text size="sm" tone="muted">
        {t(ok.length > 0 ? 'apps.approvals.telemetryLabel' : 'apps.approvals.telemetryLabelNever')}
      </Text>
      {ok.length > 0 && (
        <Row gap={4}>
          <Radio
            name={props.name}
            label={t('apps.approvals.telemetryLabelOff')}
            checked={value === null}
            disabled={props.disabled}
            onChange={() => props.onChange(null)}
          />
          <Radio
            name={props.name}
            label={t('apps.approvals.telemetryLabelOn')}
            checked={value === 'normal'}
            disabled={props.disabled}
            onChange={() => props.onChange('normal')}
          />
        </Row>
      )}
      {f.suggested_class && (
        <Text size="sm" tone="muted">
          {t('database.column.suggested', { cls: f.suggested_class })}
          {f.suggestion_reason ? ` ${shownName(f.suggestion_reason)}` : ''}
        </Text>
      )}
      {value === 'normal' && <Note tone="warning">{t('apps.fields.warnNormal', { field })}</Note>}
    </Fieldset>
  )
}
