import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useEffect, useRef, useState } from 'react'
import { describe, expect, it } from 'vitest'
import { AppMain, SplitView } from './Shell'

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

  it('waits for the end of a held Enter key, which acts on one row only', async () => {
    const user = userEvent.setup()
    render(<Rows />)
    button('Remove a').focus()
    await user.keyboard('{Enter>}')
    await new Promise((r) => setTimeout(r, 120))
    await user.keyboard('{Enter>3}')
    expect(document.body).toHaveFocus()
    expect(button('Remove b')).toBeInTheDocument()
    await user.keyboard('{/Enter}')
    await waitFor(() => expect(button('Remove b')).toHaveFocus())
  })

  it('counts from a control that can still be used', async () => {
    const row = (off: boolean) => (
      <AppMain>
        <div>
          <button>First</button>
          <button>Second</button>
          <button disabled={off}>Third</button>
          {!off && <button>Gone</button>}
          <button>After</button>
        </div>
      </AppMain>
    )
    const page = render(row(false))
    button('Gone').focus()
    page.rerender(row(true))
    await waitFor(() => expect(button('After')).toHaveFocus())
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

/** A panel that takes the focus when it opens, as the details of a file do. */
function Panel({ onClose }: { onClose: () => void }) {
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => heading.current?.focus(), [])
  return (
    <>
      <h2 ref={heading} tabIndex={-1}>
        Panel
      </h2>
      <button onClick={onClose}>Close</button>
    </>
  )
}

/** `narrows`: the table has no room for "Details" while the panel is open. */
function Split({ narrows, start = false, drops }: { narrows?: boolean; start?: boolean; drops?: boolean }) {
  const [open, setOpen] = useState(start)
  const [gone, setGone] = useState(false)
  return (
    <AppMain>
      <SplitView
        asideLabel="Details"
        onCloseAside={() => setOpen(false)}
        aside={
          open && (
            <Panel
              onClose={() => {
                setOpen(false)
                if (drops) setGone(true)
              }}
            />
          )
        }
      >
        <table>
          <tbody>
            {['a', 'b'].map((r) =>
              r === 'b' && gone ? null : (
                <tr key={r}>
                  <td>
                    <input type="checkbox" aria-label={`Select ${r}`} />
                  </td>
                  <th scope="row">
                    <button onClick={() => setOpen(true)}>{r}</button>
                  </th>
                  <td>{!(narrows && open) && <button onClick={() => setOpen(true)}>Details of {r}</button>}</td>
                </tr>
              ),
            )}
          </tbody>
        </table>
      </SplitView>
    </AppMain>
  )
}

describe('the focus when the panel beside a list closes', () => {
  it.each(['b', 'Details of b'])('goes back to the control that opened it: %s', async (opener) => {
    const user = userEvent.setup()
    render(<Split />)
    await user.click(button(opener))
    expect(screen.getByRole('heading', { name: 'Panel' })).toHaveFocus()
    await user.click(button('Close'))
    expect(button(opener)).toHaveFocus()
    await user.keyboard('{Enter}')
    await user.keyboard('{Escape}')
    expect(button(opener)).toHaveFocus()
  })

  it('goes to the name of the row when the opener is gone', async () => {
    const user = userEvent.setup()
    render(<Split narrows />)
    await user.click(button('Details of b'))
    await user.keyboard('{Escape}')
    expect(button('b')).toHaveFocus()
  })

  it('goes to the main region when the row is gone, or when the page opened with the panel', async () => {
    const user = userEvent.setup()
    const page = render(<Split drops />)
    await user.click(button('Details of b'))
    await user.click(button('Close'))
    expect(screen.getByRole('main')).toHaveFocus()
    page.unmount()
    render(<Split start />)
    await user.keyboard('{Escape}')
    expect(screen.getByRole('main')).toHaveFocus()
  })
})
