import { afterEach } from 'vitest'
import { cleanup } from '@testing-library/react'
import { BUILT_MODULES, setModules } from './modules'

afterEach(() => {
  cleanup()
  setModules(BUILT_MODULES)
})

// happy-dom rejects an Animation's `finished` promise on cancel() even when nobody listens, and
// Astryx's SegmentedControl cancels on unmount (same patch as packages/agent-ui/test/setup.ts).
const AnimationCtor = (globalThis as { Animation?: { prototype: { cancel: () => void; finished?: Promise<unknown> } } })
  .Animation
if (AnimationCtor) {
  const cancel = AnimationCtor.prototype.cancel
  AnimationCtor.prototype.cancel = function (this: { finished?: Promise<unknown> }) {
    this.finished?.catch(() => {})
    return cancel.call(this)
  }
}
