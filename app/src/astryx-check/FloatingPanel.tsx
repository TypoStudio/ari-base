// Item 6 (§6.2 floating chat window): can Dialog + Resizable give draggable, resizable,
// non-modal windows, several at once and overlapping?
//  A. Two Astryx Dialogs open at once — the page measures whether the lower one stays usable.
//  B. Hand-built windows: our own move-by-title-bar + z-order, Astryx useResizable/ResizeHandle
//     for width and height, an Astryx chat inside each.
import { useRef, useState } from 'react'
import { Dialog, DialogHeader } from '@astryxdesign/core/Dialog'
import { ResizeHandle, useResizable } from '@astryxdesign/core/Resizable'
import { Button } from '@astryxdesign/core/Button'
import { ChatComposer, ChatLayout, ChatMessage, ChatMessageBubble, ChatMessageList } from '@astryxdesign/core/Chat'
import { Markdown } from '@astryxdesign/core/Markdown'

type Probe = Record<string, string>

function probeDialogs(): Probe {
  const open = Array.from(document.querySelectorAll<HTMLDialogElement>('dialog[open]'))
  const out: Probe = { 'dialog[open] count': String(open.length) }
  open.forEach((d, i) => {
    out[`#${i} :modal`] = String(d.matches(':modal'))
    const btn = d.querySelector<HTMLButtonElement>('[data-probe-button]')
    if (btn) {
      btn.focus()
      out[`#${i} can take focus`] = String(document.activeElement === btn)
      const b = btn.getBoundingClientRect()
      const hit = document.elementFromPoint(b.left + b.width / 2, b.top + b.height / 2)
      out[`#${i} receives clicks (hit test)`] = String(!!hit && btn.contains(hit))
    }
  })
  const outside = document.querySelector<HTMLButtonElement>('[data-outside-probe]')
  if (outside) {
    outside.focus()
    out['page behind can take focus'] = String(document.activeElement === outside)
  }
  out['<html> overflow (scroll lock)'] = getComputedStyle(document.documentElement).overflow
  out['<body> overflow'] = getComputedStyle(document.body).overflow
  return out
}

function DialogExperiment() {
  const [a, setA] = useState(false)
  const [b, setB] = useState(false)
  const [probe, setProbe] = useState<Probe | null>(null)
  const openBoth = () => {
    setA(true)
    setTimeout(() => setB(true), 50)
    setTimeout(() => setProbe(probeDialogs()), 600)
  }
  ;(window as unknown as { __benchDialogs: () => Probe }).__benchDialogs = probeDialogs
  return (
    <div className="bench-box">
      <h3>A. Astryx Dialog 두 개 동시에</h3>
      <div className="bench-row">
        <Button label="Dialog 두 개 열기 + 측정" onClick={openBoth} data-testid="dialogs-open" />
        <Button label="(바깥 버튼: 포커스 받는지)" variant="ghost" data-outside-probe />
      </div>
      <Dialog isOpen={a} onOpenChange={setA} width={360} position={{ top: 80, start: 80 }} aria-label="대화 창 A">
        <DialogHeader title="대화 창 A" />
        <p>먼저 연 창. 두 번째 창이 열린 뒤에도 눌리는지?</p>
        <Button label="A 안의 버튼" data-probe-button onClick={() => setProbe(probeDialogs())} />
      </Dialog>
      <Dialog isOpen={b} onOpenChange={setB} width={360} position={{ top: 160, start: 220 }} aria-label="대화 창 B">
        <DialogHeader title="대화 창 B" />
        <p>나중에 연 창 (A 와 겹침).</p>
        <Button label="B 안의 버튼" data-probe-button onClick={() => setProbe(probeDialogs())} />{' '}
        <Button label="측정" variant="ghost" onClick={() => setProbe(probeDialogs())} data-testid="dialogs-measure" />{' '}
        <Button label="둘 다 닫기" variant="ghost" onClick={() => (setB(false), setA(false))} data-testid="dialogs-close" />
      </Dialog>
      {probe && (
        <table className="bench-mono" data-testid="dialog-probe">
          <tbody>
            {Object.entries(probe).map(([k, v]) => (
              <tr key={k}><td>{k}</td><td>{v}</td></tr>
            ))}
          </tbody>
        </table>
      )}
      <p>
        Dialog 의 공개 props: isOpen·onOpenChange·width·maxHeight·position(정적)·variant·purpose·padding·isInline(문서용).
        끌기·크기 조절·비모달 옵션은 없다. 항상 <code>showModal()</code> + 스크롤 잠금 + 포커스 가둠.
      </p>
    </div>
  )
}

type Win = { id: number; x: number; y: number; z: number }

function FloatingWindow({ win, onMove, onFocus, onClose }: { win: Win; onMove: (x: number, y: number) => void; onFocus: () => void; onClose: () => void }) {
  const width = useResizable({ defaultSize: 380, minSize: 280, maxSize: 900 })
  const height = useResizable({ defaultSize: 360, minSize: 220, maxSize: 900, direction: 'vertical' })
  const drag = useRef<{ dx: number; dy: number } | null>(null)
  return (
    <div
      className="bench-float"
      data-testid={`float-${win.id}`}
      style={{ left: win.x, top: win.y, zIndex: 100 + win.z, width: width.size, height: height.size }}
      onPointerDownCapture={onFocus}
    >
      <div
        className="bench-float-title"
        onPointerDown={(e) => {
          if ((e.target as HTMLElement).closest('button')) return
          e.currentTarget.setPointerCapture(e.pointerId)
          drag.current = { dx: e.clientX - win.x, dy: e.clientY - win.y }
        }}
        onPointerMove={(e) => drag.current && onMove(Math.max(0, e.clientX - drag.current.dx), Math.max(0, e.clientY - drag.current.dy))}
        onPointerUp={() => (drag.current = null)}
        onPointerCancel={() => (drag.current = null)}
      >
        <span>떠 있는 대화 {win.id} · {Math.round(width.size)}×{Math.round(height.size)}</span>
        <button onClick={onClose} aria-label="닫기">✕</button>
      </div>
      <div className="bench-float-body">
        <div className="bench-float-content">
          <ChatLayout density="compact" composer={<ChatComposer density="compact" placeholder="여기서도 한글 입력" onSubmit={() => {}} />}>
            <ChatMessageList>
              <ChatMessage sender="user"><ChatMessageBubble>창 {win.id} 에서 질문합니다.</ChatMessageBubble></ChatMessage>
              <ChatMessage sender="assistant">
                <ChatMessageBubble variant="ghost" width="100%">
                  <Markdown>{`창 **${win.id}** 의 답변.\n\n- 제목 막대로 끌기\n- 오른쪽·아래 손잡이로 크기 조절\n\n\`\`\`ts\nconst win = ${win.id}\n\`\`\``}</Markdown>
                </ChatMessageBubble>
              </ChatMessage>
            </ChatMessageList>
          </ChatLayout>
        </div>
        <ResizeHandle direction="horizontal" resizable={width} label="창 너비 조절" hasDivider />
      </div>
      <ResizeHandle direction="vertical" resizable={height} label="창 높이 조절" hasDivider />
    </div>
  )
}

export function FloatingPanel() {
  const [wins, setWins] = useState<Win[]>([])
  const zTop = useRef(0)
  const add = () =>
    setWins((ws) => {
      const id = (ws.at(-1)?.id ?? 0) + 1
      return [...ws, { id, x: 260 + ws.length * 60, y: 120 + ws.length * 50, z: ++zTop.current }]
    })
  const update = (id: number, f: (w: Win) => Win) => setWins((ws) => ws.map((w) => (w.id === id ? f(w) : w)))
  return (
    <div className="bench-page">
      <h2>떠 있는 대화 창</h2>
      <DialogExperiment />
      <div className="bench-box" style={{ marginTop: 12 }}>
        <h3>B. 손으로 짠 창: 이동·z순서는 직접, 크기는 Astryx useResizable + ResizeHandle</h3>
        <Button label="창 추가" onClick={add} data-testid="float-add" /> <span>열린 창 {wins.length}개 · 겹쳐서 앞뒤 바꾸기·끌기·크기 조절 확인</span>
      </div>
      {wins.map((w) => (
        <FloatingWindow
          key={w.id}
          win={w}
          onMove={(x, y) => update(w.id, (o) => ({ ...o, x, y }))}
          onFocus={() => w.z !== zTop.current && update(w.id, (o) => ({ ...o, z: ++zTop.current }))}
          onClose={() => setWins((ws) => ws.filter((o) => o.id !== w.id))}
        />
      ))}
    </div>
  )
}
