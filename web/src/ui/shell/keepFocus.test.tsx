import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useState } from 'react'
import { describe, expect, it } from 'vitest'
import { AppMain } from './Shell'

function Rows() {
  const [rows, setRows] = useState(['a', 'b', 'c'])
  const [editing, setEditing] = useState(false)
  return (
    <AppMain>
      <p>Text</p>
      <ul>
        {rows.map((r) => (
          <li key={r}>
            <button onClick={() => setRows(rows.filter((x) => x !== r))}>Remove {r}</button>
          </li>
        ))}
      </ul>
      <section>
        <div>{!editing && <button onClick={() => setEditing(true)}>Change</button>}</div>
        {editing && <input aria-label="Name" />}
      </section>
      <button>After</button>
    </AppMain>
  )
}

const button = (name: string) => screen.getByRole('button', { name })

describe('the focus when the focused control goes away', () => {
  it('goes to the next row, and to the last one after the end', async () => {
    const user = userEvent.setup()
    render(<Rows />)
    button('Remove b').focus()
    await user.keyboard('{Enter}')
    await waitFor(() => expect(button('Remove c')).toHaveFocus())
    await user.keyboard('{Enter}')
    await waitFor(() => expect(button('Remove a')).toHaveFocus())
  })

  it('goes to the form that opens in the place of the button', async () => {
    const user = userEvent.setup()
    render(<Rows />)
    button('Change').focus()
    await user.keyboard('{Enter}')
    await waitFor(() => expect(screen.getByRole('textbox', { name: 'Name' })).toHaveFocus())
  })

  it('goes to the main region when nothing is left around it', async () => {
    const page = render(<AppMain><button>Only</button></AppMain>)
    button('Only').focus()
    page.rerender(<AppMain><p>Done</p></AppMain>)
    await waitFor(() => expect(screen.getByRole('main')).toHaveFocus())
  })

  it('stays away from a person who left the control with the pointer', async () => {
    const page = render(<AppMain><p>Text</p><button>Only</button></AppMain>)
    button('Only').focus()
    fireEvent.pointerDown(screen.getByText('Text'))
    button('Only').blur()
    page.rerender(<AppMain><p>Text</p></AppMain>)
    await new Promise((r) => setTimeout(r, 120))
    expect(document.body).toHaveFocus()
  })
})
