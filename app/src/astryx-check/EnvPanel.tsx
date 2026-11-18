// Item 7: engine identity and support for the CSS/DOM features Astryx's CSS and JS lean on.
import { ErrorPanel } from './ErrorPanel'

type Check = [name: string, ok: boolean, how: string]

function sup(decl: string) {
  try {
    return CSS.supports(decl)
  } catch {
    return false
  }
}

export function featureChecks(): Check[] {
  const w = window as unknown as Record<string, unknown>
  return [
    ['light-dark()', sup('color: light-dark(#000, #fff)'), "CSS.supports('color: light-dark(#000,#fff)')"],
    [':has()', sup('selector(:has(a))'), "CSS.supports('selector(:has(a))')"],
    ['@property', 'CSSPropertyRule' in w, "'CSSPropertyRule' in window"],
    ['@starting-style', 'CSSStartingStyleRule' in w, "'CSSStartingStyleRule' in window"],
    ['@layer', 'CSSLayerBlockRule' in w, "'CSSLayerBlockRule' in window"],
    ['popover attribute', 'popover' in HTMLElement.prototype, "'popover' in HTMLElement.prototype"],
    [':popover-open', sup('selector(:popover-open)'), "CSS.supports('selector(:popover-open)')"],
    ['anchor-name', sup('anchor-name: --a'), "CSS.supports('anchor-name: --a')"],
    ['position-anchor', sup('position-anchor: --a'), "CSS.supports('position-anchor: --a')"],
    ['position-area', sup('position-area: top'), "CSS.supports('position-area: top')"],
    ['anchor()', sup('top: anchor(bottom)'), "CSS.supports('top: anchor(bottom)')"],
    ['position-try-fallbacks', sup('position-try-fallbacks: flip-block'), "CSS.supports('position-try-fallbacks: flip-block')"],
    ['<dialog> showModal', typeof HTMLDialogElement !== 'undefined' && 'showModal' in HTMLDialogElement.prototype, 'HTMLDialogElement.prototype.showModal'],
    ['dialog closedby', typeof HTMLDialogElement !== 'undefined' && 'closedBy' in HTMLDialogElement.prototype, "'closedBy' in HTMLDialogElement.prototype"],
    ['container queries', sup('container-type: inline-size'), "CSS.supports('container-type: inline-size')"],
    ['color-mix()', sup('color: color-mix(in srgb, red, blue)'), 'CSS.supports(color-mix)'],
    ['oklch()', sup('color: oklch(50% 0.1 200)'), 'CSS.supports(oklch)'],
    ['backdrop-filter', sup('backdrop-filter: blur(4px)') || sup('-webkit-backdrop-filter: blur(4px)'), 'CSS.supports(backdrop-filter)'],
    ['interpolate-size', sup('interpolate-size: allow-keywords'), "CSS.supports('interpolate-size: allow-keywords')"],
    ['field-sizing', sup('field-sizing: content'), "CSS.supports('field-sizing: content')"],
    ['text-wrap: pretty', sup('text-wrap: pretty'), "CSS.supports('text-wrap: pretty')"],
    ['scrollbar-gutter', sup('scrollbar-gutter: stable'), "CSS.supports('scrollbar-gutter: stable')"],
    ['transition-behavior', sup('transition-behavior: allow-discrete'), "CSS.supports('transition-behavior: allow-discrete')"],
    ['inert', 'inert' in HTMLElement.prototype, "'inert' in HTMLElement.prototype"],
    ['Intl.Locale#getTextInfo', typeof (Intl.Locale.prototype as unknown as Record<string, unknown>).getTextInfo === 'function' || 'textInfo' in Intl.Locale.prototype, 'getTextInfo or textInfo'],
    ['Intl.Segmenter', 'Segmenter' in Intl, "'Segmenter' in Intl"],
  ]
}

export function EnvPanel() {
  const checks = featureChecks()
  const missing = checks.filter((c) => !c[1]).map((c) => c[0])
  const w = window as unknown as Record<string, unknown>
  return (
    <div className="bench-page">
      <h2>환경</h2>
      <table>
        <tbody>
          <tr><th>userAgent</th><td className="bench-mono" data-testid="ua">{navigator.userAgent}</td></tr>
          <tr><th>Tauri</th><td>{'__TAURI_INTERNALS__' in w ? 'yes (__TAURI_INTERNALS__ present)' : 'no — plain browser'}</td></tr>
          <tr><th>location</th><td className="bench-mono">{location.href}</td></tr>
          <tr><th>devicePixelRatio</th><td>{devicePixelRatio}</td></tr>
          <tr><th>prefers-color-scheme</th><td>{matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'}</td></tr>
          <tr><th>missing</th><td className={missing.length ? 'bench-warn' : 'bench-ok'} data-testid="missing">{missing.length ? missing.join(', ') : 'none'}</td></tr>
        </tbody>
      </table>
      <h3>CSS / DOM 기능</h3>
      <table data-testid="features">
        <thead><tr><th>feature</th><th>supported</th><th>probe</th></tr></thead>
        <tbody>
          {checks.map(([n, ok, how]) => (
            <tr key={n}>
              <td>{n}</td>
              <td className={ok ? 'bench-ok' : 'bench-warn'}>{ok ? 'yes' : 'NO'}</td>
              <td className="bench-mono">{how}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <div style={{ marginTop: 12, maxWidth: 900 }}><ErrorPanel /></div>
    </div>
  )
}
