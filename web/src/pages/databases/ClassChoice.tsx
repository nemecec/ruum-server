// The classification review row (design-system 4.22): one column or field, its privacy class as a
// radio group, the suggestion under it and a warning when the person chooses a class lower than
// the suggestion (or than Personal when there is none) or than the class that applies now. Used by the database request dialog (S5)
// and the publish approval of an app (apps/screens.md A6, design 8.5). Names and reasons come
// from an agent's archive: they render as text only, with hidden characters shown.

import { t } from '../../i18n'
import { Fieldset, Note, Radio, Row, Text } from '../../ui'
import type { DataClass } from './api'
import { columnKey, columnLabel, DATA_CLASSES, type PlannedColumn } from './classes'
import { shownName, sqlName } from './helpers'

/**
 * One row of the review list. `warnings` says who sees what in the class: people see log fields too,
 * so a column and a log field have their own texts. `reason` is the suggester's own words
 * (untrusted), shown as plain text after the suggestion line.
 */
export function ClassChoice(props: {
  legend: string
  name: string
  detail?: string
  /** `normal`: the real values show. `personal`: stand-ins show, and Secret would show nothing. */
  warnings: { normal: string; personal: string }
  suggested: DataClass | null
  reason?: string | null
  /** A person confirmed the class before: then no line says what holds until somebody chooses. */
  confirmed?: boolean
  /** The class that applies now. A confirmation clears the suggestion, so Secret to Personal is a
      lower class also when nothing is suggested. */
  current?: DataClass
  /** Says the class that applies now in a line of its own (a planned column, T-595). */
  now?: DataClass
  /** The classes to choose from (default: all). */
  classes?: readonly DataClass[]
  value: DataClass
  disabled: boolean
  onChange: (v: DataClass) => void
}) {
  const { value, suggested } = props
  return (
    <Fieldset legend={props.legend}>
      {props.detail && (
        <Text size="sm" tone="muted">
          {props.detail}
        </Text>
      )}
      <Row gap={4}>
        {(props.classes ?? DATA_CLASSES).map((k) => (
          <Radio
            key={k}
            name={props.name}
            label={t('database.class', { cls: k })}
            checked={value === k}
            disabled={props.disabled}
            onChange={() => props.onChange(k)}
          />
        ))}
      </Row>
      {props.now && <Text size="sm">{t('database.column.classNow', { cls: props.now })}</Text>}
      {(suggested || (!props.confirmed && (!props.classes || props.classes.includes('personal')))) && (
        <Text size="sm" tone="muted">
          {suggested ? t('database.column.suggested', { cls: suggested }) : t('database.column.noSuggestion')}
          {suggested && props.reason ? ` ${shownName(props.reason)}` : ''}
        </Text>
      )}
      {value === 'normal' && <Note tone="warning">{props.warnings.normal}</Note>}
      {value === 'personal' && (suggested === 'secret' || props.current === 'secret') && (
        <Note tone="warning">{props.warnings.personal}</Note>
      )}
    </Fieldset>
  )
}

/** One planned column of a migration: its name, type and change, then the class choice. */
export function ColumnChoice(props: {
  c: PlannedColumn
  value: DataClass
  disabled: boolean
  onChange: (v: DataClass) => void
  /** Makes the radio group name unique when columns of several databases show together. */
  scope?: string
}) {
  const { c } = props
  const column = sqlName(c.column)
  return (
    <ClassChoice
      legend={columnLabel(c)}
      name={props.scope ? `class-${props.scope}-${columnKey(c)}` : `class-${columnKey(c)}`}
      detail={`${c.type ? `${shownName(c.type)} · ` : ''}${t('database.column.change', { change: c.change })}`}
      warnings={{ normal: t('database.column.warnNormal', { column }), personal: t('database.column.warnPersonal', { column }) }}
      suggested={c.suggested_class}
      confirmed={!!c.current_class}
      current={c.current_class ?? undefined}
      now={c.current_class ?? undefined}
      value={props.value}
      disabled={props.disabled}
      onChange={props.onChange}
    />
  )
}
