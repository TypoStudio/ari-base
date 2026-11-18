// Item 4: does Astryx ship Korean, and which built-in strings does it cover? The shipped ko-KR
// catalog is loaded in main.tsx; this page lists coverage against the English catalog. The two JSON
// catalogs are imported lazily so they do not count toward the page's bundle numbers.
import { useEffect, useState } from 'react'
import { useLocale, useTranslator } from '@astryxdesign/core/i18n'

type Cat = Record<string, { defaultMessage: string } | string>
const msg = (v: Cat[string] | undefined) => (v === undefined ? undefined : typeof v === 'string' ? v : v.defaultMessage)

// Prefixes of the components the agent UI will use (§6.2 table).
const USED = ['chat', 'selector', 'moreMenu', 'dropdownMenu', 'toast', 'dialog', 'alertDialog', 'sideNav', 'markdown', 'codeBlock', 'code', 'resize', 'appShell', 'mobileNav', 'list', 'badge', 'statusDot', 'timestamp', 'table', 'switch', 'textInput', 'field', 'button', 'spinner', 'skeleton', 'emptyState']

export function I18nPanel() {
  const locale = useLocale()
  const t = useTranslator()
  const [data, setData] = useState<{ en: Cat; ko: Cat } | null>(null)
  const [filter, setFilter] = useState<'used' | 'all'>('used')
  useEffect(() => {
    Promise.all([import('@astryxdesign/core/locales/en.json'), import('@astryxdesign/core/locales/ko-KR.json')]).then(([en, ko]) =>
      setData({ en: en.default as Cat, ko: ko.default as Cat }),
    )
  }, [])
  if (!data) return <div className="bench-page">loading catalogs…</div>
  const keys = Object.keys(data.en)
  const isUsed = (k: string) => USED.some((p) => k.toLowerCase().startsWith(`@astryx.${p.toLowerCase()}`))
  const shown = keys.filter((k) => filter === 'all' || isUsed(k))
  const missing = keys.filter((k) => msg(data.ko[k]) === undefined)
  const missingUsed = missing.filter(isUsed)
  ;(window as unknown as { __benchI18n: unknown }).__benchI18n = { locale, total: keys.length, ko: keys.length - missing.length, missing: missing.length, missingUsed }
  return (
    <div className="bench-page">
      <h2>Astryx 내장 문구 — 한국어</h2>
      <p>
        active locale: <b>{locale}</b> · catalog <code>@astryxdesign/core/locales/ko-KR.generated.js</code> ·{' '}
        en {keys.length} keys · ko {keys.length - missing.length} · <span className="bench-warn">missing {missing.length}</span> (그중 우리가 쓸 컴포넌트{' '}
        <span className="bench-warn">{missingUsed.length}</span>) → 없는 키는 영어로 나온다. 채우려면 <code>overrides</code> 로.
      </p>
      <label><input type="radio" checked={filter === 'used'} onChange={() => setFilter('used')} /> 쓸 컴포넌트만</label>{' '}
      <label><input type="radio" checked={filter === 'all'} onChange={() => setFilter('all')} /> 전부</label>
      <table data-testid="i18n-table">
        <thead><tr><th>key</th><th>en</th><th>ko-KR (shipped)</th><th>t() 결과 (실제 화면 문구)</th></tr></thead>
        <tbody>
          {shown.map((k) => {
            const ko = msg(data.ko[k])
            let rendered: string
            try {
              rendered = t(k, { count: 2, label: 'X', name: 'X', names: 'X', status: 'X', message: 'X', heading: 'X', sender: 'X', lines: 2, chars: 10 })
            } catch (e) {
              rendered = `throws: ${(e as Error).message}`
            }
            return (
              <tr key={k}>
                <td className="bench-mono">{k}</td>
                <td>{msg(data.en[k])}</td>
                <td className={ko === undefined ? 'bench-warn' : ''}>{ko ?? '— 없음 —'}</td>
                <td>{rendered}</td>
              </tr>
            )
          })}
        </tbody>
      </table>
    </div>
  )
}
