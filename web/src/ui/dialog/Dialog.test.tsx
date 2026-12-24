import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { expect, it, vi } from 'vitest'
import { ConfirmDialog } from './Dialog'

it('waits for the action before closing and keeps the dialog usable after a refusal', async () => {
  const user = userEvent.setup()
  let reject!: (e: Error) => void
  const pending = new Promise<void>((_, fail) => { reject = fail })
  const close = vi.fn()
  render(<ConfirmDialog title="Confirm" message="Continue?" confirmLabel="Continue" onConfirm={() => pending} onClose={close} />)
  await user.click(screen.getByRole('button', { name: 'Continue' }))
  expect(screen.getByRole('button', { name: 'Cancel' })).toBeDisabled()
  expect(screen.getByRole('button', { name: 'Close' })).toBeDisabled()
  fireEvent(screen.getByRole('dialog'), new Event('cancel', { cancelable: true }))
  expect(close).not.toHaveBeenCalled()
  reject(new Error('Please try again.'))
  await waitFor(() => expect(screen.getByRole('button', { name: 'Cancel' })).toBeEnabled())
  await user.click(screen.getByRole('button', { name: 'Cancel' }))
  expect(close).toHaveBeenCalledTimes(1)
})
