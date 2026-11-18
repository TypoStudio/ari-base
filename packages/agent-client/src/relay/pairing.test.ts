// What is left of the pairing module (design §6.1): the `keyGeneration` counter the handshake
// proposes. The pairing flow and its tests were removed with the flow (design Q9).

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { KEY_GENERATION_STORAGE_PREFIX, takeKeyGeneration } from './pairing'

const DEPLOYMENT = 'https://issue.example-a.test'

// RLY-4-1 결함 7. The app refuses a challenge whose `keyGeneration` is not ahead of the last one that
// opened a session for this browser key, so the browser cannot keep the number in a field: a reloaded
// tab would propose 0 again and be told 409 for the rest of the app's run.
describe('takeKeyGeneration', () => {
  const store = new Map<string, string>()

  beforeEach(() => {
    store.clear()
    vi.stubGlobal('localStorage', {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k),
    })
  })

  afterEach(() => vi.unstubAllGlobals())

  it('hands out a higher number every time, across reloads and tabs', () => {
    expect(takeKeyGeneration(DEPLOYMENT)).toBe(0)
    expect(takeKeyGeneration(DEPLOYMENT)).toBe(1)
    expect(takeKeyGeneration(DEPLOYMENT)).toBe(2)
    // Written down, not held in memory — which is what survives the reload.
    expect(store.get(`${KEY_GENERATION_STORAGE_PREFIX}${DEPLOYMENT}`)).toBe('3')
  })

  it('counts per deployment (D8)', () => {
    takeKeyGeneration(DEPLOYMENT)
    takeKeyGeneration(DEPLOYMENT)
    expect(takeKeyGeneration('https://issue.example-b.test')).toBe(0)

    // The app still holds the last generation this browser key opened a session under — starting
    // over at 0 is refused with 409 — so each deployment keeps its own count going.
    expect(takeKeyGeneration(DEPLOYMENT)).toBe(2)
    expect(takeKeyGeneration('https://issue.example-b.test')).toBe(1)
  })

  it('is 0 in a profile that allows no storage, rather than throwing', () => {
    vi.stubGlobal('localStorage', {
      getItem: () => {
        throw new Error('storage denied')
      },
      setItem: () => {
        throw new Error('storage denied')
      },
      removeItem: () => {},
    })
    expect(takeKeyGeneration(DEPLOYMENT)).toBe(0)
  })
})
