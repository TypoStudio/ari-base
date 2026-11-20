// The notes window as the base mounts it (`mount('notes', notesPage(…))` in main.tsx): it watches
// the agent's work on the open note, registers its notes' work folders over its own target, and has
// no way to the settings window. The gallery and the tests show it the same way.
import type { AppScreen } from '../base/mount'
import type { NotesApi } from './api'
import { editorKo } from './editorKo'
import { Notes } from './Notes'

export const notesPage = (notes: NotesApi): AppScreen => ({
  agent: true,
  folders: true,
  astryx: { 'ko-KR': editorKo },
  render: (api) => <Notes api={api} notes={notes} />,
})
