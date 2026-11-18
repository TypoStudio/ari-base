import { afterEach } from 'vitest'
import { cleanup } from '@testing-library/react'

afterEach(() => cleanup())

// happy-dom rejects an Animation's `finished` promise on cancel() even when nobody asked for it, and
// Astryx's SegmentedControl cancels its indicator animation on unmount, so a test that drops tabs
// ends in an unhandled AbortError. Browsers do not surface that rejection (no console error in the
// gallery runs); mark it handled here, in tests only.
const AnimationCtor = (globalThis as { Animation?: { prototype: { cancel: () => void; finished?: Promise<unknown> } } }).Animation
if (AnimationCtor) {
  const cancel = AnimationCtor.prototype.cancel
  AnimationCtor.prototype.cancel = function (this: { finished?: Promise<unknown> }) {
    this.finished?.catch(() => {})
    return cancel.call(this)
  }
}
