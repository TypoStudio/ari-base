// Item 5: overlays that depend on the Popover API + CSS anchor positioning. The measurement table
// shows each open top-layer popover's box against its trigger, so mis-positioning is a number,
// not an impression. Triggers sit at the top-left and bottom-right to exercise flip fallbacks.
import { useEffect, useState } from 'react'
import { Selector } from '@astryxdesign/core/Selector'
import { MoreMenu } from '@astryxdesign/core/MoreMenu'
import { useToast } from '@astryxdesign/core/Toast'
import { Button } from '@astryxdesign/core/Button'

type Row = { id: string; rect: string; anchor: string; gap: string; verdict: string }

const r = (b: DOMRect) => `x${Math.round(b.left)} y${Math.round(b.top)} ${Math.round(b.width)}×${Math.round(b.height)}`

function measure(): Row[] {
  const triggers = Array.from(document.querySelectorAll<HTMLElement>('[data-overlay-trigger] button, [data-overlay-trigger] [role="combobox"]'))
  return Array.from(document.querySelectorAll<HTMLElement>('[popover]'))
    .filter((p) => p.matches(':popover-open'))
    .map((p, i) => {
      const b = p.getBoundingClientRect()
      // Nearest trigger by distance between boxes.
      let best: { t: HTMLElement; d: number; gap: string } | null = null
      for (const t of triggers) {
        const a = t.getBoundingClientRect()
        const dy = b.top >= a.bottom ? b.top - a.bottom : a.top >= b.bottom ? a.top - b.bottom : 0
        const dx = b.left >= a.right ? b.left - a.right : a.left >= b.right ? a.left - b.right : 0
        const d = Math.hypot(dx, dy)
        if (!best || d < best.d) best = { t, d, gap: `dx ${Math.round(dx)} dy ${Math.round(dy)}` }
      }
      const isToast = !!p.querySelector('.astryx-toast') || p.className.includes('toast')
      const verdict = isToast ? 'toast (viewport-anchored)' : best && best.d <= 24 ? 'OK: next to trigger' : 'MISPLACED (>24px from any trigger)'
      return {
        id: `${i} ${p.getAttribute('role') ?? p.tagName.toLowerCase()} ${p.className.split(' ').find((c) => c.startsWith('astryx-')) ?? ''}`,
        rect: r(b),
        anchor: best ? r(best.t.getBoundingClientRect()) : '-',
        gap: best ? best.gap : '-',
        verdict,
      }
    })
}

export function OverlaysPanel() {
  const [model, setModel] = useState('sonnet')
  const [runner, setRunner] = useState<string | undefined>(undefined)
  const [rows, setRows] = useState<Row[]>([])
  const [picked, setPicked] = useState('')
  const toast = useToast()
  useEffect(() => {
    const iv = setInterval(() => setRows(measure()), 200)
    return () => clearInterval(iv)
  }, [])
  ;(window as unknown as { __benchOverlays: () => Row[] }).__benchOverlays = measure

  const menuItems = [
    { label: '이름 바꾸기', onClick: () => setPicked('이름 바꾸기') },
    { label: '복제', onClick: () => setPicked('복제') },
    { type: 'divider' as const },
    { label: '삭제', variant: 'destructive' as const, onClick: () => setPicked('삭제') },
  ]
  return (
    <div className="bench-page" style={{ position: 'relative', minHeight: '100%' }}>
      <h2>오버레이 (Popover API + CSS anchor positioning)</h2>
      <div className="bench-row">
        <div data-overlay-trigger data-testid="selector-wrap" style={{ width: 260 }}>
          <Selector
            label="모델"
            value={model}
            onChange={setModel}
            options={[
              { value: 'sonnet', label: 'Sonnet', description: '기본' },
              { value: 'opus', label: 'Opus', description: '깊은 분석' },
              { value: 'haiku', label: 'Haiku', description: '빠름' },
              { type: 'divider' },
              { value: 'local', label: '로컬 모델' },
            ]}
          />
        </div>
        <div data-overlay-trigger data-testid="selector-search-wrap" style={{ width: 260 }}>
          <Selector
            label="러너 (검색 · 기본 문구 확인)"
            hasSearch
            value={runner}
            onChange={setRunner}
            options={['claude', 'codex', 'gemini', 'opencode', 'ollama'].map((v) => ({ value: v }))}
          />
        </div>
        <div data-overlay-trigger data-testid="moremenu-wrap">
          <MoreMenu items={menuItems} />
          <div>골라진 메뉴: {picked || '-'}</div>
        </div>
        <div>
          <Button label="토스트 띄우기" onClick={() => toast({ body: '저장했습니다 — 한글 토스트', endContent: <Button label="되돌리기" size="sm" variant="ghost" /> })} data-testid="toast-info" />{' '}
          <Button label="오류 토스트" variant="destructive" onClick={() => toast({ body: '연결이 끊겼습니다', type: 'error' })} data-testid="toast-error" />
        </div>
      </div>
      <h3>열린 popover 측정 (200 ms 마다)</h3>
      <table data-testid="overlay-measure">
        <thead><tr><th>popover</th><th>box</th><th>nearest trigger</th><th>gap</th><th>verdict</th></tr></thead>
        <tbody>
          {rows.length ? rows.map((x) => (
            <tr key={x.id}><td className="bench-mono">{x.id}</td><td className="bench-mono">{x.rect}</td><td className="bench-mono">{x.anchor}</td><td className="bench-mono">{x.gap}</td><td className={x.verdict.startsWith('MIS') ? 'bench-warn' : 'bench-ok'}>{x.verdict}</td></tr>
          )) : <tr><td colSpan={5}>열린 popover 없음 — 위 컨트롤을 여세요</td></tr>}
        </tbody>
      </table>
      <div style={{ position: 'absolute', right: 16, bottom: 16, display: 'flex', gap: 8, alignItems: 'end' }}>
        <span>오른쪽 아래 끝(뒤집기 확인):</span>
        <div data-overlay-trigger data-testid="moremenu-corner"><MoreMenu items={menuItems} /></div>
        <div data-overlay-trigger style={{ width: 200 }}><Selector label="구석 선택" value={model} onChange={setModel} options={['sonnet', 'opus', 'haiku']} /></div>
      </div>
    </div>
  )
}
