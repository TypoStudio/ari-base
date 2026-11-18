// rAF-based frame-time meter. "Dropped" = frames whose interval exceeded 1.5x the refresh
// interval measured while idle; "janky" = frames over 50 ms. Long tasks are counted where the
// engine supports PerformanceObserver('longtask') (Chromium/WebView2; not WebKit).
import { useEffect, useRef, useState } from 'react'

export type FrameStats = {
  running: boolean
  frames: number
  avgMs: number
  p95Ms: number
  maxMs: number
  dropped: number
  janky: number
  longTasks: number | null
  longTaskMs: number
  refreshMs: number
  elapsedS: number
}

const empty: FrameStats = {
  running: false, frames: 0, avgMs: 0, p95Ms: 0, maxMs: 0, dropped: 0, janky: 0,
  longTasks: null, longTaskMs: 0, refreshMs: 16.7, elapsedS: 0,
}

export function useFrameMeter(active: boolean): FrameStats {
  const [stats, setStats] = useState<FrameStats>(empty)
  const refreshRef = useRef(16.7)

  // Estimate the display refresh interval once at mount (median of 30 idle frames).
  useEffect(() => {
    const samples: number[] = []
    let last = 0
    let id = 0
    const tick = (t: number) => {
      if (last) samples.push(t - last)
      last = t
      if (samples.length < 30) id = requestAnimationFrame(tick)
      else {
        samples.sort((a, b) => a - b)
        refreshRef.current = Math.max(4, samples[15])
        setStats((s) => ({ ...s, refreshMs: refreshRef.current }))
      }
    }
    id = requestAnimationFrame(tick)
    return () => cancelAnimationFrame(id)
  }, [])

  useEffect(() => {
    if (!active) {
      setStats((s) => ({ ...s, running: false }))
      return
    }
    const deltas: number[] = []
    let last = 0
    let id = 0
    let longTasks: number | null = null
    let longTaskMs = 0
    let po: PerformanceObserver | undefined
    if (PerformanceObserver.supportedEntryTypes?.includes('longtask')) {
      longTasks = 0
      po = new PerformanceObserver((list) => {
        for (const e of list.getEntries()) {
          longTasks = (longTasks ?? 0) + 1
          longTaskMs += e.duration
        }
      })
      po.observe({ type: 'longtask' })
    }
    const start = performance.now()
    const tick = (t: number) => {
      if (last) deltas.push(t - last)
      last = t
      id = requestAnimationFrame(tick)
    }
    id = requestAnimationFrame(tick)
    const publish = () => {
      if (!deltas.length) return
      const sorted = deltas.slice().sort((a, b) => a - b)
      const sum = deltas.reduce((a, b) => a + b, 0)
      const r = refreshRef.current
      setStats({
        running: true,
        frames: deltas.length,
        avgMs: sum / deltas.length,
        p95Ms: sorted[Math.floor(sorted.length * 0.95)],
        maxMs: sorted[sorted.length - 1],
        dropped: deltas.filter((d) => d > r * 1.5).length,
        janky: deltas.filter((d) => d > 50).length,
        longTasks,
        longTaskMs,
        refreshMs: r,
        elapsedS: (performance.now() - start) / 1000,
      })
    }
    const iv = setInterval(publish, 250)
    return () => {
      cancelAnimationFrame(id)
      clearInterval(iv)
      po?.disconnect()
      publish()
      setStats((s) => ({ ...s, running: false }))
    }
  }, [active])

  return stats
}
