// The browser half of `sitk://draft` (RLY-3-9), and the guard on the loader it replaces.
//
// Two things are checked here, and they are two halves of one property — a third-party page fills
// an input and gets nothing else:
//
//   1. `takeDraft` — the text arrives once, a second ask is "gone", and a missing relay app keeps
//      the id so the user can retry inside the ten minutes rather than losing the draft;
//   2. `web/src/widget/*` — the embeddable loader has no way to talk to the relay at all. Not "does
//      not today": no loopback address, no `/v1/` route, no relay client import.

import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'

import { RelayError } from './client'
import { DRAFT_NOT_FOUND, isDraftId, takeDraft, type DraftDeps } from './draft'
import { RelayCommandRejectedError } from '@/agent/transport/LocalRelayTransport'
import type { RelayDraft } from '@/agent/transport/LocalRelayTransport'

const DRAFT_ID = 'dft_9pLXqA2Vb7NcRmEtZuHjKw'

const draft = (): RelayDraft => ({
  issueCode: 'DEV-1284',
  text: '결제 화면에서 저장을 누르면 500 이 납니다',
  sourceOrigin: 'https://admin.customer.test',
  createdAtMs: 1_789_000_000_000,
})

/** A relay app that answers once, then answers the way the real one does: `draft_not_found`. */
function onceRelay(): DraftDeps {
  let held: RelayDraft | null = draft()
  return {
    relay: () => ({
      takeDraft: async () => {
        if (!held) throw new RelayCommandRejectedError(DRAFT_NOT_FOUND, 'gone', false)
        const value = held
        held = null
        return value
      },
    }),
  }
}

describe('takeDraft', () => {
  it('fills the composer from the app and hands the draft over once', async () => {
    const deps = onceRelay()

    const first = await takeDraft(DRAFT_ID, deps)
    expect(first.status).toBe('ready')
    if (first.status !== 'ready') return
    expect(first.draft.issueCode).toBe('DEV-1284')
    expect(first.draft.text).toContain('결제 화면')
    // The origin travels as a claim the screen can show, and nothing is decided by it.
    expect(first.draft.sourceOrigin).toBe('https://admin.customer.test')

    const second = await takeDraft(DRAFT_ID, deps)
    expect(second.status).toBe('gone')
    expect(second.status === 'gone' && second.messageKey).toBe('agent.draft.gone')
  })

  it('keeps the id when no relay app is connected, so the retry is a real retry', async () => {
    const outcome = await takeDraft(DRAFT_ID, { relay: () => null })
    expect(outcome.status).toBe('disconnected')
    if (outcome.status !== 'disconnected') return
    expect(outcome.draftId).toBe(DRAFT_ID)
    expect(outcome.messageKey).toBe('agent.target.status.disconnected')
  })

  it('treats a connection failure as disconnected rather than as a lost draft', async () => {
    const outcome = await takeDraft(DRAFT_ID, {
      relay: () => ({
        takeDraft: async () => {
          throw new RelayError('DISCONNECTED', 'the app is not running')
        },
      }),
    })
    expect(outcome.status).toBe('disconnected')
    expect(outcome.status === 'disconnected' && outcome.draftId).toBe(DRAFT_ID)
  })

  it('refuses a draft id that is not one, without asking the app', async () => {
    let asked = 0
    const deps: DraftDeps = {
      relay: () => ({
        takeDraft: async () => {
          asked += 1
          return draft()
        },
      }),
    }
    for (const bad of [undefined, '', 'dft_', 'dft_short', '../../etc/passwd', 'conv_9pLXqA2Vb7NcRmEtZuHjKw']) {
      const outcome = await takeDraft(bad, deps)
      expect(outcome.status, String(bad)).toBe('invalid')
    }
    expect(asked).toBe(0)
  })

  it('knows the protocol id shape', () => {
    expect(isDraftId(DRAFT_ID)).toBe(true)
    expect(isDraftId('dft_9pLXqA2Vb7NcRmEtZuHjK')).toBe(false) // 21
    expect(isDraftId('dft_9pLXqA2Vb7NcRmEtZuHjKww')).toBe(false) // 23
    expect(isDraftId('dft_9pLXqA2Vb7NcRmEtZu+jKw')).toBe(false) // not base64url
  })
})

// ---------------------------------------------------------------------------
// The loader guard
// ---------------------------------------------------------------------------

const WIDGET_DIR = fileURLToPath(new URL('../../widget', import.meta.url))

/**
 * The one thing `desktop/src-tauri/src/widget.rs` was careful about, kept: the code that runs on a
 * customer's own page has no route into the app. The relay's loopback API is an even better prize
 * than the desktop shell's IPC was — it runs sessions — so this is checked as text, over every file
 * in the directory, rather than trusted to review.
 */
describe('the embeddable widget', () => {
  const files = readdirSync(WIDGET_DIR).filter((f) => /\.(ts|vue)$/.test(f))

  it('has files to check', () => {
    expect(files.length).toBeGreaterThan(3)
  })

  for (const file of files) {
    it(`${file} cannot reach the relay`, () => {
      const source = readFileSync(join(WIDGET_DIR, file), 'utf8')
      // The loopback address, in either spelling.
      expect(source).not.toMatch(/127\.0\.0\.1|\blocalhost\b/)
      // The loopback API's route prefix.
      expect(source).not.toContain('/v1/')
      // And the client that would seal a command for it.
      expect(source).not.toMatch(/agent\/relay|RelayClient|LocalRelayTransport/)
    })
  }

  it('only ever hands the relay a deep link', () => {
    const loader = readFileSync(join(WIDGET_DIR, 'loader.ts'), 'utf8')
    const actions = new Set(loader.match(/sitk:\/\/[a-z]*/g) ?? [])
    expect([...actions]).toEqual(['sitk://draft'])
  })
})
