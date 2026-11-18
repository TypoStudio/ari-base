import './styles.css'
import { mountAndReportBoot } from './boot'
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
  return mountAndReportBoot(
    document.getElementById('root')!,
    <App api={api} screen={screen} lang={lang} />,
    api.boot,
    () => api.agent.dispose(),
  )
}
