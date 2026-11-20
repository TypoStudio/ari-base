// The memo sample's real IPC: the notes window's own commands (`notes_*`), over the base's invoke.
import { invoke } from '@tauri-apps/api/core'
import type { Invoke } from '../base/platform/tauri'
import type { NotesApi } from './api'

export function createTauriNotes(ipc: Invoke = invoke): NotesApi {
  return {
    listNotes: (query) => ipc('notes_list', { query: query?.trim() || null }), // The search is Rust's.
    getNote: (id) => ipc('notes_get', { id }),
    addNote: (input) => ipc('notes_add', { input }),
    updateNote: (id, patch) => ipc('notes_update', { id, patch }),
    restoreNote: (id, body) => ipc('notes_restore', { id, body }),
    deleteNote: (id) => ipc('notes_delete', { id }),
    setNoteChat: (id, chatId, replace = false) => ipc('notes_set_chat', { id, chatId, replace }), // Rust checks the id format.
  }
}
