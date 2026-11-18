import './styles.css'
import { useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { createBundledAgent } from './platform/agent'
import { App, type ScreenName } from './App'
import { createTauriApi, pendingAgentSettings } from './platform/tauri'
import type { AppApi } from './platform/api'
// The bundled document uses its own window IPC. Account settings await the P4 account DTOs.
// Only home and the agent tab hold conversations; settings, logs, standalone and confirm never attach.
export function mount(
  screen: ScreenName,
  api: AppApi = createTauriApi(
    createBundledAgent(screen === 'home' || screen === 'agent' ? {} : { invoke: null }),
    pendingAgentSettings,
  ),
) {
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
    return () => api.agent.dispose()
  }, [api])
  return null
}
