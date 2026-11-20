// The example domain's REST calls (server/notes/routes.js). One function per route the page uses.
import { api } from '../base/api'

export interface Note {
  id: number
  title: string
  body: string
  /** Written by "summarise" (F6); null until then. */
  summary: string | null
  tags: string[]
  createdAt: string
  updatedAt: string
}

export interface NoteSummary {
  summary: string
  tags: string[]
}

export const listNotes = () => api<{ data: Note[] }>('GET', '/api/notes').then((r) => r.data)

export const addNote = (note: { title: string; body?: string }) => api<{ data: Note }>('POST', '/api/notes', note).then((r) => r.data)

export const saveSummary = (id: number, s: NoteSummary) =>
  api<{ data: Note }>('PATCH', `/api/notes/${id}`, { summary: s.summary, tags: s.tags }).then((r) => r.data)
