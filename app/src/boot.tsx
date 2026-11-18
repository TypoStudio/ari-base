import { useEffect, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'

/** A broken render or mount effect must leave the downloaded bundle marked unbooted. */
export function mountAndReportBoot(container: Element, content: ReactNode, report: () => Promise<void>, dispose: () => void) {
  let failed = false
  const fail = (error: unknown) => { failed = true; console.error(error) }
  const root = createRoot(container, { onUncaughtError: fail, onCaughtError: fail, onRecoverableError: fail })
  function Booted() {
    useEffect(() => {
      // Let every mount effect (and React's error callbacks) finish before acknowledging the commit.
      const timer = setTimeout(() => { if (!failed) void report().catch(() => {}) }, 0)
      return () => { clearTimeout(timer); dispose() }
    }, [])
    return null
  }
  root.render(<>{content}<Booted /></>)
  return root
}
