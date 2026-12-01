// Card ERR-1: the error note shows the reference of a server error with a copy button.
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'
import { RuumApiError } from '../../api/client'
import { ErrorNote } from './Feedback'

describe('ErrorNote with a server error', () => {
  it('shows the reference in plain words and copies it', async () => {
    const user = userEvent.setup()
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    const e = new RuumApiError(500, { code: 'internal', message: 'database error: sqlstate=23505', hint: 'retry later', reference: '7K3QX9M2AB' })
    render(<ErrorNote error={e} />)
    const alert = screen.getByRole('alert')
    expect(alert).toHaveTextContent('Something went wrong on our side.')
    expect(alert).toHaveTextContent('Reference: 7K3QX9M2AB')
    expect(alert).not.toHaveTextContent(/sqlstate|database error|retry later/)
    await user.click(screen.getByRole('button', { name: 'Copy reference' }))
    expect(writeText).toHaveBeenCalledWith('7K3QX9M2AB')
    expect(screen.getByRole('button', { name: 'Copy reference' })).toHaveTextContent('Copied')
  })

  it('shows no reference for a refusal', () => {
    render(<ErrorNote error={new RuumApiError(403, { code: 'permission_denied', message: 'no' })} />)
    expect(screen.queryByRole('button', { name: 'Copy reference' })).toBeNull()
    expect(screen.getByRole('alert')).not.toHaveTextContent('Reference')
  })
})
