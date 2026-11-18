import './styles.css'
import { useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { createAppAgent } from '../../../web/src/agent/app'
import { App, type ScreenName } from './App'
import { createTauriApi, pendingAgentSettings } from './platform/tauri'
import type { AppApi } from './platform/api'
// Integration replaces the two P5 seams here. No fake, injected window-global API, URL state,
// postMessage input or server is used by a bundled entry. The default fails closed until then.
export function mount(screen: ScreenName, api: AppApi = createTauriApi(createAppAgent(), pendingAgentSettings)) {
  const lang = navigator.language.toLowerCase().startsWith('ko') ? 'ko' : 'en'
  document.documentElement.lang = lang
  createRoot(document.getElementById('root')!).render(
    <>
      <App api={api} screen={screen} lang={lang} />
      <Booted api={api} />
    </>,
  )
}
function Booted({ api }: { api: AppApi }) {
  // A successful React commit acknowledges UI boot. A failed render cannot acknowledge it.
  useEffect(() => {
    void api.boot().catch(() => {})
  }, [api])
  return null
}
