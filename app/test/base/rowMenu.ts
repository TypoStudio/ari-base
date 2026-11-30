// An account row keeps its less used actions in an overflow menu: open the menus in a scope until
// one of them has the entry, and choose it.
import { fireEvent, screen, within } from '@testing-library/react'

export async function chooseFromRowMenu(name: string, scope: HTMLElement = document.body) {
  for (const more of within(scope).getAllByRole('button', { name: 'More' })) {
    fireEvent.click(more)
    const item = screen.queryAllByRole('menuitem', { name })[0]
    if (item) return fireEvent.click(item)
    fireEvent.click(more)
  }
  throw new Error(`no row menu has "${name}"`)
}
