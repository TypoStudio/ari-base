// The real adapter end to end (P5), against the app played by `DeviceDouble` (appDevice.ts): the
// dashboard's counts and runner, and a conversation's transcript and what streams after it. No real
// app can be driven from a test; this is the whole road short of it.
import { expect, test } from 'vitest'
import { screen, waitFor } from '@testing-library/react'
import { LIVE, SLOW, useAppDevice } from './appDevice'
import { renderApp } from './helpers'

const dev = useAppDevice()

test('the dashboard counts the app’s conversations and lists its runner', async () => {
  const agent = dev.createAppAgent({ lang: 'ko' })
  expect(agent.inApp).toBe(true)
  renderApp(agent)

  expect(await screen.findByRole('link', { name: '실행 중 1' }, SLOW)).toBeTruthy()
  expect(await screen.findByTestId('runner-rnr_claude', {}, SLOW)).toBeTruthy()
  await waitFor(() => expect(agent.target.getSnapshot().status).toBe('direct'))
})

test('the conversation page shows the app’s transcript and what streams after it', async () => {
  renderApp(dev.createAppAgent({ lang: 'ko' }), `/sessions/${LIVE}`)

  expect(await screen.findByText('정리를 시작합니다.', {}, SLOW)).toBeTruthy()
  dev.record(LIVE, { type: 'conversation.delta', turnId: 'turn_a', channel: 'assistant', textDelta: ' 두 개를 합쳤습니다.' })
  // Joined to the turn's paragraph (same stream id as the transcript's), which draws word by word while it streams.
  await waitFor(() => expect(document.body.textContent).toContain('정리를 시작합니다. 두 개를 합쳤습니다.'), SLOW)
})
