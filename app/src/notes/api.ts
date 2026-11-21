// The memo sample's part of the screen/app boundary: its types and the notes methods, which the
// base's `AppApi` takes in (`base/platform/api.ts`).
/** One note of the notes sample (`src-tauri/src/notes`). The body is Markdown, as written. Times are ms since the epoch. */
export interface Note {
  id: string
  title: string
  body: string
  pinned: boolean
  fileMissing: boolean
  /**
   * The id of the note's conversation with the agent, once the small chat was opened for it
   * (`setNoteChat`): the note keeps it, so its editing goes on in one conversation.
   */
  chatId?: string
  workspaceKey?: string
  createdAt: number
  updatedAt: number
}
/** A row of the notes list: the note without its body, and the body's start as plain text. */
export interface NoteSummary {
  id: string
  title: string
  excerpt: string
  pinned: boolean
  fileMissing: boolean
  createdAt: number
  updatedAt: number
}
export interface NotePatch {
  title?: string
  body?: string
  pinned?: boolean
}
export interface NotesApi {
  /** Pinned first, then the last edited; those matching every word of `query` in title or body. */
  listNotes(query?: string): Promise<NoteSummary[]>
  getNote(id: string): Promise<Note>
  addNote(input: { title: string; body?: string }): Promise<Note>
  updateNote(id: string, patch: NotePatch): Promise<Note>
  /** Re-create a missing note file only after an explicit user action. */
  restoreNote(id: string, body: string): Promise<Note>
  deleteNote(id: string): Promise<boolean>
  /**
   * Keeps the id of the note's conversation with the note. Not an edit: `updatedAt` stays. The first
   * id stays, unless `replace`: the screen starts the note's conversation over.
   */
  setNoteChat(id: string, chatId: string, replace?: boolean): Promise<Note>
}
