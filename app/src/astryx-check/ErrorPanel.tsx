import { useSyncExternalStore } from 'react'
import { getErrors, subscribeErrors } from './errors'

export function ErrorPanel() {
  const errs = useSyncExternalStore(subscribeErrors, getErrors)
  return (
    <div className="bench-box" data-testid="error-panel">
      <h3>
        콘솔 오류·경고·CSP 위반: <span className={errs.length ? 'bench-warn' : 'bench-ok'}>{errs.length}</span>
      </h3>
      <div className="bench-mono bench-log">
        {errs.map((e, i) => (
          <div key={i}>
            {e.t} {e.kind}: {e.text}
          </div>
        ))}
      </div>
    </div>
  )
}
