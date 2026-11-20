// The notes window's page: the sample's screen, mounted through the base.
import { mount } from '../base/mount'
import { notesPage } from './page'
import { createTauriNotes } from './tauri'

mount('notes', notesPage(createTauriNotes()))
