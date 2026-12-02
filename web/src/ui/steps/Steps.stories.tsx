import type { Story } from '@ladle/react'
import { Text } from '../text/Text'
import { Step, Stepper } from './Stepper'
import { sample } from '../story'

export default { title: 'Steps' }

export const Running: Story = () => (
  <Stepper label={sample('Steps')}>
    <Step n={1} state="done" stateLabel={sample('done')} name={sample('Reading files')} meta={sample('2 s')} />
    <Step n={2} state="done" stateLabel={sample('done')} name={sample('Checking app.yaml')} meta={sample('1 s')} />
    <Step n={3} state="running" stateLabel={sample('running')} name={sample('Building')} meta={sample('12 s')} current>
      <Text as="span" size="sm" tone="muted">
        {sample('npm run build')}
      </Text>
    </Step>
    <Step n={4} state="pending" stateLabel={sample('waiting')} name={sample('Packaging')} />
    <Step n={5} state="pending" stateLabel={sample('waiting')} name={sample('Starting')} />
    <Step n={6} state="pending" stateLabel={sample('waiting')} name={sample('Trying it in a browser')} />
  </Stepper>
)

export const Failed: Story = () => (
  <Stepper label={sample('Steps')}>
    <Step n={1} state="done" stateLabel={sample('done')} name={sample('Reading files')} meta={sample('2 s')} />
    <Step n={2} state="done" stateLabel={sample('done')} name={sample('Checking app.yaml')} meta={sample('1 s')} />
    <Step n={3} state="failed" stateLabel={sample("didn't work")} name={sample('Starting')} meta={sample('30 s')}>
      <Text size="sm">{sample("The app didn't start. The log below says why.")}</Text>
      <Text size="sm" mono>
        {sample('the app exited with code 1 before it answered on /')}
      </Text>
    </Step>
    <Step n={4} state="skipped" stateLabel={sample('skipped')} name={sample('Trying it in a browser')} />
  </Stepper>
)
