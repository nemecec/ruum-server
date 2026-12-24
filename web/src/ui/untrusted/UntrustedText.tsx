// Shared untrusted text components (backlog U2A-3, S-14; decision 0005 B-3):
// - `UntrustedText`: a read-only scrolling monospace code block (such as an agent's SQL) or a
//   quoted agent reason, labelled as written by the agent and showing hidden characters as markers.
// - `UntrustedNote`: a quiet mark telling the reader that nearby text came from an agent or app
//   and was not checked by Ruum.

import { Field, TextArea } from '../field/Field'
import { Stack } from '../layout/Layout'
import { Text } from '../text/Text'
import { revealHidden } from './hidden'

/**
 * Text written by an agent or an app, shown as plain text only (never HTML or markdown) with
 * hidden characters made visible (`revealHidden`).
 *
 * - `kind="code"`: read-only scrolling monospace text field with `label`.
 * - `kind="quote"`: labelled blockquote for a short reason or note written by an agent.
 */
export function UntrustedText({
  label,
  text,
  kind = 'code',
}: {
  label: string
  text: string
  kind?: 'code' | 'quote'
}) {
  const shown = revealHidden(text)
  if (kind === 'quote') {
    return (
      <Stack gap={1}>
        <Text size="sm" tone="muted">
          {label}
        </Text>
        <Text as="blockquote" italic>
          {shown}
        </Text>
      </Stack>
    )
  }
  return (
    <Field label={label}>
      <TextArea readOnly mono rows={Math.min(10, Math.max(2, shown.split('\n').length))} value={shown} />
    </Field>
  )
}

/** Quiet mark beside untrusted text from an agent or app (decision 0005 B-3, backlog S-14). */
export function UntrustedNote({ children }: { children: string }) {
  return (
    <Text size="xs" tone="muted">
      {children}
    </Text>
  )
}
