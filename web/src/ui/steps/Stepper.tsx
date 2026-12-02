// The step progress of a run (docs/ux/apps/components.md 4.30, rule R5 of the UX review): a
// numbered vertical stepper. Each step has a marker that shows its number while it waits and its
// state once it runs (a spinner, a check, a cross, a dash), a line that joins it to the next step,
// its name, a short meta text (the time it took) and, under it, what the screen adds (the running
// step's message, a failed step's help). The words come from the screen: this component has none.

import type { ReactNode } from 'react'
import { cx } from '../cx'
import { Icon } from '../icon/Icon'
import './steps.css'

export type StepState = 'pending' | 'running' | 'done' | 'failed' | 'skipped'

/** An ordered list of steps, named by `label` (for example "Steps"). */
export function Stepper({ label, children }: { label: string; children: ReactNode }) {
  return (
    <ol className="ui-stepper" aria-label={label}>
      {children}
    </ol>
  )
}

/**
 * One step. `n` is its number in the list; `stateLabel` names its state for screen readers ("done",
 * "running", "waiting"), and is the accessible name of the marker. `current` marks the step that
 * runs now (`aria-current="step"`).
 */
export function Step({
  n,
  state,
  stateLabel,
  name,
  meta,
  current,
  children,
}: {
  n: number
  state: StepState
  stateLabel: string
  name: ReactNode
  meta?: ReactNode
  current?: boolean
  children?: ReactNode
}) {
  return (
    <li className={cx('ui-step', `ui-step-${state}`)} aria-current={current ? 'step' : undefined}>
      <span className="ui-step-marker" role="img" aria-label={stateLabel}>
        {marker(state, n)}
      </span>
      <div className="ui-step-body">
        <div className="ui-step-head">
          <span className="ui-step-name">{name}</span>
          {meta !== undefined && meta !== null && meta !== '' && <span className="ui-step-meta">{meta}</span>}
        </div>
        {children && <div className="ui-step-detail">{children}</div>}
      </div>
    </li>
  )
}

function marker(state: StepState, n: number): ReactNode {
  switch (state) {
    case 'done':
      return <Icon name="check" small />
    case 'failed':
      return <Icon name="close" small />
    case 'skipped':
      return <Icon name="minus" small />
    default:
      // Waiting and running show the number; running adds a turning ring (steps.css).
      return <span className="ui-step-number">{n}</span>
  }
}
