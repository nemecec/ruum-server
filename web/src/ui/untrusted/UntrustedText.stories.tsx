import type { Story } from '@ladle/react'
import { Stack } from '../layout/Layout'
import { sample } from '../story'
import { UntrustedNote, UntrustedText } from './UntrustedText'

export default { title: 'Untrusted text' }

export const CodeBlock: Story = () => (
  <UntrustedText
    kind="code"
    label={sample("The query, written by Claude Code. Ruum didn't check it.")}
    text={'DELETE FROM orders\nWHERE archived = true;'}
  />
)

export const QuotedReason: Story = () => (
  <UntrustedText
    kind="quote"
    label={sample('Reason written by Claude Code')}
    text={sample('Needs to import the October invoices from the folder.')}
  />
)

export const WithHiddenCharacters: Story = () => (
  <Stack gap={3}>
    <UntrustedText
      kind="code"
      label={sample("The query, written by Claude Code. Ruum didn't check it.")}
      text={`SELECT 'ok\u202E' FROM users\u200B;`}
    />
    <UntrustedText
      kind="quote"
      label={sample('Reason written by Claude Code')}
      text={`Safe\u200B cleanup`}
    />
  </Stack>
)

export const QuietMark: Story = () => (
  <UntrustedNote>{sample("Names and descriptions come from this version's app.yaml. Ruum didn't check them.")}</UntrustedNote>
)
