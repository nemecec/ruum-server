import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { expect, it, vi } from 'vitest'
import { ConfirmButton, ConfirmDialog, Dialog } from './Dialog'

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

it('cancelling a ConfirmButton inside a Dialog closes only the confirmation dialog', async () => {
  const user = userEvent.setup()
  const outerClose = vi.fn()
  render(
    <Dialog title="Share" open onClose={outerClose}>
      <ConfirmButton
        label="Revoke"
        title="Revoke link"
        message="Stop this link from working?"
        confirmLabel="Revoke link"
        onConfirm={vi.fn()}
      />
    </Dialog>,
  )
  await user.click(screen.getByRole('button', { name: 'Revoke' }))
  const outer = screen.getByRole('dialog', { name: 'Share' })
  const inner = screen.getByRole('dialog', { name: 'Revoke link' })
  fireEvent(inner, new Event('cancel', { cancelable: true }))
  expect(screen.queryByRole('dialog', { name: 'Revoke link' })).not.toBeInTheDocument()
  expect(outerClose).not.toHaveBeenCalled()
  expect(outer).toBeInTheDocument()
  fireEvent(outer, new Event('cancel', { cancelable: true }))
  expect(outerClose).toHaveBeenCalledTimes(1)
})

it('keeps the Escape key from a panel around the dialog', async () => {
  const onKeyDown = vi.fn()
  render(
    <div onKeyDown={onKeyDown}>
      <Dialog title="Share" open onClose={vi.fn()}>
        <button type="button">Copy</button>
      </Dialog>
    </div>,
  )
  const copy = screen.getByRole('button', { name: 'Copy' })
  fireEvent.keyDown(copy, { key: 'Escape' })
  expect(onKeyDown).not.toHaveBeenCalled()
  fireEvent.keyDown(copy, { key: 'a' })
  expect(onKeyDown).toHaveBeenCalledTimes(1)
})
