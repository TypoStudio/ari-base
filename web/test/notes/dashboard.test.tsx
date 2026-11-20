// The notes card on the dashboard, as main.tsx composes it, in both languages.
import { beforeEach, expect, test, vi } from 'vitest'
import { screen } from '@testing-library/react'
import { createFakeAgent } from '../../src/base/agent/fake'
import { NotesCard } from '../../src/notes/NotesCard'
import { renderApp } from '../base/helpers'

beforeEach(() => {
  // No server here: the notes card gets an empty list.
  vi.stubGlobal('fetch', async () => new Response('{"data":[]}', { status: 200, headers: { 'Content-Type': 'application/json' } }))
})

test('/ shows the notes card below tiles and runners', async () => {
  renderApp(createFakeAgent({ stepMs: 0, seed: true }), '/', 'ko', <NotesCard />)
  expect(screen.getByRole('heading', { name: '에이전트' })).toBeTruthy()
  expect(await screen.findByText('메모가 없습니다')).toBeTruthy()
})

test('English', async () => {
  renderApp(createFakeAgent({ stepMs: 0, lang: 'en' }), '/', 'en', <NotesCard />)
  expect(await screen.findByText('No notes yet')).toBeTruthy()
})
